//! `echo-render`：L2 视频帧合成与 ASS 特效字幕 RGBA 叠加层。
//!
//! - 内置经验证的 NV12（BT.709 / BT.2020）、P010 与 ASS RGBA 叠加 WGSL 着色器源码供 `wgpu` 管线加载；
//! - 提供纯安全 Rust 的 [`FrameComposer`]，可在无 GPU 驱动或软件回退路径下完成视频帧转 RGBA8
//!   与 `libass` [`RgbaBitmapSlice`] 透明叠加，并桥接至 Slint 图像控件。

use aoidos_media::{HwAccelBackend, PixelFormat, Pts, RgbaBitmapSlice, VideoFrame};
use echo_core::AudioMasterClock;

/// 生成一帧动态测试/演示视频帧（用于验证 `VideoFrame -> FrameComposer -> Slint Image` 全链路）。
#[must_use]
pub fn generate_demo_video_frame(width: u32, height: u32, pts_ms: i64) -> VideoFrame {
    let w = width.clamp(2, 1920) as usize;
    let h = height.clamp(2, 1080) as usize;
    let mut rgba = vec![0_u8; w * h * 4];
    let phase = ((pts_ms.max(0) / 16) % (w as i64).max(1)) as usize;

    for y in 0..h {
        let vy = ((y * 120) / h.max(1)) as u8;
        for x in 0..w {
            let shifted = (x + phase) % w;
            let vx = ((shifted * 140) / w.max(1)) as u8;
            let bar = if shifted.abs_diff(w / 2) < 6 { 45 } else { 0 };
            let idx = (y * w + x) * 4;
            rgba[idx] = 18_u8.saturating_add(vx / 3).saturating_add(bar);
            rgba[idx + 1] = 24_u8.saturating_add(vy / 2).saturating_add(bar);
            rgba[idx + 2] = 42_u8.saturating_add(vx / 2).saturating_add(vy / 3);
            rgba[idx + 3] = 255;
        }
    }

    VideoFrame {
        pts: Pts::from_millis(pts_ms),
        width: w as u32,
        height: h as u32,
        format: PixelFormat::Rgba8,
        backend: HwAccelBackend::Software,
        planes: vec![rgba],
        strides: vec![w * 4],
    }
}

/// NV12 转 RGBA8（BT.709 / BT.2020）WGSL 着色器源码。
pub const NV12_TO_RGBA_WGSL: &str = include_str!("../shaders/nv12_to_rgba.wgsl");

/// P010 转 RGBA8（BT.2020）WGSL 着色器源码。
pub const P010_TO_RGBA_WGSL: &str = include_str!("../shaders/p010_to_rgba.wgsl");

/// ASS RGBA8 字幕叠加 WGSL 着色器源码。
pub const ASS_OVERLAY_WGSL: &str = include_str!("../shaders/ass_overlay.wgsl");

/// 视频色彩空间。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    Bt709,
    Bt2020,
}

/// 音画同步帧呈现判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameSyncDecision {
    /// 帧时间戳早于主时钟容差，应丢弃以追赶音频。
    DropLate,
    /// 帧时间戳落入呈现窗口，应立即合成上屏。
    PresentNow,
    /// 帧时间戳超前主时钟，应等待对应毫秒后再呈现。
    WaitMs(i64),
}

/// 合成后的 RGBA8 帧缓冲（可直接桥接至 Slint `SharedPixelBuffer` 或 `wgpu` 纹理）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedRgbaFrame {
    pub pts: Pts,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 根据音频主时钟判断当前视频帧是立即呈现、等待还是丢弃（默认容差 ±20ms）。
#[must_use]
pub fn evaluate_frame_sync(
    frame_pts: Pts,
    clock: &AudioMasterClock,
    tolerance_ms: i64,
) -> FrameSyncDecision {
    let tol = tolerance_ms.max(1);
    let delta = frame_pts.as_millis().saturating_sub(clock.pts_ms());
    if delta < -tol {
        FrameSyncDecision::DropLate
    } else if delta > tol {
        FrameSyncDecision::WaitMs(delta)
    } else {
        FrameSyncDecision::PresentNow
    }
}

