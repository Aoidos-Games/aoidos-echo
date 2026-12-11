//! 双解复用器播放与 AI 预读管线（纯安全 Rust）。
//!
//! - 封装主播放解复用器（[`DemuxRole::Playback`]）与 AI 预读解复用器（[`DemuxRole::AiPrefetch`]）；
//! - 维护有界视频帧队列、播放音频队列与 16kHz Mono ASR 预读队列，防止内存无界增长；
//! - 当本地尚未拉取 `aoidos-sdk-media` 动态库或未启用 `native-ffmpeg` 时，自动优雅降级至
//!   [`SyntheticMediaDecoder`]，确保上层播放主循环、音频主时钟与字幕同步链路全量可验证。

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use aoidos_media::{
    AudioPcmChunk, AudioStreamInfo, DemuxRole, FfmpegDecoder, HwAccelBackend, HwAccelPolicy,
    MediaDecoder, MediaError, MediaInfo, PixelFormat, Pts, VideoFrame, VideoStreamInfo,
};
use echo_core::AudioMasterClock;

use crate::{DualDemuxConfig, prepare_asr_audio};

/// 管线单次拉帧统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PumpStats {
    pub video_frames_queued: usize,
    pub audio_chunks_queued: usize,
    pub reached_eof: bool,
}

/// 有界队列容量配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueBounds {
    pub max_video_frames: usize,
    pub max_audio_chunks: usize,
    pub max_asr_chunks: usize,
}

impl Default for QueueBounds {
    fn default() -> Self {
        Self {
            max_video_frames: 16,
            max_audio_chunks: 32,
            max_asr_chunks: 64,
        }
    }
}

/// 确定性合成解码器（用于未接入原生 SDK 动态库时的优雅降级与端到端闭环验证）。
#[derive(Debug, Clone)]
pub struct SyntheticMediaDecoder {
    role: DemuxRole,
    info: MediaInfo,
    width: u32,
    height: u32,
    frame_step_ms: i64,
    audio_step_ms: i64,
    next_video_ms: i64,
    next_audio_ms: i64,
    duration_ms: i64,
}

impl SyntheticMediaDecoder {
    /// 创建默认 320x180@30fps、48kHz 立体声的合成解码器。
    #[must_use]
    pub fn new(role: DemuxRole, width: u32, height: u32, duration_ms: i64) -> Self {
        let w = width.clamp(2, 1920);
        let h = height.clamp(2, 1080);
        let dur = duration_ms.max(1_000);
        let info = MediaInfo {
            duration: Some(Duration::from_millis(dur as u64)),
            video_streams: vec![VideoStreamInfo {
                stream_index: 0,
                codec_name: "synthetic-rgba".to_owned(),
                width: w,
                height: h,
            }],
            audio_streams: vec![AudioStreamInfo {
                stream_index: 1,
                codec_name: "pcm_f32le".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: Some("und".to_owned()),
            }],
            subtitle_streams: Vec::new(),
        };
        Self {
            role,
            info,
            width: w,
            height: h,
            frame_step_ms: 33,
            audio_step_ms: 20,
            next_video_ms: 0,
            next_audio_ms: 0,
            duration_ms: dur,
        }
    }
}

impl MediaDecoder for SyntheticMediaDecoder {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn role(&self) -> DemuxRole {
        self.role
    }

    fn next_video_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        if self.role == DemuxRole::AiPrefetch || self.next_video_ms >= self.duration_ms {
            return Ok(None);
        }
        let pts_ms = self.next_video_ms;
        self.next_video_ms = self.next_video_ms.saturating_add(self.frame_step_ms);

        let w = self.width as usize;
        let h = self.height as usize;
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

        Ok(Some(VideoFrame {
            pts: Pts::from_millis(pts_ms),
            width: self.width,
            height: self.height,
            format: PixelFormat::Rgba8,
            backend: HwAccelBackend::Software,
            planes: vec![rgba],
            strides: vec![w * 4],
        }))
    }

    fn next_audio_chunk(&mut self) -> Result<Option<AudioPcmChunk>, MediaError> {
        if self.next_audio_ms >= self.duration_ms {
            return Ok(None);
        }
        let pts_ms = self.next_audio_ms;
        self.next_audio_ms = self.next_audio_ms.saturating_add(self.audio_step_ms);

        // 20ms @ 48kHz 立体声 = 960 帧 = 1920 个 f32 静音/极低电平采样
        let frames = (48_000_usize * (self.audio_step_ms as usize)) / 1_000;
        let samples = vec![0.0_f32; frames * 2];

        Ok(Some(AudioPcmChunk {
            pts: Pts::from_millis(pts_ms),
            sample_rate: 48_000,
            channels: 2,
            samples,
        }))
    }

    fn seek(&mut self, target: Pts) -> Result<(), MediaError> {
        let clamped = target.as_millis().clamp(0, self.duration_ms);
        self.next_video_ms = clamped;
        self.next_audio_ms = clamped;
        Ok(())
    }
}

