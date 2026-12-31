//! 读取实际 WGSL 合成结果，与软件路径对照，不依赖窗口或原生媒体 SDK。

use std::sync::mpsc;
use std::time::Duration;

use aoidos_media::{HwAccelBackend, PixelFormat, Pts};
use echo_render::FrameComposer;

use super::*;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

fn read_pixels(gpu: &GpuFrameComposer, texture: &wgpu::Texture) -> TestResult<Vec<u8>> {
    let row_bytes = texture.width() * 4;
    let stride = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("离屏图像回读"),
        size: u64::from(stride) * u64::from(texture.height()),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    let submission = gpu.queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    gpu.device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(10)),
    })?;
    rx.recv_timeout(Duration::from_secs(1))??;
    let bytes = slice.get_mapped_range()?;
    Ok(bytes
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..row_bytes as usize].iter().copied())
        .collect())
}

#[test]
#[ignore = "需要 wgpu 适配器，Nightly 使用 Mesa 执行"]
fn gpu_pixels_match_software_with_odd_sizes_and_clipped_subtitles() -> TestResult<()> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let mut gpu = GpuFrameComposer::new(device, queue);
    let overlay = RgbaBitmapSlice {
        x: -1,
        y: 1,
        width: 3,
        height: 2,
        stride: 16,
        rgba: vec![
            0, 0, 0, 0, 245, 40, 5, 128, 0, 100, 240, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 180, 200,
            255, 20, 0, 0, 0,
        ],
    };
    let y = vec![16, 55, 235, 0, 120, 160, 190, 0, 30, 75, 200, 0];
    let uv = vec![80, 180, 150, 110, 130, 100, 200, 128];
    let ten_bit = |data: &[u8]| {
        data.iter()
            .flat_map(|&value| (u16::from(value) << 8).to_le_bytes())
            .collect::<Vec<_>>()
    };
    let mut rgba = vec![20, 30, 40, 0, 20, 30, 40, 64, 20, 30, 40, 255];
    rgba.push(0);
    for (format, planes, strides) in [
        (PixelFormat::Rgba8, vec![rgba.repeat(3)], vec![13]),
        (
            PixelFormat::P010,
            vec![ten_bit(&y), ten_bit(&uv)],
            vec![8, 8],
        ),
        (PixelFormat::Nv12, vec![y.clone(), uv], vec![4, 4]),
        (
            PixelFormat::Yuv420p,
            vec![y, vec![80, 150, 130, 200], vec![180, 110, 100, 128]],
            vec![4, 2, 2],
        ),
    ] {
        let mut frame = VideoFrame {
            pts: Pts::from_millis(0),
            backend: HwAccelBackend::Software,
            width: 3,
            height: 3,
            format,
            planes,
            strides,
        };
        for space in [ColorSpace::Bt709, ColorSpace::Bt2020] {
            for slices in [&[][..], std::slice::from_ref(&overlay)] {
                let expected = FrameComposer::new(space).compose(&frame, slices)?;
                let texture = gpu.compose(&frame, slices, space)?;
                let cached_texture = gpu
                    .inputs
                    .as_ref()
                    .and_then(|inputs| inputs.views.first())
                    .ok_or("GPU 输入缓存应已建立")?
                    .texture()
                    .clone();
                // 在第一次回读同步之前提交两次，模拟呈现旧帧时复用同一组输入纹理。
                let sample = usize::from(format == PixelFormat::P010);
                frame.planes[0][sample] ^= 0x40;
                let changed_expected = FrameComposer::new(space).compose(&frame, slices)?;
                let changed = gpu.compose(&frame, slices, space)?;
                frame.planes[0][sample] ^= 0x40;
                assert!(
                    expected
                        .rgba
                        .iter()
                        .zip(&changed_expected.rgba)
                        .any(|(a, b)| a.abs_diff(*b) > 2),
                    "{format:?} 的两帧必须有超出量化容差的差异"
                );
                let current_input = gpu.inputs.as_ref().and_then(|inputs| inputs.views.first());
                assert!(
                    current_input.is_some_and(|item| item.texture() == &cached_texture),
                    "同尺寸、格式和色彩空间应复用输入纹理"
                );
                for (name, output, reference) in [
                    ("保留帧", &texture, expected),
                    ("更新帧", &changed, changed_expected),
                ] {
                    let pixels = read_pixels(&gpu, output)?;
                    assert_eq!(pixels.len(), reference.rgba.len());
                    for (i, (actual, value)) in pixels.iter().zip(reference.rgba).enumerate() {
                        // 允许 GPU 混合和软件量化出现一个码值的差异。
                        assert!(
                            actual.abs_diff(value) <= 1,
                            "{name} {format:?} {space:?}，字节 {i} 的 GPU 值 {actual} 与软件值 {value} 不符"
                        );
                    }
                }
            }
        }
    }
    let mut malformed = VideoFrame {
        pts: Pts::from_millis(0),
        backend: HwAccelBackend::Software,
        width: 2,
        height: 2,
        format: PixelFormat::Rgba8,
        planes: vec![vec![1, 2, 3, 4]],
        strides: vec![8],
    };
    let error = gpu
        .compose(&malformed, &[], ColorSpace::Bt709)
        .err()
        .ok_or("无效帧应被拒绝")?;
    assert_eq!(error, "Rgba8 平面数据长度或步长不足");
    malformed.width = 1;
    malformed.height = 1;
    malformed.strides[0] = usize::MAX;
    let one_pixel = gpu.compose(&malformed, &[], ColorSpace::Bt709)?;
    assert_eq!(read_pixels(&gpu, &one_pixel)?, [1, 2, 3, 4]);
    malformed.planes[0] = vec![100, 0, 255, 255];
    let faint = RgbaBitmapSlice {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        stride: 4,
        rgba: vec![0, 255, 0, 1],
    };
    let layers = [faint.clone(), faint];
    let blended = gpu.compose(&malformed, &layers, ColorSpace::Bt709)?;
    let expected = FrameComposer::new(ColorSpace::Bt709).compose(&malformed, &layers)?;
    assert_eq!(expected.rgba, [100, 2, 253, 255]);
    assert_eq!(read_pixels(&gpu, &blended)?, expected.rgba);
    let bt709_input = gpu
        .inputs
        .as_ref()
        .and_then(|inputs| inputs.views.first())
        .ok_or("单像素帧应建立输入缓存")?
        .texture()
        .clone();
    let _bt2020 = gpu.compose(&malformed, &[], ColorSpace::Bt2020)?;
    assert!(
        gpu.inputs
            .as_ref()
            .and_then(|inputs| inputs.views.first())
            .is_some_and(|view| view.texture() != &bt709_input),
        "色彩空间变化应重建输入绑定资源"
    );
    let bt2020_input = gpu
        .inputs
        .as_ref()
        .and_then(|inputs| inputs.views.first())
        .ok_or("色彩空间更新后应保留输入缓存")?
        .texture()
        .clone();
    let nv12 = VideoFrame {
        pts: Pts::from_millis(0),
        backend: HwAccelBackend::Software,
        width: 1,
        height: 1,
        format: PixelFormat::Nv12,
        planes: vec![vec![90], vec![128, 128]],
        strides: vec![1, 2],
    };
    let _nv12_output = gpu.compose(&nv12, &[], ColorSpace::Bt2020)?;
    assert!(
        gpu.inputs
            .as_ref()
            .and_then(|inputs| inputs.views.first())
            .is_some_and(|view| view.texture() != &bt2020_input),
        "像素格式变化应重建输入纹理"
    );
    let previous_input = gpu
        .inputs
        .as_ref()
        .and_then(|inputs| inputs.views.first())
        .ok_or("单像素帧应建立输入缓存")?
        .texture()
        .clone();
    malformed.width = 2;
    malformed.height = 1;
    malformed.format = PixelFormat::Nv12;
    malformed.planes = vec![vec![30, 40], vec![128, 128]];
    malformed.strides = vec![2, 2];
    let resized_expected = FrameComposer::new(ColorSpace::Bt2020).compose(&malformed, &[])?;
    let resized = gpu.compose(&malformed, &[], ColorSpace::Bt2020)?;
    assert!(
        gpu.inputs
            .as_ref()
            .and_then(|inputs| inputs.views.first())
            .is_some_and(|view| view.texture() != &previous_input),
        "尺寸变化应重建输入纹理"
    );
    assert_eq!(read_pixels(&gpu, &resized)?, resized_expected.rgba);
    gpu.clear_inputs();
    assert!(gpu.inputs.is_none(), "clear_inputs 应释放视频输入缓存");
    Ok(())
}
