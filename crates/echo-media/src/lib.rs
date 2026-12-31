//! `echo-media`：L2 媒体适配层。
//!
//! 严格消费 `aoidos-kit::aoidos-media` 的纯安全 Rust 抽象（零裸 FFI、零 `unsafe`、零 `cxx`），
//! 负责双解复用器预读窗口规划、硬解降级策略与 ASS 特效字幕渲染调度。

use aoidos_media::{
    AssCanvasSize, AssRenderer, AudioPcmChunk, DemuxRole, FfmpegDecoder, HwAccelPolicy,
    LibAssRenderer, MediaDecoder, MediaError, NullAssRenderer, Pts, RgbaBitmapSlice,
};
use aoidos_platform::host::HOST_OS;
use echo_core::AudioMasterClock;

pub mod asr_prefetch;
mod background_playback;
pub mod pipeline;

pub use asr_prefetch::BackgroundAsrPrefetch;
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
pub fn prepare_asr_audio(chunk: AudioPcmChunk) -> Result<AudioPcmChunk, MediaError> {
    chunk.into_asr_pcm_16k_mono()
}

/// 连续的 16 kHz 单声道样本与其媒体时间轴起点。
#[derive(Debug)]
pub struct AsrAudioBatch {
    pub start_ms: i64,
    pub samples: Vec<f32>,
}

impl AsrAudioBatch {
    const SAMPLE_RATE: u32 = AudioPcmChunk::ASR_TARGET_SAMPLE_RATE;
    const WINDOW_SAMPLES: usize = Self::SAMPLE_RATE as usize * 10;
    const MAX_GAP_SAMPLES: u128 = Self::SAMPLE_RATE as u128 * 120 / 1_000;

    /// 返回窗口的最后一个音频毫秒，用于持久化闭区间。
    #[must_use]
    pub fn end_ms(&self) -> i64 {
        let samples_per_ms = Self::SAMPLE_RATE as usize / 1000;
        let offset = self
            .samples
            .len()
            .div_ceil(samples_per_ms)
            .saturating_sub(1);
        self.start_ms
            .saturating_add(i64::try_from(offset).unwrap_or(i64::MAX))
    }
}

/// 将解码器的小 PCM 包聚合成适合语音检测的推理窗口。
#[derive(Default)]
pub struct AsrAudioBatcher {
    pending: Option<PendingAsrAudioBatch>,
}

#[derive(Debug)]
struct PendingAsrAudioBatch {
    start_us: i64,
    samples: Vec<f32>,
}

impl AsrAudioBatcher {
    /// 追加一个已重采样的 PCM 包。
    /// 120ms 内的间隙按 16kHz 样本补静音，重叠部分裁去，较大的 PTS 断点提交前一窗口。
    pub fn push(&mut self, chunk: AudioPcmChunk) -> Option<AsrAudioBatch> {
        self.push_prepared(PendingAsrAudioBatch::from_chunk(chunk, 0)?)
    }

    fn push_prepared(&mut self, batch: PendingAsrAudioBatch) -> Option<AsrAudioBatch> {
        if let Some(pending) = &mut self.pending {
            let gap_samples = pending.gap_samples(batch.start_us);
            if gap_samples.unsigned_abs() > AsrAudioBatch::MAX_GAP_SAMPLES {
                return self
                    .pending
                    .replace(batch)
                    .map(PendingAsrAudioBatch::into_public);
            }
            if gap_samples > 0 {
                pending
                    .samples
                    .resize(pending.samples.len() + gap_samples as usize, 0.0);
            }
            let skip = (-gap_samples).max(0) as usize;
            pending
                .samples
                .extend_from_slice(&batch.samples[skip.min(batch.samples.len())..]);
        } else {
            self.pending = Some(batch);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|batch| batch.samples.len() >= AsrAudioBatch::WINDOW_SAMPLES)
        {
            return self.finish();
        }
        None
    }

    /// 提交末尾不足一个窗口的样本。
    pub fn finish(&mut self) -> Option<AsrAudioBatch> {
        self.pending.take().map(PendingAsrAudioBatch::into_public)
    }

    /// 下一有效包的首个保留样本距当前窗口末端超过 120 ms 时，先提交已有样本。
    pub fn finish_before_discontinuity(&mut self, next_pts: Pts) -> Option<AsrAudioBatch> {
        let pending = self.pending.as_ref()?;
        if pending.gap_samples(next_pts.as_micros()).unsigned_abs() > AsrAudioBatch::MAX_GAP_SAMPLES
        {
            self.finish()
        } else {
            None
        }
    }
}

impl PendingAsrAudioBatch {
    // 时间差用微秒计算，避免毫秒截断吞掉零点或 Seek 目标前的短前缀。
    fn prefix_us(pts: Pts, start_ms: i64) -> u128 {
        let cutoff = i128::from(start_ms.max(0)) * 1_000;
        (cutoff - i128::from(pts.as_micros())).max(0) as u128
    }