/// 双解复用器播放与 AI 预读调度管线。
pub struct PlaybackPipeline {
    config: DualDemuxConfig,
    bounds: QueueBounds,
    playback_decoder: Box<dyn MediaDecoder>,
    prefetch_decoder: Option<Box<dyn MediaDecoder>>,
    video_queue: VecDeque<VideoFrame>,
    audio_queue: VecDeque<AudioPcmChunk>,
    asr_queue: VecDeque<AudioPcmChunk>,
    asr_eof: bool,
    last_prefetch_ms: i64,
    active_backend: HwAccelBackend,
    fallback_reason: Option<String>,
}

impl PlaybackPipeline {
    /// 使用外部注入的解码器构造管线（便于单元测试或自定义后端）。
    #[must_use]
    pub fn from_decoders(
        playback_decoder: Box<dyn MediaDecoder>,
        prefetch_decoder: Option<Box<dyn MediaDecoder>>,
        config: DualDemuxConfig,
    ) -> Self {
        let active_backend = config
            .playback_hw_policy
            .fallback_order()
            .first()
            .copied()
            .unwrap_or(HwAccelBackend::Software);
        Self {
            config,
            bounds: QueueBounds::default(),
            playback_decoder,
            prefetch_decoder,
            video_queue: VecDeque::new(),
            audio_queue: VecDeque::new(),
            asr_queue: VecDeque::new(),
            asr_eof: false,
            last_prefetch_ms: 0,
            active_backend,
            fallback_reason: None,
        }
    }

    /// 优先尝试使用 `aoidos-media::FfmpegDecoder` 打开本地媒体文件；
    /// 若原生 SDK 尚未就绪或动态库不可用，自动优雅降级为合成演示解码器并记录降级原因。
    #[must_use]
    pub fn open_or_fallback(path: &Path, config: DualDemuxConfig) -> Self {
        match FfmpegDecoder::open(path, DemuxRole::Playback, config.playback_hw_policy.clone()) {
            Ok(playback) => {
                let prefetch = FfmpegDecoder::open(
                    path,
                    DemuxRole::AiPrefetch,
                    HwAccelPolicy::software_only(),
                )
                .ok()
                .map(|dec| Box::new(dec) as Box<dyn MediaDecoder>);
                Self::from_decoders(Box::new(playback), prefetch, config)
            }
            Err(err) => {
                let mut pipe = Self::from_decoders(
                    Box::new(SyntheticMediaDecoder::new(
                        DemuxRole::Playback,
                        320,
                        180,
                        180_000,
                    )),
                    Some(Box::new(SyntheticMediaDecoder::new(
                        DemuxRole::AiPrefetch,
                        320,
                        180,
                        180_000,
                    ))),
                    config,
                );
                pipe.active_backend = HwAccelBackend::Software;
                pipe.fallback_reason = Some(err.to_string());
                pipe
            }
        }
    }

    /// 仅打开主播放解复用器，AI 预读由后台任务独立管理。
    #[must_use]
    pub fn open_playback_or_fallback(path: &Path, config: DualDemuxConfig) -> Self {
        match FfmpegDecoder::open(path, DemuxRole::Playback, config.playback_hw_policy.clone()) {
            Ok(playback) => Self::from_decoders(Box::new(playback), None, config),
            Err(err) => {
                let mut pipe = Self::from_decoders(
                    Box::new(SyntheticMediaDecoder::new(
                        DemuxRole::Playback,
                        320,
                        180,
                        180_000,
                    )),
                    None,
                    config,
                );
                pipe.active_backend = HwAccelBackend::Software;
                pipe.fallback_reason = Some(err.to_string());
                pipe
            }
        }
    }

    #[must_use]
    pub fn info(&self) -> &MediaInfo {
        self.playback_decoder.info()
    }

    #[must_use]
    pub const fn active_backend(&self) -> HwAccelBackend {
        self.active_backend
    }

    #[must_use]
    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    #[must_use]
    pub fn video_queue_len(&self) -> usize {
        self.video_queue.len()
    }

    #[must_use]
    pub fn audio_queue_len(&self) -> usize {
        self.audio_queue.len()
    }

    #[must_use]
    pub fn asr_queue_len(&self) -> usize {
        self.asr_queue.len()
    }

    /// 从主播放解复用器拉取视频帧与音频块，直至达到有界队列上限或到达 EOF。
    pub fn pump_playback(&mut self) -> Result<PumpStats, MediaError> {
        let mut stats = PumpStats::default();
        let mut video_eof = false;
        let mut audio_eof = false;

        while self.video_queue.len() < self.bounds.max_video_frames {
            match self.playback_decoder.next_video_frame()? {
                Some(frame) => {
                    self.active_backend = frame.backend;
                    self.video_queue.push_back(frame);
                    stats.video_frames_queued += 1;
                }
                None => {
                    video_eof = true;
                    break;
                }
            }
        }

        while self.audio_queue.len() < self.bounds.max_audio_chunks {
            match self.playback_decoder.next_audio_chunk()? {
                Some(chunk) => {
                    self.audio_queue.push_back(chunk);
                    stats.audio_chunks_queued += 1;
                }
                None => {
                    audio_eof = true;
                    break;
                }
            }
        }

        stats.reached_eof = video_eof && audio_eof;
        Ok(stats)
    }