/// 视频与 ASS 特效字幕合成器（提供纯 Rust RGBA8 软合成，同时持有 WGSL 着色器契约）。
#[derive(Debug, Clone)]
pub struct FrameComposer {
    color_space: ColorSpace,
    rendered_frames: u64,
}

impl Default for FrameComposer {
    fn default() -> Self {
        Self::new(ColorSpace::Bt709)
    }
}

impl FrameComposer {
    #[must_use]
    pub const fn new(color_space: ColorSpace) -> Self {
        Self {
            color_space,
            rendered_frames: 0,
        }
    }

    #[must_use]
    pub const fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    #[must_use]
    pub const fn rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// 将视频帧与可选 ASS RGBA 字幕切片合成为完整 RGBA8 帧缓冲。
    pub fn compose(
        &mut self,
        video: &VideoFrame,
        ass_slices: &[RgbaBitmapSlice],
    ) -> Result<ComposedRgbaFrame, String> {
        let width = video.width as usize;
        let height = video.height as usize;
        if width == 0 || height == 0 {
            return Err("视频帧宽高必须大于 0".into());
        }

        let total_bytes = width
            .checked_mul(height)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "视频帧 RGBA8 缓冲区尺寸溢出".to_owned())?;
        let mut rgba = vec![0_u8; total_bytes];

        match video.format {
            PixelFormat::Rgba8 => {
                let plane = video
                    .planes
                    .first()
                    .ok_or_else(|| "Rgba8 视频帧缺少像素平面".to_owned())?;
                let row_bytes = width
                    .checked_mul(4)
                    .ok_or_else(|| "Rgba8 行字节数溢出".to_owned())?;
                let stride = video.strides.first().copied().unwrap_or(row_bytes);
                let required = stride
                    .checked_mul(height)
                    .ok_or_else(|| "Rgba8 平面步长溢出".to_owned())?;
                if stride < row_bytes || plane.len() < required {
                    return Err("Rgba8 视频帧平面长度不足".into());
                }
                for y in 0..height {
                    let src = &plane[y * stride..y * stride + row_bytes];
                    let dst = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
                    dst.copy_from_slice(src);
                }
            }
            PixelFormat::Nv12 => {
                convert_nv12_to_rgba(video, self.color_space, &mut rgba)?;
            }
            PixelFormat::Yuv420p => {
                convert_yuv420p_to_rgba(video, self.color_space, &mut rgba)?;
            }
            PixelFormat::P010 => {
                convert_p010_to_rgba(video, self.color_space, &mut rgba)?;
            }
        }

        for slice in ass_slices {
            blend_ass_slice(&mut rgba, width, height, slice);
        }

        self.rendered_frames = self.rendered_frames.saturating_add(1);
        Ok(ComposedRgbaFrame {
            pts: video.pts,
            width: video.width,
            height: video.height,
            rgba,
        })
    }
}

fn convert_nv12_to_rgba(
    video: &VideoFrame,
    color_space: ColorSpace,
    out_rgba: &mut [u8],
) -> Result<(), String> {
    let width = video.width as usize;
    let height = video.height as usize;
    let (Some(y_plane), Some(uv_plane)) = (video.planes.first(), video.planes.get(1)) else {
        return Err("NV12 视频帧必须包含 Y 与 UV 两个平面".into());
    };
    let uv_min_stride = width
        .div_ceil(2)
        .checked_mul(2)
        .ok_or_else(|| "NV12 UV 行步长溢出".to_owned())?;
    let y_stride = video.strides.first().copied().unwrap_or(width);
    let uv_stride = video.strides.get(1).copied().unwrap_or(uv_min_stride);
    let uv_height = height.div_ceil(2);
    let y_required = y_stride
        .checked_mul(height)
        .ok_or_else(|| "NV12 Y 平面长度溢出".to_owned())?;
    let uv_required = uv_stride
        .checked_mul(uv_height)
        .ok_or_else(|| "NV12 UV 平面长度溢出".to_owned())?;
    if y_stride < width
        || uv_stride < uv_min_stride
        || y_plane.len() < y_required
        || uv_plane.len() < uv_required
    {
        return Err("NV12 平面数据长度或步长不足".into());
    }

    for row in 0..height {
        for col in 0..width {
            let y_val = (f32::from(y_plane[row * y_stride + col]) - 16.0) / 219.0;
            let uv_idx = (row / 2) * uv_stride + (col / 2) * 2;
            let u = (f32::from(uv_plane[uv_idx]) - 128.0) / 224.0;
            let v = (f32::from(uv_plane[uv_idx + 1]) - 128.0) / 224.0;

            let (r, g, b) = yuv_to_rgb(y_val, u, v, color_space);
            let dst = (row * width + col) * 4;
            out_rgba[dst] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 3] = 255;
        }
    }
    Ok(())
}