    fn from_chunk(chunk: AudioPcmChunk, start_ms: i64) -> Option<Self> {
        let mut samples = chunk.samples;
        if samples.is_empty() {
            return None;
        }
        let mut start_us = chunk.pts.as_micros();
        let delta = Self::prefix_us(chunk.pts, start_ms);
        if delta > 0 {
            let rate = u128::from(AsrAudioBatch::SAMPLE_RATE);
            let skip = (delta * rate).div_ceil(1_000_000);
            if skip >= samples.len() as u128 {
                return None;
            }
            let skipped_us = (skip * 1_000_000).div_ceil(rate);
            start_us = i64::try_from(i128::from(start_us) + skipped_us as i128).ok()?;
            samples.drain(..skip as usize);
        }
        Some(Self { start_us, samples })
    }

    fn gap_samples(&self, next_us: i64) -> i128 {
        let elapsed_us = i128::from(next_us) - i128::from(self.start_us);
        round_sample_delta(
            elapsed_us * i128::from(AsrAudioBatch::SAMPLE_RATE)
                - self.samples.len() as i128 * 1_000_000,
        )
    }

    fn into_public(self) -> AsrAudioBatch {
        AsrAudioBatch {
            start_ms: self.start_us / 1_000,
            samples: self.samples,
        }
    }
}

fn round_sample_delta(sample_numerator: i128) -> i128 {
    let half_sample = 500_000;
    if sample_numerator < 0 {
        -((-sample_numerator + half_sample) / 1_000_000)
    } else {
        (sample_numerator + half_sample) / 1_000_000
    }
}

/// 为无头任务顺序解码真正的音频流。
pub struct AsrAudioReader {
    decoder: FfmpegDecoder,
    batcher: AsrAudioBatcher,
}

impl AsrAudioReader {
    /// 以 AI 预读角色打开媒体，对解码失败直接返回错误。
    pub fn open(path: &std::path::Path) -> Result<Self, MediaError> {
        let decoder =
            FfmpegDecoder::open(path, DemuxRole::AiPrefetch, HwAccelPolicy::software_only())?;
        Ok(Self {
            decoder,
            batcher: AsrAudioBatcher::default(),
        })
    }

    /// 返回下一个 16 kHz 音频窗口，直到读完整条音轨。
    pub fn next_batch(&mut self) -> Result<Option<AsrAudioBatch>, MediaError> {
        while let Some(chunk) = self.decoder.next_audio_chunk()? {
            if let Some(batch) = self.batcher.push(prepare_asr_audio(chunk)?) {
                return Ok(Some(batch));
            }
        }
        Ok(self.batcher.finish())
    }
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

    fn asr_chunk(start_us: i64, samples: &[f32]) -> AudioPcmChunk {
        AudioPcmChunk {
            pts: Pts::from_micros(start_us),
            sample_rate: AsrAudioBatch::SAMPLE_RATE,
            channels: 1,
            samples: samples.to_vec(),
        }
    }

