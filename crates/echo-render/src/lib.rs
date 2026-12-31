//! `echo-render`：L2 视频帧合成与 ASS 特效字幕 RGBA 叠加层。
//!
//! - 共用输入平面校验与字幕裁剪，提供软件合成器和桌面 GPU 使用的 WGSL 源码。
//! - Slint、wgpu 资源及窗口生命周期由桌面适配器管理。

use aoidos_media::{HwAccelBackend, PixelFormat, Pts, RgbaBitmapSlice, VideoFrame};
use echo_core::AudioMasterClock;

mod planes;
mod software;

pub use planes::{Plane, VideoPlanes, clip_overlay};

/// 生成一帧动态测试/演示视频帧（用于验证 `VideoFrame -> FrameComposer -> Slint Image` 全链路）。
#[must_use]
pub fn generate_demo_video_frame(width: u32, height: u32, pts_ms: i64) -> VideoFrame {
    let w = width.clamp(2, 1920) as usize;
    let h = height.clamp(2, 1080) as usize;
    let mut rgba = vec![0_u8; w * h * 4];
    let phase = ((pts_ms.max(0) / 16) % w as i64) as usize;

    for y in 0..h {
        let vy = ((y * 120) / h) as u8;
        for x in 0..w {
            let shifted = (x + phase) % w;
            let vx = ((shifted * 140) / w) as u8;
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

/// 桌面合成管线共用的顶点和片段着色器，支持四种视频格式与 RGBA 字幕。
pub const GPU_COMPOSITION_WGSL: &str = include_str!("../shaders/gpu_composition.wgsl");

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
        let prepared = self.prepare(video, ass_slices)?;
        let mut rgba = vec![0; prepared.required_bytes()];
        prepared.render_into(&mut rgba)?;
        Ok(ComposedRgbaFrame {
            pts: video.pts,
            width: video.width,
            height: video.height,
            rgba,
        })
    }

    /// 在分配目标像素前校验帧尺寸、平面、步长和数据长度。
    pub fn prepare<'a>(
        &'a mut self,
        video: &'a VideoFrame,
        ass_slices: &'a [RgbaBitmapSlice],
    ) -> Result<PreparedRgbaFrame<'a>, String> {
        let total_bytes = (video.width as usize)
            .checked_mul(video.height as usize)
            .and_then(|px| px.checked_mul(4))
            .filter(|&bytes| bytes <= isize::MAX as usize)
            .ok_or_else(|| "视频帧 RGBA8 缓冲区尺寸溢出".to_owned())?;
        Ok(PreparedRgbaFrame {
            composer: self,
            planes: VideoPlanes::new(video)?,
            ass_slices,
            width: video.width,
            height: video.height,
            total_bytes,
        })
    }
}

/// 经完整输入校验的待合成帧，可用于安全分配精确大小的目标缓冲区。
#[derive(Debug)]
pub struct PreparedRgbaFrame<'a> {
    composer: &'a mut FrameComposer,
    planes: VideoPlanes<'a>,
    ass_slices: &'a [RgbaBitmapSlice],
    width: u32,
    height: u32,
    total_bytes: usize,
}