fn convert_yuv420p_to_rgba(
    video: &VideoFrame,
    color_space: ColorSpace,
    out_rgba: &mut [u8],
) -> Result<(), String> {
    let width = video.width as usize;
    let height = video.height as usize;
    let (Some(y_plane), Some(u_plane), Some(v_plane)) = (
        video.planes.first(),
        video.planes.get(1),
        video.planes.get(2),
    ) else {
        return Err("YUV420P 视频帧必须包含 Y、U、V 三个平面".into());
    };
    let uv_w = width.div_ceil(2);
    let uv_h = height.div_ceil(2);
    let y_stride = video.strides.first().copied().unwrap_or(width);
    let u_stride = video.strides.get(1).copied().unwrap_or(uv_w);
    let v_stride = video.strides.get(2).copied().unwrap_or(uv_w);
    let y_req = y_stride
        .checked_mul(height)
        .ok_or_else(|| "YUV420P Y 平面长度溢出".to_owned())?;
    let u_req = u_stride
        .checked_mul(uv_h)
        .ok_or_else(|| "YUV420P U 平面长度溢出".to_owned())?;
    let v_req = v_stride
        .checked_mul(uv_h)
        .ok_or_else(|| "YUV420P V 平面长度溢出".to_owned())?;
    if y_stride < width
        || u_stride < uv_w
        || v_stride < uv_w
        || y_plane.len() < y_req
        || u_plane.len() < u_req
        || v_plane.len() < v_req
    {
        return Err("YUV420P 平面数据长度或步长不足".into());
    }

    for row in 0..height {
        for col in 0..width {
            let y_val = (f32::from(y_plane[row * y_stride + col]) - 16.0) / 219.0;
            let u = (f32::from(u_plane[(row / 2) * u_stride + (col / 2)]) - 128.0) / 224.0;
            let v = (f32::from(v_plane[(row / 2) * v_stride + (col / 2)]) - 128.0) / 224.0;
            let (r, g, b) = yuv_to_rgb(y_val, u, v, color_space);
            let dst = (row * width + col) * 4;
            out_rgba[dst] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 3] = 255;
        }
    }
    Ok(())
}