    #[test]
    fn asr_batcher_preserves_short_gaps_and_overlaps_on_sample_timeline() {
        let mut gap_batcher = AsrAudioBatcher::default();
        assert!(
            gap_batcher
                .push(asr_chunk(0, &[1.0, 2.0, 3.0, 4.0]))
                .is_none()
        );
        assert!(gap_batcher.push(asr_chunk(375, &[5.0, 6.0, 7.0])).is_none());
        let gap = match gap_batcher.finish() {
            Some(batch) => batch,
            None => panic!("短间隙后的 PCM 窗口应当保留"),
        };
        assert_eq!(gap.start_ms, 0);
        assert_eq!(gap.samples, [1.0, 2.0, 3.0, 4.0, 0.0, 0.0, 5.0, 6.0, 7.0]);

        let mut overlap_batcher = AsrAudioBatcher::default();
        assert!(
            overlap_batcher
                .push(asr_chunk(0, &[1.0, 2.0, 3.0, 4.0]))
                .is_none()
        );
        assert!(
            overlap_batcher
                .push(asr_chunk(125, &[3.0, 4.0, 5.0, 6.0]))
                .is_none()
        );
        let overlap = match overlap_batcher.finish() {
            Some(batch) => batch,
            None => panic!("重叠后的 PCM 窗口应当保留"),
        };
        assert_eq!(overlap.samples, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn asr_batcher_uses_microsecond_pts_and_splits_large_discontinuities() {
        let mut jitter_batcher = AsrAudioBatcher::default();
        assert!(jitter_batcher.push(asr_chunk(0, &[1.0; 8])).is_none());
        assert!(jitter_batcher.push(asr_chunk(509, &[2.0; 8])).is_none());
        let jitter = match jitter_batcher.finish() {
            Some(batch) => batch,
            None => panic!("亚样本量化误差应与相邻 PCM 连续合并"),
        };
        assert_eq!(jitter.samples.len(), 16);

        let mut batcher = AsrAudioBatcher::default();
        assert!(batcher.push(asr_chunk(0, &[1.0; 8])).is_none());
        assert!(batcher.push(asr_chunk(532, &[2.0; 8])).is_none());
        let joined = match batcher.finish() {
            Some(batch) => batch,
            None => panic!("微秒 PTS 应将亚毫秒间隙对齐至一个样本"),
        };
        assert_eq!(joined.samples.len(), 17);
        assert_eq!(joined.samples[8], 0.0);

        assert!(batcher.push(asr_chunk(1_000, &[1.0; 8])).is_none());
        let completed = batcher.push(asr_chunk(200_000, &[2.0; 8]));
        assert!(matches!(completed, Some(batch) if batch.samples == [1.0; 8]));
        let next = match batcher.finish() {
            Some(batch) => batch,
            None => panic!("较大时间断点应开启新窗口"),
        };
        assert_eq!(next.start_ms, 200);
        assert_eq!(next.samples, [2.0; 8]);
    }

    #[test]
    fn asr_preview_and_push_use_the_same_discontinuity_boundary() {
        // 首包从 200 ms 播放至 201 ms。两侧恰好 120 ms 时继续聚合，多一个样本即断开。
        for (next_us, split) in [
            (321_000, false),
            (321_063, true),
            (81_000, false),
            (80_937, true),
        ] {
            let start = || {
                let mut batcher = AsrAudioBatcher::default();
                assert!(batcher.push(asr_chunk(200_000, &[1.0; 16])).is_none());
                batcher
            };
            let preview = start().finish_before_discontinuity(Pts::from_micros(next_us));
            let mut actual = start();
            let completed = actual.push(asr_chunk(next_us, &[2.0; 16]));
            assert_eq!(preview.is_some(), split, "预读 PTS {next_us}");
            assert_eq!(completed.is_some(), split, "追加 PTS {next_us}");
            let Some(batch) = actual.finish() else {
                panic!("PTS {next_us} 应有待提交的窗口");
            };
            if split {
                assert_eq!(batch.samples, [2.0; 16]);
            } else if next_us < 200_000 {
                assert_eq!(batch.samples, [1.0; 16]);
            } else {
                assert_eq!(batch.samples.len(), 16 + 1_920 + 16);
                assert!(batch.samples[16..1_936].iter().all(|&v| v == 0.0));
                assert_eq!(&batch.samples[1_936..], &[2.0; 16]);
            }
        }
    }

    #[test]
    fn asr_batcher_ignores_empty_pcm_chunks() {
        let mut batcher = AsrAudioBatcher::default();
        assert!(batcher.push(asr_chunk(0, &[])).is_none());
        assert!(batcher.finish().is_none());
    }

    #[test]
    fn asr_batcher_discards_fully_negative_audio_without_dropping_zero_pts_audio() {
        let mut batcher = AsrAudioBatcher::default();
        assert!(batcher.push(asr_chunk(i64::MIN, &[1.0; 160])).is_none());
        assert!(batcher.push(asr_chunk(-10_000, &[1.0; 160])).is_none());
        assert!(batcher.push(asr_chunk(0, &[2.0; 160])).is_none());

        let batch = match batcher.finish() {
            Some(batch) => batch,
            None => panic!("PTS 为零的有效 PCM 应保留"),
        };
        assert_eq!(batch.start_ms, 0);
        assert_eq!(batch.samples, [2.0; 160]);
    }

    #[test]
    fn submillisecond_prefix_is_not_lost_when_previewing_or_seeking() {
        for start_ms in [0, 5_000] {
            let first = start_ms * 1_000 - 1;
            let chunk = asr_chunk(first, &[1.0]);
            assert_eq!(PendingAsrAudioBatch::prefix_us(chunk.pts, start_ms), 1);
            assert!(PendingAsrAudioBatch::from_chunk(chunk, start_ms).is_none());
            let Some(kept) =
                PendingAsrAudioBatch::from_chunk(asr_chunk(first, &[1.0, 2.0]), start_ms)
            else {
                panic!("应保留目标后的样本");
            };
            assert_eq!(kept.samples, [2.0]);
            assert_eq!(kept.start_us, start_ms * 1_000 + 62);
        }
    }

    #[test]
    fn asr_batcher_clips_negative_prefix_and_keeps_audio_after_zero() {
        let mut batcher = AsrAudioBatcher::default();
        let mut samples = vec![1.0; 160];
        samples.extend([2.0; 160]);
        assert!(batcher.push(asr_chunk(-10_000, &samples)).is_none());

        let batch = match batcher.finish() {
            Some(batch) => batch,
            None => panic!("横跨零点的有效 PCM 应保留"),
        };
        assert_eq!(batch.start_ms, 0);
        assert_eq!(batch.samples, [2.0; 160]);
    }

    #[test]
    fn asr_batcher_flushes_before_sparse_next_window_but_keeps_contiguous_audio() {
        let mut batcher = AsrAudioBatcher::default();
        assert!(batcher.push(asr_chunk(0, &[1.0; 160])).is_none());
        assert!(
            batcher
                .finish_before_discontinuity(Pts::from_millis(10))
                .is_none()
        );
        let completed = batcher.finish_before_discontinuity(Pts::from_millis(60_000));
        assert!(matches!(completed, Some(batch) if batch.samples == [1.0; 160]));
    }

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
        let asr = match prepare_asr_audio(chunk) {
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