impl PreparedRgbaFrame<'_> {
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }
    #[must_use]
    pub const fn required_bytes(&self) -> usize {
        self.total_bytes
    }

    /// 将帧写入恰好匹配尺寸的目标缓冲区。
    pub fn render_into(self, rgba: &mut [u8]) -> Result<(), String> {
        if rgba.len() != self.total_bytes {
            return Err("RGBA8 目标缓冲区长度与视频帧尺寸不匹配".into());
        }
        software::convert(self.planes, self.composer.color_space, rgba);
        for slice in self.ass_slices {
            if let Some((x, y, plane)) = clip_overlay(slice, self.width, self.height) {
                software::blend(rgba, self.width, x, y, plane);
            }
        }
        self.composer.rendered_frames = self.composer.rendered_frames.saturating_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use aoidos_media::HwAccelBackend;

    use super::*;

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
    }

    #[test]
    fn limited_range_chroma_matches_known_bt709_and_bt2020_pixels() -> Result<(), String> {
        // 用 Kr、Kb 和 Y = Kr·R + Kg·G + Kb·B 独立计算四个色块的期望值。
        // 每行有填充，末行仅包含可见样本。P010 低两位也参与色彩转换。
        let y = vec![126, 126, 126, 0, 126, 126, 126, 0, 126, 126, 126];
        let ten_bit = |values: &[u16]| {
            values
                .iter()
                .flat_map(|&v| (v << 6).to_le_bytes())
                .collect::<Vec<_>>()
        };
        let bt709 = [
            [220, 110, 39, 255],
            [78, 136, 200, 255],
            [198, 104, 160, 255],
            [58, 160, 14, 255],
        ];
        let bt2020 = [
            [214, 103, 38, 255],
            [81, 140, 201, 255],
            [194, 100, 160, 255],
            [63, 164, 12, 255],
        ];
        for (format, planes, strides, colors709, colors2020) in [
            (
                PixelFormat::Nv12,
                vec![y.clone(), vec![86, 179, 162, 100, 0, 0, 143, 167, 74, 89]],
                vec![4, 6],
                bt709,
                bt2020,
            ),
            (
                PixelFormat::Yuv420p,
                vec![y, vec![86, 162, 0, 143, 74], vec![179, 100, 0, 167, 89]],
                vec![4, 3, 3],
                bt709,
                bt2020,
            ),
            (
                PixelFormat::P010,
                vec![
                    ten_bit(&[503, 503, 503, 0, 503, 503, 503, 0, 503, 503, 503]),
                    ten_bit(&[345, 718, 650, 399, 0, 0, 575, 669, 298, 355]),
                ],
                vec![8, 12],
                [
                    [220, 109, 40, 255],
                    [77, 135, 201, 255],
                    [198, 104, 161, 255],
                    [57, 160, 15, 255],
                ],
                [
                    [214, 102, 38, 255],
                    [80, 140, 202, 255],
                    [194, 99, 162, 255],
                    [62, 163, 13, 255],
                ],
            ),
        ] {
            let video = VideoFrame {
                pts: Pts::from_millis(0),
                width: 3,
                height: 3,
                format,
                backend: HwAccelBackend::Software,
                planes,
                strides,
            };
            for (space, [a, b, c, d]) in [
                (ColorSpace::Bt709, colors709),
                (ColorSpace::Bt2020, colors2020),
            ] {
                let actual = FrameComposer::new(space).compose(&video, &[])?;
                assert_eq!(
                    actual.rgba,
                    [a, a, b, a, a, b, c, c, d].as_flattened(),
                    "{format:?} {space:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn overlay_alpha_matches_gpu_blending_on_translucent_rgba() -> Result<(), String> {
        let video = VideoFrame {
            pts: Pts::from_millis(0),
            width: 4,
            height: 1,
            format: PixelFormat::Rgba8,
            backend: HwAccelBackend::Software,
            planes: vec![vec![
                0, 0, 255, 0, 0, 0, 255, 64, 0, 0, 255, 255, 0, 0, 255, 13,
            ]],
            strides: vec![16],
        };
        let ass = RgbaBitmapSlice {
            x: 0,
            y: 0,
            width: 4,
            height: 1,
            stride: 16,
            rgba: vec![255, 0, 0, 128, 255, 0, 0, 128, 255, 0, 0, 128, 255, 0, 0, 0],
        };
        let frame = FrameComposer::default().compose(&video, &[ass])?;
        assert_eq!(
            frame.rgba,
            [
                128, 0, 127, 128, 128, 0, 127, 160, 128, 0, 127, 255, 0, 0, 255, 13
            ]
        );
        Ok(())
    }

    #[test]
    fn overlapping_faint_subtitles_avoid_repeated_downward_rounding() -> Result<(), String> {
        let video = VideoFrame {
            pts: Pts::from_millis(0),
            width: 1,
            height: 1,
            format: PixelFormat::Rgba8,
            backend: HwAccelBackend::Software,
            planes: vec![vec![100, 0, 255, 255]],
            strides: vec![4],
        };
        let layer = RgbaBitmapSlice {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            stride: 4,
            rgba: vec![0, 255, 0, 1],
        };
        let frame = FrameComposer::default().compose(&video, &[layer.clone(), layer])?;
        // 红色每层减少不到半个码值。绿色和蓝色每层相差约一个码值。
        assert_eq!(frame.rgba, [100, 2, 253, 255]);
        Ok(())
    }

    #[test]
    fn prepared_render_matches_compose_and_rejects_bad_targets_without_counting()
    -> Result<(), String> {
        let video = VideoFrame {
            pts: Pts::from_millis(1),
            width: 3,
            height: 1,
            format: PixelFormat::Rgba8,
            backend: HwAccelBackend::Software,
            planes: vec![vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255]],
            strides: vec![12],
        };
        let mut direct = FrameComposer::default();
        let expected = direct.compose(&video, &[])?;
        let mut target_composer = FrameComposer::default();
        let prepared = target_composer.prepare(&video, &[])?;
        assert_eq!(prepared.required_bytes(), 12);
        let mut target = vec![0; prepared.required_bytes()];
        prepared.render_into(&mut target)?;
        assert_eq!(target, expected.rgba);
        assert_eq!(target_composer.rendered_frames(), 1);

        let prepared = target_composer.prepare(&video, &[])?;
        assert_eq!(
            prepared.render_into(&mut [0; 11]).err().as_deref(),
            Some("RGBA8 目标缓冲区长度与视频帧尺寸不匹配")
        );
        assert_eq!(target_composer.rendered_frames(), 1);
        Ok(())
    }

    #[test]
    fn accepts_padding_between_rows_but_requires_the_last_visible_pixel() -> Result<(), String> {
        let mut video = VideoFrame {
            pts: Pts::from_millis(0),
            width: 1,
            height: 2,
            format: PixelFormat::Rgba8,
            backend: HwAccelBackend::Software,
            planes: vec![vec![1, 2, 3, 4, 0, 5, 6, 7, 8]],
            strides: vec![5],
        };
        let mut composer = FrameComposer::default();
        assert_eq!(
            composer.compose(&video, &[])?.rgba,
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
        video.planes[0].pop();
        assert_eq!(
            composer.prepare(&video, &[]).err().as_deref(),
            Some("Rgba8 平面数据长度或步长不足")
        );
        assert_eq!(composer.rendered_frames(), 1);

        video.format = PixelFormat::Nv12;
        video.strides = vec![2, usize::MAX];
        video.planes = vec![vec![16, 0, 235], vec![128, 128]];
        assert_eq!(
            composer.compose(&video, &[])?.rgba,
            [0, 0, 0, 255, 255, 255, 255, 255]
        );
        video.strides[0] = usize::MAX;
        assert_eq!(
            composer.prepare(&video, &[]).err().as_deref(),
            Some("NV12 Y 平面长度溢出")
        );
        assert_eq!(composer.rendered_frames(), 2);
        Ok(())
    }

    #[test]
    fn invalid_frame_planes_are_rejected_before_target_allocation() {
        let invalid = VideoFrame {
            pts: Pts::from_millis(0),
            width: 3,
            height: 3,
            format: PixelFormat::Nv12,
            backend: HwAccelBackend::Software,
            planes: vec![vec![0; 8], vec![128; 8]],
            strides: vec![2, 4],
        };
        let mut composer = FrameComposer::default();
        assert_eq!(
            composer.prepare(&invalid, &[]).err().as_deref(),
            Some("NV12 Y 平面数据长度或步长不足")
        );
        assert_eq!(composer.rendered_frames(), 0);
    }
}