    /// 按音频主时钟推进 AI 预读解复用器，超前 15–30 秒抽取 16kHz Mono `f32` PCM 供 `aoidos-asr-worker` 消费。
    pub fn pump_ai_prefetch(&mut self, clock: &AudioMasterClock) -> Result<usize, MediaError> {
        if self.asr_eof {
            return Ok(0);
        }
        let Some(prefetch) = self.prefetch_decoder.as_mut() else {
            return Ok(0);
        };
        let target_ms = self.config.prefetch_target_ms(clock);
        let mut queued = 0_usize;

        while self.asr_queue.len() < self.bounds.max_asr_chunks && self.last_prefetch_ms < target_ms
        {
            match prefetch.next_audio_chunk()? {
                Some(chunk) => {
                    let pts_ms = chunk.pts.as_millis();
                    let asr_chunk = prepare_asr_audio(&chunk)?;
                    self.last_prefetch_ms = self.last_prefetch_ms.max(pts_ms);
                    self.asr_queue.push_back(asr_chunk);
                    queued += 1;
                }
                None => {
                    self.asr_eof = true;
                    break;
                }
            }
        }

        Ok(queued)
    }

    #[must_use]
    pub fn peek_video_frame(&self) -> Option<&VideoFrame> {
        self.video_queue.front()
    }

    pub fn pop_video_frame(&mut self) -> Option<VideoFrame> {
        self.video_queue.pop_front()
    }

    #[must_use]
    pub fn peek_audio_chunk(&self) -> Option<&AudioPcmChunk> {
        self.audio_queue.front()
    }

    pub fn pop_audio_chunk(&mut self) -> Option<AudioPcmChunk> {
        self.audio_queue.pop_front()
    }

    pub fn pop_asr_chunk(&mut self) -> Option<AudioPcmChunk> {
        self.asr_queue.pop_front()
    }

    /// 返回 AI 音轨的最后一包是否已出队。
    #[must_use]
    pub fn asr_finished(&self) -> bool {
        (self.asr_eof || self.prefetch_decoder.is_none()) && self.asr_queue.is_empty()
    }

    /// 响应 Seek：清空全部待消费队列，并同步定位主播放与 AI 预读两个解复用器。
    pub fn seek(&mut self, target: Pts) -> Result<(), MediaError> {
        self.video_queue.clear();
        self.audio_queue.clear();
        self.asr_queue.clear();
        self.asr_eof = false;
        self.last_prefetch_ms = target.as_millis().max(0);
        let playback_result = self.playback_decoder.seek(target);
        let prefetch_result = self
            .prefetch_decoder
            .as_mut()
            .map_or(Ok(()), |prefetch| prefetch.seek(target));
        if prefetch_result.is_err() {
            self.asr_eof = true;
        }
        playback_result.and(prefetch_result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_falls_back_gracefully_and_pumps_bounded_queues() {
        // 先验证无原生 SDK 时 open_or_fallback 优雅降级为软件后端
        let fallback_pipe =
            PlaybackPipeline::open_or_fallback(Path::new("demo.mkv"), DualDemuxConfig::default());
        assert_eq!(fallback_pipe.active_backend(), HwAccelBackend::Software);
        assert!(fallback_pipe.fallback_reason().is_some());

        // 使用紧凑 8x8 合成帧验证完整队列拉取、AI 预读与 Seek（确保 Miri 下毫秒级完成）
        let mut pipe = PlaybackPipeline::from_decoders(
            Box::new(SyntheticMediaDecoder::new(
                DemuxRole::Playback,
                8,
                8,
                180_000,
            )),
            Some(Box::new(SyntheticMediaDecoder::new(
                DemuxRole::AiPrefetch,
                8,
                8,
                180_000,
            ))),
            DualDemuxConfig::default(),
        );

        let stats = match pipe.pump_playback() {
            Ok(v) => v,
            Err(err) => panic!("拉取播放队列失败：{err}"),
        };
        assert_eq!(stats.video_frames_queued, 16);
        assert_eq!(stats.audio_chunks_queued, 32);
        assert_eq!(pipe.video_queue_len(), 16);
        assert_eq!(pipe.audio_queue_len(), 32);

        let clock = AudioMasterClock::new();
        let asr_count = match pipe.pump_ai_prefetch(&clock) {
            Ok(v) => v,
            Err(err) => panic!("AI 预读失败：{err}"),
        };
        assert_eq!(asr_count, 64);
        let first_asr = pipe.pop_asr_chunk();
        assert!(matches!(
            first_asr,
            Some(c) if c.sample_rate == 16_000 && c.channels == 1
        ));

        // Seek 应清空队列并重定位两个解复用器
        assert!(pipe.seek(Pts::from_millis(5_000)).is_ok());
        assert_eq!(pipe.video_queue_len(), 0);
        assert_eq!(pipe.audio_queue_len(), 0);
        assert_eq!(pipe.asr_queue_len(), 0);
        assert!(pipe.pump_playback().is_ok());
        assert_eq!(
            pipe.peek_video_frame().map(|f| f.pts.as_millis()),
            Some(5_000)
        );
    }
}
