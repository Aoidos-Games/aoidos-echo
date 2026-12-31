//! 基于已校验平面的软件色彩转换与字幕混合。

use super::{ColorSpace, Plane, VideoPlanes};

pub(super) fn convert(planes: VideoPlanes<'_>, space: ColorSpace, rgba: &mut [u8]) {
    let luma8 = |row: &[u8], x: usize| (f32::from(row[x]) - 16.0) / 219.0;
    let chroma8 = |value: u8| (f32::from(value) - 128.0) / 224.0;
    match planes {
        VideoPlanes::Rgba8(plane) => {
            let row_bytes = plane.width as usize * 4;
            if plane.stride == row_bytes {
                rgba.copy_from_slice(plane.bytes);
            } else {
                for (dst, src) in rgba
                    .chunks_exact_mut(row_bytes)
                    .zip(plane.bytes.chunks(plane.stride))
                {
                    dst.copy_from_slice(&src[..row_bytes]);
                }
            }
        }
        VideoPlanes::Nv12(y, uv) => convert_yuv(y, space, rgba, luma8, |row, col| {
            let i = row * uv.stride + col * 2;
            (chroma8(uv.bytes[i]), chroma8(uv.bytes[i + 1]))
        }),
        VideoPlanes::Yuv420p(y, u, v) => convert_yuv(y, space, rgba, luma8, |row, col| {
            (
                chroma8(u.bytes[row * u.stride + col]),
                chroma8(v.bytes[row * v.stride + col]),
            )
        }),
        VideoPlanes::P010(y, uv) => {
            // P010 以小端 16 位字的高 10 位存储，Y 限幅 64..940，UV 中心 512。
            let sample = |bytes: &[u8], i: usize| {
                f32::from(u16::from_le_bytes([bytes[i], bytes[i + 1]]) >> 6)
            };
            convert_yuv(
                y,
                space,
                rgba,
                |row, x| (sample(row, x * 2) - 64.0) / 876.0,
                |row, col| {
                    let i = row * uv.stride + col * 4;
                    (
                        (sample(uv.bytes, i) - 512.0) / 896.0,
                        (sample(uv.bytes, i + 2) - 512.0) / 896.0,
                    )
                },
            );
        }
    }
}

/// 三种 4:2:0 格式按像素对读取一次色度。奇数宽度的最后一对只有一个亮度样本。
fn convert_yuv(
    y: Plane<'_>,
    space: ColorSpace,
    rgba: &mut [u8],
    luma: impl Fn(&[u8], usize) -> f32,
    chroma: impl Fn(usize, usize) -> (f32, f32),
) {
    let rows = rgba.chunks_exact_mut(y.width as usize * 4);
    for (row, (src, dst)) in y.bytes.chunks(y.stride).zip(rows).enumerate() {
        for (col, pair) in dst.chunks_mut(8).enumerate() {
            let (u, v) = chroma(row / 2, col);
            for (offset, pixel) in pair.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (r, g, b) = yuv_to_rgb(luma(src, col * 2 + offset), u, v, space);
                *pixel = [channel(r), channel(g), channel(b), 255];
            }
        }
    }
}

/// 保持原有 f32 缩放精度，再用 f64 加半个码值，避免刚低于半值的数被提前进位。
/// 转为 u8 时向零截断并饱和到 0..=255，同时处理超出色域的分量。
fn channel(value: f32) -> u8 {
    (f64::from(value * 255.0) + 0.5) as u8
}

fn yuv_to_rgb(y_val: f32, u: f32, v: f32, color_space: ColorSpace) -> (f32, f32, f32) {
    match color_space {
        ColorSpace::Bt709 => (
            y_val + 1.5748 * v,
            y_val - 0.18732 * u - 0.46812 * v,
            y_val + 1.8556 * u,
        ),
        ColorSpace::Bt2020 => (
            y_val + 1.4746 * v,
            y_val - 0.16455 * u - 0.57135 * v,
            y_val + 1.8814 * u,
        ),
    }
}

pub(super) fn blend(canvas: &mut [u8], width: u32, x: u32, y: u32, plane: Plane<'_>) {
    let row_bytes = plane.width as usize * 4;
    for (row, src) in plane.bytes.chunks(plane.stride).enumerate() {
        let start = ((y as usize + row) * width as usize + x as usize) * 4;
        let dst = &mut canvas[start..start + row_bytes];
        for (pixel, overlay) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
        {
            let alpha = u32::from(overlay[3]);
            if alpha == 0 {
                continue;
            }
            // 各层分别按最近码值量化，避免微弱的透明字幕重叠时反复向下截断。
            for c in 0..3 {
                let mixed = u32::from(overlay[c]) * alpha + u32::from(pixel[c]) * (255 - alpha);
                pixel[c] = ((mixed + 127) / 255) as u8;
            }
            // 复现 wgpu ALPHA_BLENDING 的透明度，半透明视频被字幕覆盖时仍保留底层贡献。
            pixel[3] = (alpha + (u32::from(pixel[3]) * (255 - alpha) + 127) / 255) as u8;
        }
    }
}

#[test]
fn channel_matches_rounding_on_both_sides_of_every_half_step() {
    let reference = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    for code in 0..u8::MAX {
        let half = (f32::from(code) + 0.5) / 255.0;
        for value in [half.next_down(), half, half.next_up()] {
            assert_eq!(
                channel(value),
                reference(value),
                "码值 {code}，输入 {value}"
            );
        }
    }
    for value in [-2.0, -0.0, 0.0, 1.0, 3.0] {
        assert_eq!(channel(value), reference(value));
    }
}
