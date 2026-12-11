//! `echo-media`：L2 媒体适配层。
//!
//! 严格消费 `aoidos-kit::aoidos-media` 的纯安全 Rust 抽象（零裸 FFI、零 `unsafe`、零 `cxx`），
//! 负责双解复用器预读窗口规划、硬解降级策略与 ASS 特效字幕渲染调度。

use aoidos_media::{
    AssCanvasSize, AssRenderer, AudioPcmChunk, DemuxRole, HwAccelPolicy, LibAssRenderer,
    MediaError, NullAssRenderer, Pts, RgbaBitmapSlice,
};
use aoidos_platform::host::HOST_OS;
use echo_core::AudioMasterClock;

pub mod pipeline;

pub use pipeline::{PlaybackPipeline, PumpStats, QueueBounds, SyntheticMediaDecoder};

/// AI 预读解复用器默认超前播放窗口（毫秒，契约区间 15–30 秒）。
pub const DEFAULT_PREFETCH_LOOKAHEAD_MS: i64 = 20_000;

/// 双解复用器调度配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualDemuxConfig {
    pub playback_hw_policy: HwAccelPolicy,
    pub prefetch_lookahead_ms: i64,
}

impl Default for DualDemuxConfig {
    fn default() -> Self {
        Self {
            playback_hw_policy: HwAccelPolicy::platform_default(HOST_OS),
            prefetch_lookahead_ms: DEFAULT_PREFETCH_LOOKAHEAD_MS,
        }
    }
}

impl DualDemuxConfig {
    /// 根据主时钟当前 PTS 计算 AI 预读解复用器的目标截止时间戳（毫秒）。
    #[must_use]
    pub fn prefetch_target_ms(&self, clock: &AudioMasterClock) -> i64 {
        let lookahead = self.prefetch_lookahead_ms.clamp(15_000, 30_000);
        clock.pts_ms().saturating_add(lookahead)
    }

    /// 返回两个解复用器角色标识（播放 + AI 预读）。
    #[must_use]
    pub const fn roles() -> [DemuxRole; 2] {
        [DemuxRole::Playback, DemuxRole::AiPrefetch]
    }
}

/// 将解码后的音频块转换为 `aoidos-asr-worker` 要求的 16kHz Mono `f32` PCM。
pub fn prepare_asr_audio(chunk: &AudioPcmChunk) -> Result<AudioPcmChunk, MediaError> {
    chunk.to_asr_pcm_16k_mono()
}

/// 动态 ASS 字幕光栅化后端：优先使用原生 `libass`，未启用或不可用时透明降级为 `NullAssRenderer`。
pub enum DynamicAssRenderer {
    Native(LibAssRenderer),
    Null(NullAssRenderer),
}

impl DynamicAssRenderer {
    /// 尝试初始化原生 `libass` 渲染器；未启用 `native-media` 或动态库不可用时自动降级。
    #[must_use]
    pub fn try_native_or_null(width: u32, height: u32) -> Self {
        let size = AssCanvasSize {
            width: width.max(1),
            height: height.max(1),
        };
        match LibAssRenderer::new(size) {
            Ok(native) => Self::Native(native),
            Err(_) => {
                let mut null = NullAssRenderer::new();
                let _ = null.set_canvas_size(size);
                Self::Null(null)
            }
        }
    }

    #[must_use]
    pub const fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }
}

impl AssRenderer for DynamicAssRenderer {
    fn set_canvas_size(&mut self, size: AssCanvasSize) -> Result<(), MediaError> {
        match self {
            Self::Native(r) => r.set_canvas_size(size),
            Self::Null(r) => r.set_canvas_size(size),
        }
    }

    fn load_track(&mut self, ass_script: &[u8]) -> Result<(), MediaError> {
        match self {
            Self::Native(r) => r.load_track(ass_script),
            Self::Null(r) => r.load_track(ass_script),
        }
    }

    fn render_frame(&mut self, pts: Pts) -> Result<Vec<RgbaBitmapSlice>, MediaError> {
        match self {
            Self::Native(r) => r.render_frame(pts),
            Self::Null(r) => r.render_frame(pts),
        }
    }
}

/// 包装 `aoidos-media::AssRenderer` 供渲染管线拉取 RGBA 字幕位图切片。
pub struct SubtitleOverlayEngine<R: AssRenderer = DynamicAssRenderer> {
    renderer: R,
}

impl SubtitleOverlayEngine<DynamicAssRenderer> {
    /// 优先使用原生 `libass` 创建字幕光栅化引擎，不可用时自动降级为空渲染器。
    #[must_use]
    pub fn try_native_or_null(width: u32, height: u32) -> Self {
        Self {
            renderer: DynamicAssRenderer::try_native_or_null(width, height),
        }
    }

    /// 创建无头/降级空字幕光栅化引擎。
    #[must_use]
    pub const fn null() -> Self {
        Self {
            renderer: DynamicAssRenderer::Null(NullAssRenderer::new()),
        }
    }

    #[must_use]
    pub const fn is_native(&self) -> bool {
        self.renderer.is_native()
    }
}

impl<R: AssRenderer> SubtitleOverlayEngine<R> {
    #[must_use]
    pub fn new(renderer: R) -> Self {
        Self { renderer }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), MediaError> {
        self.renderer
            .set_canvas_size(AssCanvasSize { width, height })
    }

    pub fn load_ass(&mut self, script: &[u8]) -> Result<(), MediaError> {
        self.renderer.load_track(script)
    }

    pub fn render_at(&mut self, pts_ms: i64) -> Result<Vec<RgbaBitmapSlice>, MediaError> {
        self.renderer.render_frame(Pts::from_millis(pts_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_demux_clamps_prefetch_window_to_15_to_30_seconds() {
        let mut clock = AudioMasterClock::new();
        clock.advance_to(10_000);

        let too_short = DualDemuxConfig {
            playback_hw_policy: HwAccelPolicy::software_only(),
            prefetch_lookahead_ms: 5_000,
        };
        assert_eq!(too_short.prefetch_target_ms(&clock), 25_000);

        let too_long = DualDemuxConfig {
            playback_hw_policy: HwAccelPolicy::software_only(),
            prefetch_lookahead_ms: 60_000,
        };
        assert_eq!(too_long.prefetch_target_ms(&clock), 40_000);
        assert_eq!(
            DualDemuxConfig::roles(),
            [DemuxRole::Playback, DemuxRole::AiPrefetch]
        );
    }

    #[test]
    fn prepare_asr_audio_and_null_overlay_engine_work_safely() {
        let chunk = AudioPcmChunk {
            pts: Pts::from_millis(500),
            sample_rate: 32_000,
            channels: 2,
            samples: vec![0.5, 0.5, 0.5, 0.5],
        };
        let asr = match prepare_asr_audio(&chunk) {
            Ok(v) => v,
            Err(err) => panic!("音频预处理失败：{err}"),
        };
        assert_eq!(asr.sample_rate, 16_000);
        assert_eq!(asr.channels, 1);

        let mut overlay = SubtitleOverlayEngine::null();
        assert!(overlay.resize(1920, 1080).is_ok());
        assert!(overlay.load_ass(b"[Script Info]\n").is_ok());
        assert!(matches!(overlay.render_at(1_000), Ok(slices) if slices.is_empty()));
    }
}