fn convert_p010_to_rgba(
    video: &VideoFrame,
    color_space: ColorSpace,
    out_rgba: &mut [u8],
) -> Result<(), String> {
    let width = video.width as usize;
    let height = video.height as usize;
    let (Some(y_plane), Some(uv_plane)) = (video.planes.first(), video.planes.get(1)) else {
        return Err("P010 视频帧必须包含 Y 与 UV 两个 16-bit 平面".into());
    };
    let y_min_stride = width
        .checked_mul(2)
        .ok_or_else(|| "P010 Y 行步长溢出".to_owned())?;
    let uv_min_stride = width
        .div_ceil(2)
        .checked_mul(4)
        .ok_or_else(|| "P010 UV 行步长溢出".to_owned())?;
    let y_stride = video.strides.first().copied().unwrap_or(y_min_stride);
    let uv_stride = video.strides.get(1).copied().unwrap_or(uv_min_stride);
    let uv_h = height.div_ceil(2);
    let y_req = y_stride
        .checked_mul(height)
        .ok_or_else(|| "P010 Y 平面长度溢出".to_owned())?;
    let uv_req = uv_stride
        .checked_mul(uv_h)
        .ok_or_else(|| "P010 UV 平面长度溢出".to_owned())?;
    if y_stride < y_min_stride
        || uv_stride < uv_min_stride
        || y_plane.len() < y_req
        || uv_plane.len() < uv_req
    {
        return Err("P010 平面数据长度或步长不足".into());
    }

    for row in 0..height {
        for col in 0..width {
            let y_off = row * y_stride + col * 2;
            let y10 = u16::from_le_bytes([y_plane[y_off], y_plane[y_off + 1]]) >> 6;
            let uv_off = (row / 2) * uv_stride + (col / 2) * 4;
            let u10 = u16::from_le_bytes([uv_plane[uv_off], uv_plane[uv_off + 1]]) >> 6;
            let v10 = u16::from_le_bytes([uv_plane[uv_off + 2], uv_plane[uv_off + 3]]) >> 6;

            // 10-bit Studio Range：Y [64..940]，UV [64..960] 中心 512
            let y_val = (f32::from(y10) - 64.0) / 876.0;
            let u = (f32::from(u10) - 512.0) / 896.0;
            let v = (f32::from(v10) - 512.0) / 896.0;
            let (r, g, b) = yuv_to_rgb(y_val, u, v, color_space);
            let dst = (row * width + col) * 4;
            out_rgba[dst] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
            out_rgba[dst + 3] = 255;
        }
    }
    Ok(())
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

fn blend_ass_slice(canvas: &mut [u8], canvas_w: usize, canvas_h: usize, slice: &RgbaBitmapSlice) {
    let slice_w = slice.width as usize;
    let slice_h = slice.height as usize;
    let Some(row_bytes) = slice_w.checked_mul(4) else {
        return;
    };
    if slice_w == 0 || slice_h == 0 || slice.stride < row_bytes {
        return;
    }

    let canvas_w_i64 = canvas_w as i64;
    let canvas_h_i64 = canvas_h as i64;

    for sy in 0..slice_h {
        let dy = i64::from(slice.y) + (sy as i64);
        if dy < 0 || dy >= canvas_h_i64 {
            continue;
        }
        let Some(row_start) = sy.checked_mul(slice.stride) else {
            break;
        };
        let Some(row_end) = row_start.checked_add(row_bytes) else {
            break;
        };
        if row_end > slice.rgba.len() {
            break;
        }
        for sx in 0..slice_w {
            let dx = i64::from(slice.x) + (sx as i64);
            if dx < 0 || dx >= canvas_w_i64 {
                continue;
            }
            let src_idx = row_start + sx * 4;
            let dst_idx = ((dy as usize) * canvas_w + (dx as usize)) * 4;

            let sa = u32::from(slice.rgba[src_idx + 3]);
            if sa == 0 {
                continue;
            }
            let inv_a = 255 - sa;
            for c in 0..3 {
                let s = u32::from(slice.rgba[src_idx + c]);
                let d = u32::from(canvas[dst_idx + c]);
                canvas[dst_idx + c] = ((s * sa + d * inv_a) / 255) as u8;
            }
            canvas[dst_idx + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use aoidos_media::HwAccelBackend;

    use super::*;

    #[test]
    fn wgsl_shaders_are_embedded_and_non_empty() {
        assert!(NV12_TO_RGBA_WGSL.contains("fs_nv12_to_rgba"));
        assert!(P010_TO_RGBA_WGSL.contains("fs_p010_to_rgba"));
        assert!(ASS_OVERLAY_WGSL.contains("fs_ass_overlay"));
    }

    #[test]
    fn frame_sync_evaluates_drop_present_and_wait() {
        let mut clock = AudioMasterClock::new();
        clock.advance_to(1_000);
        assert_eq!(
            evaluate_frame_sync(Pts::from_millis(950), &clock, 20),
            FrameSyncDecision::DropLate
        );
        assert_eq!(
            evaluate_frame_sync(Pts::from_millis(1_010), &clock, 20),
            FrameSyncDecision::PresentNow
        );
        assert_eq!(
            evaluate_frame_sync(Pts::from_millis(1_080), &clock, 20),
            FrameSyncDecision::WaitMs(80)
        );
    }

    #[test]
    fn composer_converts_nv12_and_blends_ass_slice_with_clipping() {
        // 2x2 纯白 NV12（Y=235, U=128, V=128）
        let video = VideoFrame {
            pts: Pts::from_millis(100),
            width: 2,
            height: 2,
            format: PixelFormat::Nv12,
            backend: HwAccelBackend::Software,
            planes: vec![vec![235, 235, 235, 235], vec![128, 128]],
            strides: vec![2, 2],
        };
        // 在 (-1, 0) 叠加 2x1 红色半透明切片，测试左边界裁剪
        let ass = RgbaBitmapSlice {
            x: -1,
            y: 0,
            width: 2,
            height: 1,
            stride: 8,
            rgba: vec![255, 0, 0, 255, 255, 0, 0, 255],
        };

        let mut composer = FrameComposer::default();
        let composed = match composer.compose(&video, &[ass]) {
            Ok(frame) => frame,
            Err(err) => panic!("视频合成失败：{err}"),
        };
        assert_eq!(composer.rendered_frames(), 1);
        // (0, 0) 被红色不透明 ASS 像素覆盖
        assert_eq!(&composed.rgba[0..4], &[255, 0, 0, 255]);
        // (1, 0) 保留纯白背景
        assert_eq!(&composed.rgba[4..8], &[255, 255, 255, 255]);
    }

    #[test]
    fn composer_converts_yuv420p_and_p010_white_frames() {
        let mut composer = FrameComposer::new(ColorSpace::Bt2020);
        // 2x2 纯白 YUV420P
        let yuv = VideoFrame {
            pts: Pts::from_millis(200),
            width: 2,
            height: 2,
            format: PixelFormat::Yuv420p,
            backend: HwAccelBackend::Software,
            planes: vec![vec![235; 4], vec![128], vec![128]],
            strides: vec![2, 1, 1],
        };
        let composed_yuv = match composer.compose(&yuv, &[]) {
            Ok(v) => v,
            Err(err) => panic!("YUV420P 转换失败：{err}"),
        };
        assert_eq!(&composed_yuv.rgba[0..4], &[255, 255, 255, 255]);

        // 2x2 纯白 P010（Y10=940 -> <<6, U10=V10=512 -> <<6）
        let y_le = (940_u16 << 6).to_le_bytes();
        let uv_le = (512_u16 << 6).to_le_bytes();
        let p010 = VideoFrame {
            pts: Pts::from_millis(300),
            width: 2,
            height: 2,
            format: PixelFormat::P010,
            backend: HwAccelBackend::Software,
            planes: vec![
                vec![
                    y_le[0], y_le[1], y_le[0], y_le[1], y_le[0], y_le[1], y_le[0], y_le[1],
                ],
                vec![uv_le[0], uv_le[1], uv_le[0], uv_le[1]],
            ],
            strides: vec![4, 4],
        };
        let composed_p010 = match composer.compose(&p010, &[]) {
            Ok(v) => v,
            Err(err) => panic!("P010 转换失败：{err}"),
        };
        assert_eq!(&composed_p010.rgba[0..4], &[255, 255, 255, 255]);

        // 3x3 奇数尺寸 + 填充步长（padded stride）边界验证
        let odd_yuv = VideoFrame {
            pts: Pts::from_millis(400),
            width: 3,
            height: 3,
            format: PixelFormat::Yuv420p,
            backend: HwAccelBackend::Software,
            planes: vec![vec![235; 4 * 3], vec![128; 4 * 2], vec![128; 4 * 2]],
            strides: vec![4, 4, 4],
        };
        assert!(composer.compose(&odd_yuv, &[]).is_ok());
    }
}
