//! 双解复用器播放与 AI 预读管线（纯安全 Rust）。
//!
//! - 封装主播放解复用器（[`DemuxRole::Playback`]）与 AI 预读解复用器（[`DemuxRole::AiPrefetch`]）；
//! - 维护有界视频帧队列、播放音频队列与 16kHz Mono ASR 预读队列，防止内存无界增长；
//! - 当本地尚未拉取 `aoidos-sdk-media` 动态库或未启用 `native-ffmpeg` 时，自动优雅降级至
//!   [`SyntheticMediaDecoder`]，确保上层播放主循环、音频主时钟与字幕同步链路全量可验证。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aoidos_media::{
    AudioPcmChunk, AudioStreamInfo, DemuxRole, FfmpegDecoder, HwAccelBackend, HwAccelPolicy,
    MediaDecoder, MediaError, MediaInfo, PixelFormat, Pts, VideoFrame, VideoStreamInfo,
};
use echo_core::AudioMasterClock;

use crate::background_playback::{BackgroundPlayback, DecodedPlayback, ReadCapacity};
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

enum PlaybackSource {
    Synchronous(Box<dyn MediaDecoder>),
    Background(Box<BackgroundPlayback>),
}

// 每批只扫描一段定位前滚帧，给共享解复用器的另一条轨道留出读取机会。
const SEEK_VIDEO_READS_PER_BATCH: usize = 32;
const SEEK_AUDIO_READS_PER_BATCH: usize = 64;

#[derive(Default)]
pub(crate) struct SeekPreroll {
    video_floor: Option<Pts>,
    video_fallback: Option<VideoFrame>,
    audio_floor: Option<Pts>,
}

impl SeekPreroll {
    pub(crate) fn new(target: Pts, video_floor: Option<Pts>) -> Self {
        Self {
            video_floor,
            video_fallback: None,
            audio_floor: video_floor.map(|_| target),
        }
    }

    fn discard_audio(&mut self, chunk: &AudioPcmChunk) -> bool {
        let Some(floor) = self.audio_floor else {
            return false;
        };
        let channels = usize::from(chunk.channels);
        if channels == 0
            || chunk.sample_rate == 0
            || chunk.samples.is_empty()
            || !chunk.samples.len().is_multiple_of(channels)
        {
            return false;
        }

        // 只丢弃在定位点或之前结束的整块音频，保留与定位点相交的 PCM。
        let frames = (chunk.samples.len() / channels) as i128;
        let until_floor_us = i128::from(floor.as_micros()) - i128::from(chunk.pts.as_micros());
        if frames * 1_000_000 <= until_floor_us * i128::from(chunk.sample_rate) {
            return true;
        }
        self.audio_floor = None;
        false
    }
}

/// 双解复用器播放与 AI 预读调度管线。
pub struct PlaybackPipeline {
    config: DualDemuxConfig,
    bounds: QueueBounds,
    playback: PlaybackSource,
    prefetch_decoder: Option<Box<dyn MediaDecoder>>,
    video_queue: VecDeque<VideoFrame>,
    audio_queue: VecDeque<AudioPcmChunk>,
    video_eof: bool,
    audio_eof: bool,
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
        Self::new(
            PlaybackSource::Synchronous(playback_decoder),
            prefetch_decoder,
            config,
        )
    }

    fn new(
        playback: PlaybackSource,
        prefetch_decoder: Option<Box<dyn MediaDecoder>>,
        config: DualDemuxConfig,
    ) -> Self {
        Self {
            config,
            bounds: QueueBounds::default(),
            playback,
            prefetch_decoder,
            video_queue: VecDeque::new(),
            audio_queue: VecDeque::new(),
            video_eof: false,
            audio_eof: false,
            asr_queue: VecDeque::new(),
            asr_eof: false,
            last_prefetch_ms: 0,
            // 只有解码后的帧能证实所用后端，探测优先级不能用作运行状态。
            active_backend: HwAccelBackend::Software,
            fallback_reason: None,
        }
    }

    /// 在独立线程打开主播放解复用器。调用方用 `pump_playback` 获取元数据和解码结果。
    pub fn open_background(path: PathBuf, config: DualDemuxConfig) -> Result<Self, MediaError> {
        let worker_config = config.clone();
        Self::with_background_opener(config, move || Self::open_playback(&path, worker_config))
    }

    fn with_background_opener(
        config: DualDemuxConfig,
        open: impl FnOnce() -> Result<Self, MediaError> + Send + 'static,
    ) -> Result<Self, MediaError> {
        let source = BackgroundPlayback::spawn(open)?;
        Ok(Self::new(
            PlaybackSource::Background(Box::new(source)),
            None,
            config,
        ))
    }

    /// 后台媒体元数据尚未由 `pump_playback` 接收。
    #[must_use]
    pub fn is_opening(&self) -> bool {
        matches!(&self.playback, PlaybackSource::Background(source) if source.is_opening())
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
                pipe.fallback_reason = Some(err.to_string());
                pipe
            }
        }
    }

    /// 打开主播放解复用器，AI 预读由后台任务独立管理。无原生功能的构建使用演示解码器。
    pub fn open_playback(path: &Path, config: DualDemuxConfig) -> Result<Self, MediaError> {
        match FfmpegDecoder::open(path, DemuxRole::Playback, config.playback_hw_policy.clone()) {
            Ok(playback) => Ok(Self::from_decoders(Box::new(playback), None, config)),
            Err(err) if cfg!(feature = "native-media") => Err(err),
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
                pipe.fallback_reason = Some(err.to_string());
                Ok(pipe)
            }
        }
    }

    #[must_use]
    pub fn info(&self) -> &MediaInfo {
        match &self.playback {
            PlaybackSource::Synchronous(decoder) => decoder.info(),
            PlaybackSource::Background(source) => source.info(),
        }
    }

    #[must_use]
    pub const fn active_backend(&self) -> HwAccelBackend {
        self.active_backend
    }

    #[must_use]
    pub fn fallback_reason(&self) -> Option<&str> {
        match &self.playback {
            PlaybackSource::Synchronous(_) => self.fallback_reason.as_deref(),
            PlaybackSource::Background(source) => source.fallback_reason(),
        }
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

    /// 拉取视频帧与音频块直至队列上限或 EOF。后台模式仅接收就绪结果并请求补帧。
    pub fn pump_playback(&mut self) -> Result<PumpStats, MediaError> {
        if let PlaybackSource::Background(source) = &mut self.playback {
            let mut stats = PumpStats::default();
            if let Some(mut batch) = source.receive()? {
                stats.video_frames_queued = batch.video.len();
                stats.audio_chunks_queued = batch.audio.len();
                if let Some(frame) = batch.video.back() {
                    self.active_backend = frame.backend;
                }
                self.video_queue.append(&mut batch.video);
                self.audio_queue.append(&mut batch.audio);
                self.video_eof = batch.video_eof;
                self.audio_eof = batch.audio_eof;
            }
            source.request(ReadCapacity {
                video: if self.video_eof {
                    0
                } else {
                    self.bounds
                        .max_video_frames
                        .saturating_sub(self.video_queue.len())
                },
                audio: if self.audio_eof {
                    0
                } else {
                    self.bounds
                        .max_audio_chunks
                        .saturating_sub(self.audio_queue.len())
                },
            })?;
            stats.reached_eof = self.video_eof && self.audio_eof;
            return Ok(stats);
        }
        self.read_until(
            ReadCapacity {
                video: self.bounds.max_video_frames,
                audio: self.bounds.max_audio_chunks,
            },
            &mut SeekPreroll::default(),
            || true,
        )
    }

    pub(crate) fn read_background_batch(
        &mut self,
        capacity: ReadCapacity,
        preroll: &mut SeekPreroll,
        is_current: impl Fn() -> bool,
    ) -> Result<DecodedPlayback, MediaError> {
        let result = self.read_until(capacity, preroll, is_current);
        let video = std::mem::take(&mut self.video_queue);
        let audio = std::mem::take(&mut self.audio_queue);
        result?;
        Ok(DecodedPlayback {
            video,
            audio,
            video_eof: self.video_eof,
            audio_eof: self.audio_eof,
        })
    }

    fn read_until(
        &mut self,
        capacity: ReadCapacity,
        preroll: &mut SeekPreroll,
        is_current: impl Fn() -> bool,
    ) -> Result<PumpStats, MediaError> {
        let PlaybackSource::Synchronous(decoder) = &mut self.playback else {
            unreachable!("后台读取须持有同步解码器");
        };
        let mut stats = PumpStats::default();
        let video_reads = if preroll.video_floor.is_some() {
            SEEK_VIDEO_READS_PER_BATCH
        } else {
            capacity.video
        };
        for _ in 0..video_reads {
            if self.video_eof || self.video_queue.len() >= capacity.video || !is_current() {
                break;
            }
            match decoder.next_video_frame()? {
                Some(frame) if preroll.video_floor.is_some_and(|floor| frame.pts < floor) => {
                    // 保留最近一帧定位下界之前的图像，以便稀疏视频到达 EOF 时预览。
                    preroll.video_fallback = Some(frame);
                }
                Some(frame) => {
                    self.active_backend = frame.backend;
                    self.video_queue.push_back(frame);
                    stats.video_frames_queued += 1;
                    if preroll.video_floor.take().is_some() {
                        // 立即交付定位后的首帧，后续批次再填充播放队列。
                        preroll.video_fallback = None;
                        return Ok(stats);
                    }
                }
                None => {
                    self.video_eof = true;
                    if preroll.video_floor.take().is_some()
                        && let Some(frame) = preroll.video_fallback.take()
                    {
                        self.active_backend = frame.backend;
                        self.video_queue.push_back(frame);
                        stats.video_frames_queued += 1;
                    }
                }
            }
        }

        let audio_reads = if preroll.audio_floor.is_some() {
            SEEK_AUDIO_READS_PER_BATCH
        } else {
            capacity.audio
        };
        for _ in 0..audio_reads {
            if self.audio_eof || self.audio_queue.len() >= capacity.audio || !is_current() {
                break;
            }
            match decoder.next_audio_chunk()? {
                Some(chunk) if preroll.discard_audio(&chunk) => {}
                Some(chunk) => {
                    self.audio_queue.push_back(chunk);
                    stats.audio_chunks_queued += 1;
                }
                None => {
                    self.audio_eof = true;
                }
            }
        }

        stats.reached_eof = self.video_eof && self.audio_eof;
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
                    let asr_chunk = prepare_asr_audio(chunk)?;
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

    /// 视频解码已结束，预取的视频帧已全部取出。
    #[must_use]
    pub fn video_finished(&self) -> bool {
        self.video_eof && self.video_queue.is_empty()
    }

    /// 音频解码已结束，预取的音频块已全部取出。
    #[must_use]
    pub fn audio_finished(&self) -> bool {
        self.audio_eof && self.audio_queue.is_empty()
    }

    pub fn pop_asr_chunk(&mut self) -> Option<AudioPcmChunk> {
        self.asr_queue.pop_front()
    }

    /// 返回 AI 音轨的最后一包是否已出队。
    #[must_use]
    pub fn asr_finished(&self) -> bool {
        (self.asr_eof || self.prefetch_decoder.is_none()) && self.asr_queue.is_empty()
    }

    /// 清空全部待消费队列。后台播放只提交最新定位请求，同步模式立即定位解复用器。
    pub fn seek(&mut self, target: Pts) -> Result<(), MediaError> {
        self.seek_impl(target, None)
    }

    /// 定位后台播放，直接从满足视频预览下界的帧开始交付。同步模式按定位点解复用。
    pub fn seek_with_video_floor(
        &mut self,
        target: Pts,
        video_floor: Pts,
    ) -> Result<(), MediaError> {
        self.seek_impl(target, Some(video_floor))
    }

    fn seek_impl(&mut self, target: Pts, video_floor: Option<Pts>) -> Result<(), MediaError> {
        self.video_queue.clear();
        self.audio_queue.clear();
        self.video_eof = false;
        self.audio_eof = false;
        self.asr_queue.clear();
        self.asr_eof = false;
        self.last_prefetch_ms = target.as_millis().max(0);
        let playback_result = match &mut self.playback {
            PlaybackSource::Synchronous(decoder) => decoder.seek(target),
            PlaybackSource::Background(source) => {
                source.seek(target, video_floor);
                let capacity = ReadCapacity {
                    video: self.bounds.max_video_frames,
                    audio: self.bounds.max_audio_chunks,
                };
                source.request(capacity)
            }
        };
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
    fn seek_preroll_delivers_last_frame_when_no_frame_reaches_eof_floor() {
        let decoder = SyntheticMediaDecoder::new(DemuxRole::Playback, 8, 8, 1_000);
        let mut pipeline =
            PlaybackPipeline::from_decoders(Box::new(decoder), None, DualDemuxConfig::default());
        let mut preroll = SeekPreroll::new(Pts::from_millis(999), Some(Pts::from_millis(999)));

        let stats = match pipeline.read_until(
            ReadCapacity {
                video: 16,
                audio: 32,
            },
            &mut preroll,
            || true,
        ) {
            Ok(stats) => stats,
            Err(error) => panic!("定位前滚应完成：{error}"),
        };

        assert_eq!(stats.video_frames_queued, 1);
        assert_eq!(
            pipeline.peek_video_frame().map(|frame| frame.pts),
            Some(Pts::from_millis(990))
        );
        assert!(pipeline.video_eof);
    }

    #[cfg(not(miri))]
    mod background {
        use std::sync::mpsc::{self, Receiver, Sender};
        use std::time::Instant;

        use super::*;

        const TIMEOUT: Duration = Duration::from_secs(3);

        fn wait_for(
            pipeline: &mut PlaybackPipeline,
            ready: impl Fn(&PlaybackPipeline) -> bool,
        ) -> Result<(), MediaError> {
            let deadline = Instant::now() + TIMEOUT;
            loop {
                pipeline.pump_playback()?;
                if ready(pipeline) {
                    return Ok(());
                }
                assert!(Instant::now() < deadline, "等待后台解码结果超时");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        struct GateDecoder {
            inner: SyntheticMediaDecoder,
            first_read: Option<(Sender<()>, Receiver<()>)>,
            seeks: Sender<Pts>,
            seek_lands_on_first_keyframe: bool,
            dropped: Option<Sender<()>>,
        }

        impl Drop for GateDecoder {
            fn drop(&mut self) {
                if let Some(dropped) = self.dropped.take() {
                    let _ = dropped.send(());
                }
            }
        }

        impl MediaDecoder for GateDecoder {
            fn info(&self) -> &MediaInfo {
                self.inner.info()
            }

            fn role(&self) -> DemuxRole {
                self.inner.role()
            }

            fn next_video_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
                if let Some((started, release)) = self.first_read.take() {
                    let _ = started.send(());
                    let _ = release.recv_timeout(TIMEOUT);
                    return Err(MediaError::DecodeFailed("旧代际解码错误".into()));
                }
                self.inner.next_video_frame()
            }

            fn next_audio_chunk(&mut self) -> Result<Option<AudioPcmChunk>, MediaError> {
                self.inner.next_audio_chunk()
            }

            fn seek(&mut self, target: Pts) -> Result<(), MediaError> {
                let _ = self.seeks.send(target);
                self.inner.seek(if self.seek_lands_on_first_keyframe {
                    Pts::ZERO
                } else {
                    target
                })
            }
        }

        #[test]
        fn open_and_decode_do_not_block_and_latest_seek_discards_stale_error()
        -> Result<(), Box<dyn std::error::Error>> {
            let (allow_open, open_gate) = mpsc::channel();
            let (reading, first_read) = mpsc::channel();
            let (allow_decode, read_gate) = mpsc::channel();
            let (seeks, seek_events) = mpsc::channel();
            let mut pipeline =
                PlaybackPipeline::with_background_opener(DualDemuxConfig::default(), move || {
                    open_gate
                        .recv_timeout(TIMEOUT)
                        .map_err(|_| MediaError::DecodeFailed("等待打开媒体许可超时".into()))?;
                    Ok(PlaybackPipeline::from_decoders(
                        Box::new(GateDecoder {
                            inner: SyntheticMediaDecoder::new(DemuxRole::Playback, 8, 8, 1_000),
                            first_read: Some((reading, read_gate)),
                            seeks,
                            seek_lands_on_first_keyframe: false,
                            dropped: None,
                        }),
                        None,
                        DualDemuxConfig::default(),
                    ))
                })?;

            assert!(pipeline.is_opening());
            assert!(pipeline.info().video_streams.is_empty());
            assert_eq!(pipeline.pump_playback()?, PumpStats::default());
            allow_open.send(())?;
            wait_for(&mut pipeline, |pipeline| !pipeline.is_opening())?;
            assert_eq!(pipeline.info().video_streams[0].width, 8);
            first_read.recv_timeout(TIMEOUT)?;
            assert_eq!(pipeline.pump_playback()?, PumpStats::default());
            assert!(!pipeline.audio_finished());
            assert!(!pipeline.video_finished());
            pipeline.seek(Pts::from_millis(250))?;
            pipeline.seek(Pts::from_millis(750))?;
            assert!(seek_events.try_recv().is_err(), "应等待在途解码结束");
            allow_decode.send(())?;
            wait_for(&mut pipeline, |pipeline| pipeline.video_queue_len() > 0)?;
            let expected = Pts::from_millis(750);
            assert_eq!(seek_events.recv_timeout(TIMEOUT)?, expected);
            assert!(seek_events.try_recv().is_err(), "只应执行最后的 Seek");
            assert_eq!(
                pipeline.peek_video_frame().map(|frame| frame.pts),
                Some(expected)
            );
            assert_eq!(
                pipeline.peek_audio_chunk().map(|chunk| chunk.pts),
                Some(expected)
            );
            Ok(())
        }

        #[test]
        fn dropping_playback_releases_the_decoder_after_an_in_flight_read()
        -> Result<(), Box<dyn std::error::Error>> {
            let (reading, first_read) = mpsc::channel();
            let (allow_decode, read_gate) = mpsc::channel();
            let (seeks, _) = mpsc::channel();
            let (notify_drop, dropped) = mpsc::channel();
            let mut pipeline =
                PlaybackPipeline::with_background_opener(DualDemuxConfig::default(), move || {
                    Ok(PlaybackPipeline::from_decoders(
                        Box::new(GateDecoder {
                            inner: SyntheticMediaDecoder::new(DemuxRole::Playback, 8, 8, 1_000),
                            first_read: Some((reading, read_gate)),
                            seeks,
                            seek_lands_on_first_keyframe: false,
                            dropped: Some(notify_drop),
                        }),
                        None,
                        DualDemuxConfig::default(),
                    ))
                })?;

            wait_for(&mut pipeline, |pipeline| !pipeline.is_opening())?;
            first_read.recv_timeout(TIMEOUT)?;
            drop(pipeline);
            assert!(
                matches!(dropped.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "关闭控制器应在解码调用返回前完成"
            );
            allow_decode.send(())?;
            dropped.recv_timeout(TIMEOUT)?;
            Ok(())
        }

        #[test]
        fn background_seek_skips_keyframe_preroll_and_preserves_overlapping_audio()
        -> Result<(), Box<dyn std::error::Error>> {
            let (seeks, seek_events) = mpsc::channel();
            let mut pipeline =
                PlaybackPipeline::with_background_opener(DualDemuxConfig::default(), move || {
                    Ok(PlaybackPipeline::from_decoders(
                        Box::new(GateDecoder {
                            inner: SyntheticMediaDecoder::new(DemuxRole::Playback, 8, 8, 2_000),
                            first_read: None,
                            seeks,
                            seek_lands_on_first_keyframe: true,
                            dropped: None,
                        }),
                        None,
                        DualDemuxConfig::default(),
                    ))
                })?;

            let target = Pts::from_millis(1_347);
            pipeline.seek_with_video_floor(target, Pts::from_millis(1_327))?;
            wait_for(&mut pipeline, |pipeline| pipeline.video_queue_len() > 0)?;
            assert_eq!(seek_events.recv_timeout(TIMEOUT)?, target);
            assert_eq!(pipeline.video_queue_len(), 1);
            assert_eq!(
                pipeline.peek_video_frame().map(|frame| frame.pts),
                Some(Pts::from_millis(1_353))
            );
            assert!(!pipeline.audio_finished());

            wait_for(&mut pipeline, |pipeline| pipeline.audio_queue_len() > 0)?;
            assert_eq!(
                pipeline.peek_audio_chunk().map(|chunk| chunk.pts),
                Some(Pts::from_millis(1_340))
            );
            Ok(())
        }

        #[test]
        fn background_fills_only_available_space_and_tracks_eof_after_drain()
        -> Result<(), MediaError> {
            let mut pipeline =
                PlaybackPipeline::with_background_opener(DualDemuxConfig::default(), || {
                    Ok(PlaybackPipeline::from_decoders(
                        Box::new(SyntheticMediaDecoder::new(DemuxRole::Playback, 8, 8, 1_000)),
                        None,
                        DualDemuxConfig::default(),
                    ))
                })?;
            let bounds = QueueBounds::default();
            let queues_full = |pipeline: &PlaybackPipeline| {
                assert!(pipeline.video_queue_len() <= bounds.max_video_frames);
                assert!(pipeline.audio_queue_len() <= bounds.max_audio_chunks);
                pipeline.video_queue_len() == bounds.max_video_frames
                    && pipeline.audio_queue_len() == bounds.max_audio_chunks
            };
            wait_for(&mut pipeline, queues_full)?;
            assert!(pipeline.pop_video_frame().is_some());
            assert!(pipeline.pop_audio_chunk().is_some());
            wait_for(&mut pipeline, queues_full)?;

            pipeline.seek(Pts::from_millis(980))?;
            assert_eq!(pipeline.video_queue_len(), 0);
            assert_eq!(pipeline.audio_queue_len(), 0);
            wait_for(&mut pipeline, |pipeline| {
                pipeline.video_queue_len() == 1 && pipeline.audio_queue_len() == 1
            })?;
            assert!(!pipeline.video_finished());
            assert!(!pipeline.audio_finished());
            assert_eq!(
                pipeline.pop_video_frame().map(|frame| frame.pts),
                Some(Pts::from_millis(980))
            );
            assert_eq!(
                pipeline.pop_audio_chunk().map(|chunk| chunk.pts),
                Some(Pts::from_millis(980))
            );
            assert!(pipeline.video_finished());
            assert!(pipeline.audio_finished());
            assert!(pipeline.pump_playback()?.reached_eof);
            Ok(())
        }
    }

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
