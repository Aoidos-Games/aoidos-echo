//! `echo-app`：L6 桌面播放器组合根。
//!
//! - 终端传入 `sub` 子命令时，在初始化任何 GUI/窗口系统前直接分发至 [`echo_cli`]；
//! - 桌面播放模式由 [`PlayerController`] 统一装配主时钟、音频引擎、视频/ASS 合成器、
//!   双解复用预读策略、播放列表与字幕区间索引。

use std::borrow::Cow;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aoidos_media::{
    AudioPcmChunk, AudioStreamInfo, HwAccelBackend, MediaError, Pts, RgbaBitmapSlice, VideoFrame,
};
#[cfg(feature = "device-output")]
use echo_audio::DeviceAudioOutput;
use echo_audio::{AudioEngine, AudioOutputSpec};
use echo_core::{AudioMasterClock, PlaybackState, SubtitleIndex, SubtitleSegment};
use echo_ipc::WorkerKind;
use echo_media::{DualDemuxConfig, PlaybackPipeline, SubtitleOverlayEngine};
use echo_render::{
    ColorSpace, ComposedRgbaFrame, FrameComposer, FrameSyncDecision, evaluate_frame_sync,
};

mod live_inference;

use live_inference::{CacheFlushHandle, LiveInference, LiveSubtitleOptions};

const VIDEO_SYNC_TOLERANCE_MS: i64 = 20;
const DEFAULT_LAST_FRAME_DURATION_MS: i64 = 40;

#[cfg(feature = "device-output")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeviceRecovery {
    attempts: usize,
    wait_ms: Option<i64>,
    exhausted: bool,
}

#[cfg(feature = "device-output")]
impl DeviceRecovery {
    const RETRY_DELAYS_MS: [i64; 3] = [250, 500, 1_000];

    const fn new() -> Self {
        Self {
            attempts: 0,
            wait_ms: None,
            exhausted: false,
        }
    }

    fn failed(&mut self) {
        if let Some(delay) = Self::RETRY_DELAYS_MS.get(self.attempts) {
            self.wait_ms = Some(*delay);
            self.attempts += 1;
        } else {
            self.wait_ms = None;
            self.exhausted = true;
        }
    }

    fn retry_due(&mut self, elapsed_ms: i64) -> bool {
        if self.exhausted {
            return false;
        }
        let Some(wait_ms) = self.wait_ms else {
            return false;
        };
        let remaining = wait_ms.saturating_sub(elapsed_ms.max(0));
        if remaining == 0 {
            self.wait_ms = None;
            true
        } else {
            self.wait_ms = Some(remaining);
            false
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn after_media_release(&mut self) {
        self.reset();
    }

    fn after_seek(&mut self, output_enabled: bool, device_connected: bool, has_audio: bool) {
        self.reset();
        if output_enabled && !device_connected && has_audio {
            self.failed();
        }
    }
}

/// 声明式 Slint 主窗口源码（供桌面端 Slint 编译与校验引用）。
pub const MAIN_SLINT_UI: &str = include_str!("../ui/screens/main.slint");

/// 主程序启动模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    /// 终端直通无头 CLI（不初始化 Slint/窗口系统）。
    HeadlessCli(echo_cli::CliCommand),
    /// 启动桌面播放器 GUI（可选携带待打开视频路径）。
    DesktopGui { initial_video: Option<PathBuf> },
}

/// 根据命令行参数决定进入无头 CLI 模式还是桌面 GUI 模式。
pub fn resolve_launch_mode<I, S>(args: I) -> Result<LaunchMode, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    resolve_launch_mode_os(args.into_iter().map(|arg| OsString::from(arg.as_ref())))
}

/// 保留启动参数中的原生文件路径编码；CLI 子命令仍要求 UTF-8 参数。
pub fn resolve_launch_mode_os<I>(args: I) -> Result<LaunchMode, String>
where
    I: IntoIterator<Item = OsString>,
{
    let tokens: Vec<OsString> = args.into_iter().collect();
    let Some(first) = tokens.first() else {
        return Ok(LaunchMode::DesktopGui {
            initial_video: None,
        });
    };
    let Some(command) = first.to_str() else {
        return Ok(LaunchMode::DesktopGui {
            initial_video: Some(PathBuf::from(first)),
        });
    };
    match command {
        "sub" | "models" | "-V" | "--version" | "-h" | "--help" => {
            let tokens = tokens
                .into_iter()
                .map(|token| {
                    token
                        .into_string()
                        .map_err(|_| "CLI 参数必须为 UTF-8".to_owned())
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(LaunchMode::HeadlessCli(echo_cli::parse_args(tokens)?))
        }
        flag if flag.starts_with('-') => Err(format!("未知参数：{flag}")),
        _ => Ok(LaunchMode::DesktopGui {
            initial_video: Some(PathBuf::from(first)),
        }),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SoftwareAudioFill {
    Empty,
    Partial,
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaybackCompletion {
    Running,
    Pending,
    Delivered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LiveInferenceConfig {
    asr_model: Option<PathBuf>,
    llm_model: Option<PathBuf>,
    asr_model_available: bool,
    llm_model_available: bool,
    source_language: &'static str,
    target_language: &'static str,
    vad_enabled: Option<bool>,
}

struct FinishingLiveInference {
    subtitle_pts_ms: i64,
    session: LiveInference,
}

fn live_config_can_restart(
    changed: bool,
    media_ready: bool,
    has_audio: bool,
    wants_live: bool,
) -> bool {
    changed && media_ready && has_audio && wants_live
}

/// 当前会话可显示的字幕来源。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubtitleTrack {
    #[default]
    Automatic,
    Live,
    FullTranslation,
    ExternalSrt,
    ExternalAss,
    Off,
}

/// 当前播放会话中需要用户关注的离线字幕组件。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InferenceIssues {
    pub asr: bool,
    pub translation: bool,
    pub cache: bool,
    pub vad_unsupported: bool,
}

/// 桌面播放器状态与子系统组合根。
pub struct PlayerController {
    clock: AudioMasterClock,
    audio: AudioEngine,
    software_audio_mix: Vec<f32>,
    audio_seek_floor: Pts,
    audio_frames_queued: u64,
    #[cfg(feature = "device-output")]
    use_device_audio: bool,
    #[cfg(feature = "device-output")]
    device_audio: Option<DeviceAudioOutput>,
    #[cfg(feature = "device-output")]
    device_recovery: DeviceRecovery,
    composer: FrameComposer,
    overlay: SubtitleOverlayEngine,
    demux_config: DualDemuxConfig,
    pipeline: Option<PlaybackPipeline>,
    background_decode: bool,
    opening_video: Option<PathBuf>,
    preview_pending: bool,
    late_video_frame: Option<VideoFrame>,
    last_video_pts_ms: Option<i64>,
    video_frame_duration_ms: i64,
    playback_completion: PlaybackCompletion,
    playback_error: Option<String>,
    inference_status: Option<String>,
    subtitle_offset_ms: i64,
    asr_model_override: Option<PathBuf>,
    llm_model_override: Option<PathBuf>,
    glossary_path: Option<PathBuf>,
    subtitle_languages: Option<(&'static str, &'static str)>,
    vad_enabled: bool,
    last_live_config: Option<LiveInferenceConfig>,
    subtitles: SubtitleIndex,
    file_subtitles: Vec<SubtitleSegment>,
    subtitle_track: SubtitleTrack,
    ass_loaded: bool,
    overlay_frame: Option<VideoFrame>,
    refresh_overlay: bool,
    live_inference: Option<LiveInference>,
    finishing_live_inference: Option<FinishingLiveInference>,
    retired_cache_writers: Vec<CacheFlushHandle>,
    full_translation_subtitles: Vec<SubtitleSegment>,
    full_translation_epoch: u64,
    current_video: Option<PathBuf>,
    ass_vertical_bounds: Option<(f32, f32)>,
}

impl Default for PlayerController {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerController {
    #[must_use]
    pub fn new() -> Self {
        Self {
            clock: AudioMasterClock::new(),
            audio: AudioEngine::new(AudioOutputSpec::default()),
            software_audio_mix: Vec::new(),
            audio_seek_floor: Pts::from_millis(0),
            audio_frames_queued: 0,
            #[cfg(feature = "device-output")]
            use_device_audio: false,
            #[cfg(feature = "device-output")]
            device_audio: None,
            #[cfg(feature = "device-output")]
            device_recovery: DeviceRecovery::new(),
            composer: FrameComposer::new(ColorSpace::Bt709),
            overlay: SubtitleOverlayEngine::null(),
            demux_config: DualDemuxConfig::default(),
            pipeline: None,
            background_decode: false,
            opening_video: None,
            preview_pending: false,
            late_video_frame: None,
            last_video_pts_ms: None,
            video_frame_duration_ms: DEFAULT_LAST_FRAME_DURATION_MS,
            playback_completion: PlaybackCompletion::Running,
            playback_error: None,
            inference_status: None,
            subtitle_offset_ms: 0,
            asr_model_override: None,
            llm_model_override: None,
            glossary_path: None,
            subtitle_languages: None,
            vad_enabled: true,
            last_live_config: None,
            subtitles: SubtitleIndex::new(),
            file_subtitles: Vec::new(),
            subtitle_track: SubtitleTrack::Automatic,
            ass_loaded: false,
            overlay_frame: None,
            refresh_overlay: false,
            live_inference: None,
            finishing_live_inference: None,
            retired_cache_writers: Vec::new(),
            full_translation_subtitles: Vec::new(),
            full_translation_epoch: 0,
            current_video: None,
            ass_vertical_bounds: None,
        }
    }

    /// 在打开桌面媒体时连接系统音频设备。
    pub fn enable_device_audio(&mut self) {
        #[cfg(feature = "device-output")]
        {
            self.use_device_audio = true;
        }
    }

    /// 将后续打开的桌面媒体交给独立解码线程。
    pub fn enable_background_decode(&mut self) {
        self.background_decode = true;
    }

    /// 覆盖后续媒体会话使用的模型路径；`None` 保留环境变量与自动发现优先级。
    pub fn set_model_paths(&mut self, asr: Option<PathBuf>, llm: Option<PathBuf>) {
        self.asr_model_override = asr;
        self.llm_model_override = llm;
    }

    /// 为后续媒体会话设置桌面术语表。显式环境配置优先。
    pub fn set_glossary_path(&mut self, path: Option<PathBuf>) {
        self.glossary_path = path;
    }

    /// 为下次打开的媒体设置原声识别语言与翻译目标语言。
    pub fn set_subtitle_languages(&mut self, source: &'static str, target: &'static str) {
        self.subtitle_languages = Some((source, target));
    }

    /// 应用桌面 AI 偏好；仅在当前媒体确实使用实时字幕且有效配置变化时重启推理。
    pub fn apply_live_settings(
        &mut self,
        asr: Option<PathBuf>,
        llm: Option<PathBuf>,
        source: &'static str,
        target: &'static str,
        vad_enabled: bool,
    ) -> bool {
        let previous = self.live_inference_config();
        self.asr_model_override = asr;
        self.llm_model_override = llm;
        self.subtitle_languages = Some((source, target));
        self.vad_enabled = vad_enabled;
        let changed = previous != self.live_inference_config();
        if changed {
            self.invalidate_full_translation();
        }
        self.reconfigure_live_inference();
        changed
    }

    fn invalidate_full_translation(&mut self) {
        self.full_translation_epoch = self.full_translation_epoch.wrapping_add(1).max(1);
    }

    /// 开始批量翻译前停下实时 Worker，保留当前已显示的字幕和播放状态。
    pub fn begin_full_translation(&mut self) -> Result<(u64, PathBuf), String> {
        let path = self
            .current_video
            .clone()
            .ok_or_else(|| "请先打开视频".to_owned())?;
        let Some(pipe) = &self.pipeline else {
            return Err("视频仍在打开，请稍后重试".into());
        };
        if pipe.is_opening() {
            return Err("视频仍在打开，请稍后重试".into());
        }
        if pipe.info().audio_streams.is_empty() {
            return Err("当前视频没有可识别的音轨".into());
        }
        self.invalidate_full_translation();
        self.retire_live_inference();
        self.retire_finishing_live_inference();
        self.inference_status = None;
        Ok((self.full_translation_epoch, path))
    }

    #[must_use]
    pub const fn full_translation_epoch(&self) -> u64 {
        self.full_translation_epoch
    }

    /// 只接受仍属于当前媒体与推理配置的非空整片结果。
    pub fn apply_full_translation(&mut self, epoch: u64, subtitles: Vec<SubtitleSegment>) -> bool {
        if epoch != self.full_translation_epoch || subtitles.is_empty() {
            return false;
        }
        let had_ass = self.wants_ass();
        self.retire_live_inference();
        self.retire_finishing_live_inference();
        self.full_translation_subtitles = subtitles;
        self.subtitle_track = SubtitleTrack::FullTranslation;
        self.inference_status = None;
        self.reset_subtitles(self.clock.generation());
        if had_ass != self.wants_ass() {
            self.refresh_overlay = self.overlay_frame.is_some();
        }
        true
    }

    /// 失败或空结果时恢复原字幕来源，并从当前播放位置恢复实时推理。
    pub fn resume_live_after_full_translation(&mut self, epoch: u64) -> bool {
        if epoch != self.full_translation_epoch {
            return false;
        }
        if self.wants_live_subtitles()
            && self.recognition_audio().is_some()
            && self.live_inference.is_none()
            && let Some(path) = self.current_video.clone()
        {
            self.start_live_subtitles(&path);
        }
        true
    }

    fn live_inference_config(&self) -> LiveInferenceConfig {
        let (source_language, target_language) = self.subtitle_languages.unwrap_or(("auto", "zh"));
        LiveInferenceConfig {
            asr_model_available: self
                .asr_model_override
                .as_deref()
                .is_some_and(echo_inference::is_model_available),
            llm_model_available: self
                .llm_model_override
                .as_deref()
                .is_some_and(echo_inference::is_model_available),
            asr_model: std::env::var_os("AOIDOS_ASR_MODEL")
                .is_none()
                .then(|| self.asr_model_override.clone())
                .flatten(),
            llm_model: std::env::var_os("AOIDOS_LLM_MODEL")
                .is_none()
                .then(|| self.llm_model_override.clone())
                .flatten(),
            source_language: if std::env::var_os("AOIDOS_ASR_SOURCE_LANGUAGE").is_some() {
                "environment"
            } else {
                source_language
            },
            target_language: if std::env::var_os("AOIDOS_TARGET_LANGUAGE").is_some() {
                "environment"
            } else {
                target_language
            },
            vad_enabled: std::env::var_os("AOIDOS_ASR_VAD_MODE")
                .is_none()
                .then_some(self.vad_enabled),
        }
    }

    fn reconfigure_live_inference(&mut self) {
        if self.finishing_live_inference.is_some() {
            self.last_live_config = None;
            return;
        }
        let Some(pipe) = &self.pipeline else {
            return;
        };
        let media_ready = !pipe.is_opening();
        let has_audio = !pipe.info().audio_streams.is_empty();
        let wants_live = self.wants_live_subtitles();
        let config = self.live_inference_config();
        let changed = self.last_live_config.as_ref() != Some(&config);
        if !live_config_can_restart(changed, media_ready, has_audio, wants_live) {
            return;
        }
        let Some(path) = self.current_video.clone() else {
            return;
        };

        self.retire_live_inference();
        self.inference_status = None;
        self.reset_subtitles(self.clock.generation());
        self.last_live_config = Some(config);
        self.start_live_subtitles(&path);
    }

    /// 即使暂停，也需要接收打开结果或呈现 Seek 后的首帧。
    #[must_use]
    pub fn needs_playback_preview(&self) -> bool {
        self.opening_video.is_some() || self.preview_pending || self.refresh_overlay
    }

    /// 仅在媒体自然播放结束后返回一次；暂停和定位预览不发布结束事件。
    pub fn take_playback_finished(&mut self) -> bool {
        if self.playback_completion != PlaybackCompletion::Pending {
            return false;
        }
        self.playback_completion = PlaybackCompletion::Delivered;
        true
    }

    /// 将自然结束且仍可顺序完成的会话转入单槽后台收尾状态。
    pub fn finish_live_inference_after_playback(&mut self) -> bool {
        if self.finishing_live_inference.is_some()
            || !self
                .live_inference
                .as_ref()
                .is_some_and(LiveInference::can_finish_in_background)
        {
            return false;
        }
        let Some(session) = self.live_inference.take() else {
            return false;
        };
        self.finishing_live_inference = Some(FinishingLiveInference {
            subtitle_pts_ms: subtitle_query_pts(self.clock.pts_ms(), self.subtitle_offset_ms),
            session,
        });
        true
    }

    /// 在界面帧 tick 中推进旧媒体收尾，不向当前字幕索引发布结果。
    pub fn poll_finishing_live_inference(&mut self) {
        let Some(finishing) = &mut self.finishing_live_inference else {
            return;
        };
        let _ = finishing.session.step(finishing.subtitle_pts_ms, i64::MAX);
        if !finishing.session.should_retire_background_finish() {
            return;
        }
        self.retire_finishing_live_inference();
        self.reconfigure_live_inference();
    }

    pub fn open_video(&mut self, path: PathBuf) {
        self.subtitle_offset_ms = 0;
        self.release_playback();
        self.playback_error = None;
        self.inference_status = None;
        self.subtitle_track = SubtitleTrack::Automatic;
        let srt_candidate = path.with_extension("srt");
        let gen_id = self.clock.seek(0);
        self.audio_seek_floor = Pts::from_millis(0);
        self.audio_frames_queued = 0;
        self.current_video = Some(path.clone());

        // 若同目录存在同名外挂 .srt，自动解析载入字幕索引
        self.file_subtitles = std::fs::read_to_string(&srt_candidate)
            .ok()
            .and_then(|text| echo_models::parse_srt(&text).ok())
            .unwrap_or_default();
        self.reset_subtitles(gen_id);
        if self.background_decode {
            match PlaybackPipeline::open_background(path.clone(), self.demux_config.clone()) {
                Ok(pipe) => {
                    self.pipeline = Some(pipe);
                    self.opening_video = Some(path);
                    self.preview_pending = true;
                    self.clock.play();
                }
                Err(error) => {
                    self.fail_playback(error);
                }
            }
            return;
        }

        match PlaybackPipeline::open_playback(&path, self.demux_config.clone()).and_then(
            |mut pipe| {
                pipe.pump_playback()?;
                Ok(pipe)
            },
        ) {
            Ok(pipe) => {
                self.clock.play();
                self.finish_open(&pipe, &path);
                self.pipeline = Some(pipe);
            }
            Err(error) => {
                self.fail_playback(error);
            }
        }
    }

    fn finish_open(&mut self, pipe: &PlaybackPipeline, path: &Path) {
        // 切换视频时重置旧 ASS 字幕引擎（优先原生 libass，不可用时自动降级）
        let (init_w, init_h) = pipe
            .info()
            .video_streams
            .first()
            .map_or((1280, 720), |vs| (vs.width.max(1), vs.height.max(1)));
        self.overlay = SubtitleOverlayEngine::try_native_or_null(init_w, init_h);

        // 按新视频的音频流规格同步音频引擎（保留当前音量与静音状态）
        if let Some(as_info) = pipe.info().audio_streams.first()
            && as_info.sample_rate > 0
            && as_info.channels > 0
        {
            let vol = self.audio.volume();
            let muted = self.audio.is_muted();
            self.audio = AudioEngine::new(AudioOutputSpec {
                sample_rate: as_info.sample_rate,
                channels: as_info.channels,
            });
            self.audio.set_volume(vol);
            self.audio.set_muted(muted);
            #[cfg(feature = "device-output")]
            if self.use_device_audio {
                match DeviceAudioOutput::open(self.audio.spec(), self.clock.pts_ms()) {
                    Ok(output) => {
                        output.set_volume(vol);
                        output.set_muted(muted);
                        output.set_playback_rate(self.clock.playback_rate());
                        output.set_playing(self.clock.state() == PlaybackState::Playing);
                        self.device_audio = Some(output);
                    }
                    Err(error) => {
                        eprintln!("无法打开音频输出设备：{error}");
                        self.device_recovery.failed();
                    }
                }
            }
        }

        self.audio.reset_for_seek(self.clock.pts_ms());
        if self.wants_live_subtitles() && !pipe.info().audio_streams.is_empty() {
            self.start_live_subtitles(path);
        }

        // 若同目录存在同名外挂 .ass / .ssa，自动载入特效字幕渲染引擎。
        if self.overlay.is_native()
            && let Ok(ass_bytes) = std::fs::read(path.with_extension("ass"))
                .or_else(|_| std::fs::read(path.with_extension("ssa")))
        {
            self.ass_loaded = self.overlay.load_ass(&ass_bytes).is_ok();
        }
    }

    fn start_live_subtitles(&mut self, path: &Path) {
        if self.finishing_live_inference.is_some() {
            return;
        }
        self.last_live_config = Some(self.live_inference_config());
        match LiveInference::discover(
            path.to_path_buf(),
            self.clock.generation(),
            inference_seek_target(self.clock.pts_ms(), self.subtitle_offset_ms),
            LiveSubtitleOptions {
                asr_model_override: self.asr_model_override.clone(),
                llm_model_override: self.llm_model_override.clone(),
                subtitle_languages: self.subtitle_languages,
                glossary_path: self.glossary_path.as_deref(),
                vad_enabled: self.vad_enabled,
            },
        ) {
            Ok(inference) => self.live_inference = Some(inference),
            Err(error) => self.inference_status = Some(format!("实时字幕不可用：{error}")),
        }
    }

    /// 当前字幕来源是否需要实时识别。
    #[must_use]
    pub fn wants_live_subtitles(&self) -> bool {
        self.subtitle_track == SubtitleTrack::Live
            || (self.subtitle_track == SubtitleTrack::Automatic && self.file_subtitles.is_empty())
    }

    fn wants_ass(&self) -> bool {
        self.ass_loaded
            && matches!(
                self.subtitle_track,
                SubtitleTrack::Automatic | SubtitleTrack::ExternalAss
            )
    }

    /// 返回当前解复用器提供的默认识别音轨信息。
    #[must_use]
    pub fn recognition_audio(&self) -> Option<&AudioStreamInfo> {
        self.pipeline.as_ref()?.info().audio_streams.first()
    }

    /// 返回当前媒体可切换的字幕来源。
    #[must_use]
    pub fn subtitle_tracks(&self) -> Vec<SubtitleTrack> {
        let Some(pipe) = &self.pipeline else {
            return Vec::new();
        };
        if pipe.is_opening() {
            return Vec::new();
        }
        let mut tracks = vec![SubtitleTrack::Automatic];
        if self.recognition_audio().is_some() {
            tracks.push(SubtitleTrack::Live);
        }
        if !self.full_translation_subtitles.is_empty() {
            tracks.push(SubtitleTrack::FullTranslation);
        }
        if !self.file_subtitles.is_empty() {
            tracks.push(SubtitleTrack::ExternalSrt);
        }
        if self.ass_loaded {
            tracks.push(SubtitleTrack::ExternalAss);
        }
        tracks.push(SubtitleTrack::Off);
        tracks
    }

    #[must_use]
    pub const fn subtitle_track(&self) -> SubtitleTrack {
        self.subtitle_track
    }

    /// 切换字幕来源并保留当前帧、播放状态和音频时钟。
    pub fn select_subtitle_track(&mut self, track: SubtitleTrack) {
        if self.subtitle_track == track || !self.subtitle_tracks().contains(&track) {
            return;
        }
        let had_live = self.wants_live_subtitles();
        let had_ass = self.wants_ass();
        self.invalidate_full_translation();
        self.subtitle_track = track;
        let use_live = self.wants_live_subtitles();
        if had_live != use_live {
            self.retire_live_inference();
            self.inference_status = None;
        }
        if !had_live || !use_live {
            self.reset_subtitles(self.clock.generation());
        }
        if use_live
            && self.live_inference.is_none()
            && let Some(path) = self.current_video.clone()
        {
            self.start_live_subtitles(&path);
        }
        if had_ass != self.wants_ass() {
            self.refresh_overlay = self.overlay_frame.is_some();
        }
    }

    /// 返回两个 Sidecar 在握手中报告的后端名称。
    #[must_use]
    pub fn inference_backends(&self) -> [Option<String>; 2] {
        self.live_inference
            .as_ref()
            .map_or([None, None], LiveInference::backends)
    }

    /// 返回当前媒体的终止性播放错误。
    #[must_use]
    pub fn playback_error(&self) -> Option<&str> {
        self.playback_error.as_deref()
    }

    /// 关闭当前媒体并停止音视频与实时字幕，保留播放器偏好和待写入的字幕缓存。
    pub fn close_video(&mut self) {
        self.release_playback();
        self.retire_finishing_live_inference();
        self.clock.stop();
        let generation = self.clock.seek(0);
        self.audio_seek_floor = Pts::from_millis(0);
        self.audio_frames_queued = 0;
        self.audio.reset_for_seek(0);
        self.current_video = None;
        self.playback_error = None;
        self.inference_status = None;
        self.subtitle_offset_ms = 0;
        self.file_subtitles.clear();
        self.reset_subtitles(generation);
        self.overlay = SubtitleOverlayEngine::null();
    }

    fn fail_playback(&mut self, error: MediaError) -> String {
        let message = format!("播放失败：{error}");
        self.clock.stop();
        self.release_playback();
        self.audio.reset_for_seek(self.clock.pts_ms());
        self.playback_error = Some(message.clone());
        message
    }

    fn release_playback(&mut self) {
        self.pipeline = None;
        self.opening_video = None;
        self.preview_pending = false;
        self.reset_video_tail();
        self.playback_completion = PlaybackCompletion::Running;
        self.ass_vertical_bounds = None;
        self.ass_loaded = false;
        self.overlay_frame = None;
        self.refresh_overlay = false;
        self.retire_live_inference();
        self.last_live_config = None;
        self.invalidate_full_translation();
        self.full_translation_subtitles.clear();
        #[cfg(feature = "device-output")]
        {
            self.device_audio = None;
            self.device_recovery.after_media_release();
        }
    }

    fn retire_live_inference(&mut self) {
        if let Some(mut inference) = self.live_inference.take()
            && let Some(cache) = inference.take_cache_bridge()
        {
            self.retired_cache_writers.push(cache.retire());
        }
    }

    fn retire_finishing_live_inference(&mut self) {
        if let Some(mut finishing) = self.finishing_live_inference.take()
            && let Some(cache) = finishing.session.take_cache_bridge()
        {
            self.retired_cache_writers.push(cache.retire());
        }
    }

    /// 有界等待桌面退出前已接受的字幕缓存写入完成。
    pub fn finish_inference_writes(&mut self) -> bool {
        const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        self.retire_live_inference();
        self.retire_finishing_live_inference();
        let writers = std::mem::take(&mut self.retired_cache_writers);
        let mut finished = true;
        for writer in writers {
            finished &= writer.wait_until(deadline);
            if Instant::now() >= deadline {
                finished = false;
                break;
            }
        }
        finished
    }

    /// 返回当前播放管线实际生效的解码后端（硬解或软件回退）。
    #[must_use]
    pub fn active_backend(&self) -> HwAccelBackend {
        self.pipeline
            .as_ref()
            .map_or(HwAccelBackend::Software, PlaybackPipeline::active_backend)
    }

    /// 返回当前字幕缓存或推理 Sidecar 的降级状态，供桌面状态栏展示。
    #[must_use]
    pub fn inference_status(&self) -> Option<String> {
        self.live_inference
            .as_ref()
            .and_then(LiveInference::status)
            .or_else(|| self.inference_status.clone())
    }

    /// 返回当前推理问题涉及的组件，供界面显示本地化指引。
    #[must_use]
    pub fn inference_issues(&self) -> InferenceIssues {
        let mut issues = self
            .live_inference
            .as_ref()
            .map_or_else(InferenceIssues::default, LiveInference::issues);
        issues.asr |= self.inference_status.is_some();
        issues
    }

    /// 载入内置演示双语字幕时间轴（未打开外部字幕时用于预览实时字幕切换与播控联动）。
    pub fn load_demo_subtitles(&mut self) {
        let gen_id = self.clock.generation();
        let demos = [
            (
                0,
                4_000,
                "Welcome to Aoidos Echo — Offline AI Subtitle Player",
                "欢迎使用 Aoidos Echo 离线 AI 字幕播放器",
            ),
            (
                4_000,
                9_000,
                "Dual Sidecar architecture isolates Whisper ASR and TranslateGemma / Hy-MT2.",
                "双独立 Sidecar 架构隔离 Whisper 语音识别与 TranslateGemma / Hy-MT2 离线翻译。",
            ),
            (
                9_000,
                15_000,
                "Audio master clock keeps video, ASS effects, and bilingual captions in sync.",
                "音频主时钟驱动视频帧、ASS 特效与双语字幕精准同步。",
            ),
        ];
        for (start_ms, end_ms, src, dst) in demos {
            self.subtitles.insert(SubtitleSegment {
                start_ms,
                end_ms,
                source_text: src.to_owned(),
                translated_text: Some(dst.to_owned()),
                generation: gen_id,
            });
        }
    }

    #[must_use]
    pub const fn pts_ms(&self) -> i64 {
        self.clock.pts_ms()
    }

    /// 返回字幕相对播放时钟的毫秒偏移；正值延后字幕，负值提前字幕。
    #[must_use]
    pub const fn subtitle_offset_ms(&self) -> i64 {
        self.subtitle_offset_ms
    }

    /// 设置字幕相对播放时钟的毫秒偏移。
    ///
    /// Seek 后更改偏移无法补回此前未推理或不可用的字幕，需再次 Seek 触发对应位置预读。
    pub fn set_subtitle_offset_ms(&mut self, offset_ms: i64) {
        self.subtitle_offset_ms = offset_ms;
    }

    /// 当前媒体时长；媒体尚未打开或容器未提供时长时返回 `None`。
    #[must_use]
    pub fn duration_ms(&self) -> Option<i64> {
        self.pipeline
            .as_ref()?
            .info()
            .duration
            .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
    }

    /// 返回当前音量，范围为 `[0.0, 1.0]`。
    #[must_use]
    pub fn volume(&self) -> f32 {
        self.audio.volume()
    }

    /// 设置音量并同步到当前系统音频输出。
    pub fn set_volume(&mut self, volume: f32) {
        self.audio.set_volume(volume);
        #[cfg(feature = "device-output")]
        if let Some(output) = &self.device_audio {
            output.set_volume(self.audio.volume());
        }
    }

    #[must_use]
    pub const fn playback_rate(&self) -> f32 {
        self.clock.playback_rate()
    }

    pub fn set_playback_rate(&mut self, rate: f32) {
        self.clock.set_playback_rate(rate);
        #[cfg(feature = "device-output")]
        if let Some(output) = &self.device_audio {
            output.set_playback_rate(self.clock.playback_rate());
        }
    }

    #[must_use]
    pub const fn is_muted(&self) -> bool {
        self.audio.is_muted()
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.audio.set_muted(muted);
        #[cfg(feature = "device-output")]
        if let Some(output) = &self.device_audio {
            output.set_muted(muted);
        }
    }

    /// 按桌面定时帧间隔驱动完整播放闭环：
    /// 若已打开媒体管线，则由音频环形缓冲推进主时钟并从双解复用管线按音画同步容差取帧合成；
    /// 否则回退至欢迎页演示帧。
    pub fn step_playback(
        &mut self,
        delta_ms: i64,
        fallback_w: u32,
        fallback_h: u32,
    ) -> Result<Option<ComposedRgbaFrame>, String> {
        self.step_playback_with(delta_ms, fallback_w, fallback_h, FrameComposer::compose)
    }

    /// 取出应呈现的帧并交给桌面渲染器，同时保留软件合成器供逐帧回退。
    pub fn step_playback_with<T>(
        &mut self,
        delta_ms: i64,
        fallback_w: u32,
        fallback_h: u32,
        mut compose: impl FnMut(
            &mut FrameComposer,
            &VideoFrame,
            &[RgbaBitmapSlice],
        ) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        if self.playback_error.is_some() {
            return Ok(None);
        }
        self.poll_live_subtitles();
        let Some(mut pipe) = self.pipeline.take() else {
            return self.step_demo_with(delta_ms, fallback_w, fallback_h, &mut compose);
        };

        pipe.pump_playback()
            .map_err(|error| self.fail_playback(error))?;

        if pipe.is_opening() {
            self.pipeline = Some(pipe);
            return Ok(None);
        }
        if let Some(path) = self.opening_video.take() {
            self.finish_open(&pipe, &path);
        }
        if std::mem::take(&mut self.refresh_overlay)
            && let Some(frame) = self.overlay_frame.take()
        {
            let result = self.present_playback_frame(frame, &mut compose);
            self.pipeline = Some(pipe);
            return result.map(Some);
        }
        // 打开或 Seek 后先呈现新位置的首帧，避免等待解码时推进时钟。
        let advancing =
            self.clock.state() == PlaybackState::Playing && delta_ms > 0 && !self.preview_pending;
        let audio_drained = if advancing {
            self.advance_audio(&mut pipe, delta_ms)
                .map_err(|error| self.fail_playback(error))?
        } else {
            false
        };

        // 按音频主时钟丢弃过期帧并合成命中的帧，终止性解码错误直接释放管线。
        let mut result = Ok(None);
        let mut pump_retries = 0_u8;
        loop {
            let Some(front) = pipe.peek_video_frame() else {
                if pump_retries < 2 {
                    pump_retries += 1;
                    let stats = pipe
                        .pump_playback()
                        .map_err(|error| self.fail_playback(error))?;
                    if stats.video_frames_queued > 0 {
                        continue;
                    }
                }
                break;
            };
            match evaluate_frame_sync(front.pts, &self.clock, VIDEO_SYNC_TOLERANCE_MS) {
                FrameSyncDecision::DropLate => {
                    self.late_video_frame = self.pop_playback_frame(&mut pipe);
                }
                FrameSyncDecision::PresentNow => {
                    if let Some(frame) = self.pop_playback_frame(&mut pipe) {
                        self.late_video_frame = None;
                        self.preview_pending = false;
                        result = self.present_playback_frame(frame, &mut compose).map(Some);
                    }
                    break;
                }
                FrameSyncDecision::WaitMs(_) => {
                    self.late_video_frame = None;
                    // 预览可提前呈现下一帧，过早的关键帧仍走 DropLate。
                    if (delta_ms == 0 || self.preview_pending)
                        && let Some(frame) = self.pop_playback_frame(&mut pipe)
                    {
                        self.preview_pending = false;
                        result = self.present_playback_frame(frame, &mut compose).map(Some);
                    }
                    break;
                }
            }
        }

        if pipe.video_finished() {
            // 解码线程可能晚一轮才发布 EOF，届时补画被同步逻辑略过的末帧。
            if (advancing || self.preview_pending)
                && result.as_ref().is_ok_and(Option::is_none)
                && let Some(frame) = self.late_video_frame.take()
            {
                result = self.present_playback_frame(frame, &mut compose).map(Some);
            }
            self.preview_pending = false;
            if audio_drained && result.is_ok() {
                self.finish_at_video_tail(pipe.info().duration);
            }
        }
        self.pipeline = Some(pipe);
        result
    }

    fn reset_video_tail(&mut self) {
        self.late_video_frame = None;
        self.last_video_pts_ms = None;
        self.video_frame_duration_ms = DEFAULT_LAST_FRAME_DURATION_MS;
    }

    fn pop_playback_frame(&mut self, pipe: &mut PlaybackPipeline) -> Option<VideoFrame> {
        let frame = pipe.pop_video_frame()?;
        let pts_ms = frame.pts.as_millis();
        let previous = self.last_video_pts_ms.unwrap_or(pts_ms);
        self.last_video_pts_ms = Some(previous.max(pts_ms));
        if pts_ms > previous {
            self.video_frame_duration_ms = pts_ms.saturating_sub(previous);
        }
        Some(frame)
    }

    fn finish_at_video_tail(&mut self, duration: Option<Duration>) {
        // 容器时长可能包含未选中的长音轨或字幕。末帧按最近观测的帧周期保留。
        let clock_pts = self.clock.pts_ms();
        let last_video_pts = self.last_video_pts_ms.unwrap_or(clock_pts);
        let estimated_end = if self.last_video_pts_ms.is_some() {
            last_video_pts.saturating_add(self.video_frame_duration_ms)
        } else {
            clock_pts
        };
        let declared_end = duration
            .and_then(|value| i64::try_from(value.as_millis()).ok())
            .filter(|&end| end > last_video_pts && end <= estimated_end);
        if clock_pts < declared_end.unwrap_or(estimated_end) {
            return;
        }
        if let Some(end) = declared_end {
            self.clock.advance_to(end);
        }
        self.playback_completion = PlaybackCompletion::Pending;
        self.clock.pause();
        #[cfg(feature = "device-output")]
        if let Some(output) = &self.device_audio {
            output.set_playing(false);
        }
    }

    fn advance_audio(
        &mut self,
        pipe: &mut PlaybackPipeline,
        delta_ms: i64,
    ) -> Result<bool, MediaError> {
        #[cfg(feature = "device-output")]
        {
            let failure = self.device_audio.as_ref().and_then(|output| {
                if !output.has_failed() {
                    return None;
                }
                let reason = if output.has_backend_failed() {
                    "CPAL 后端报告流错误"
                } else {
                    "音频环形缓冲区写入失败"
                };
                Some((self.clock.pts_ms().max(output.pts_ms()), reason))
            });
            if let Some((anchor, reason)) = failure {
                eprintln!("{reason}，将在退避后尝试恢复音频输出");
                self.device_audio = None;
                self.device_recovery.failed();
                self.audio.reset_for_seek(anchor);
                self.audio_seek_floor = Pts::from_millis(anchor);
                self.audio_frames_queued = 0;
                self.reset_video_tail();
                seek_playback_pipeline(pipe, self.audio_seek_floor)?;
                self.preview_pending = self.background_decode;
            }

            if self.device_audio.is_none()
                && self.use_device_audio
                && !pipe.info().audio_streams.is_empty()
                && self.device_recovery.retry_due(delta_ms)
            {
                let anchor = self.clock.pts_ms();
                match DeviceAudioOutput::open(self.audio.spec(), anchor) {
                    Ok(output) => {
                        output.set_volume(self.audio.volume());
                        output.set_muted(self.audio.is_muted());
                        output.set_playback_rate(self.clock.playback_rate());
                        output.set_playing(self.clock.state() == PlaybackState::Playing);
                        self.audio_seek_floor = Pts::from_millis(anchor);
                        self.audio_frames_queued = 0;
                        self.reset_video_tail();
                        seek_playback_pipeline(pipe, self.audio_seek_floor)?;
                        self.preview_pending = self.background_decode;
                        self.device_audio = Some(output);
                        eprintln!("音频设备流已恢复，继续从当前播放位置输出 PCM");
                    }
                    Err(error) => {
                        eprintln!("音频设备流恢复失败：{error}");
                        self.device_recovery.failed();
                    }
                }
            }

            if let Some(output) = &mut self.device_audio {
                while let Some(chunk) = pipe.peek_audio_chunk() {
                    if !queue_timed_audio(
                        chunk,
                        self.audio_seek_floor,
                        &mut self.audio_frames_queued,
                        output.available_write(),
                        |samples| output.enqueue_samples(samples),
                    ) {
                        break;
                    }
                    let _ = pipe.pop_audio_chunk();
                }
                let software_tail = pipe.audio_finished() && !output.has_queued_audio();
                let device_pts_ms = output.pts_ms();
                if software_tail {
                    // 从本轮开始前的 PTS 补齐无声尾部，避免把设备已计时的采样重复累加。
                    self.advance_software_clock(self.clock.pts_ms(), delta_ms);
                }
                self.clock
                    .advance_to(self.clock.pts_ms().max(device_pts_ms));
                return Ok(software_tail);
            }
        }

        while let Some(chunk) = pipe.peek_audio_chunk() {
            if !queue_timed_audio(
                chunk,
                self.audio_seek_floor,
                &mut self.audio_frames_queued,
                self.audio.available_write(),
                |samples| self.audio.enqueue_samples(samples),
            ) {
                break;
            }
            let _ = pipe.pop_audio_chunk();
        }
        Ok(self.advance_software_audio_clock(delta_ms, pipe.audio_finished()))
    }

    fn advance_software_audio_clock(&mut self, delta_ms: i64, audio_finished: bool) -> bool {
        let start_pts_ms = self.clock.pts_ms();
        let fill = self.render_software_audio(delta_ms);
        let drained = audio_finished && fill != SoftwareAudioFill::Full;
        if drained || (!self.background_decode && fill == SoftwareAudioFill::Empty) {
            self.advance_software_clock(start_pts_ms, delta_ms);
            self.audio.reset_for_seek(self.clock.pts_ms());
            self.audio_seek_floor = Pts::from_millis(self.clock.pts_ms());
            self.audio_frames_queued = 0;
        }
        drained
    }

    fn render_software_audio(&mut self, delta_ms: i64) -> SoftwareAudioFill {
        const MIX_BLOCK_SAMPLES: usize = 4_096;
        let spec = self.audio.spec();
        let mut frames = u128::from(spec.sample_rate) * delta_ms.max(0) as u128 / 1_000;
        if frames == 0 {
            return SoftwareAudioFill::Empty;
        }

        let channels = usize::from(spec.channels.max(1));
        let frames_per_block = (MIX_BLOCK_SAMPLES / channels).max(1);
        self.software_audio_mix
            .resize(frames_per_block * channels, 0.0);
        let mut rendered = false;
        while frames > 0 {
            let block_frames = frames.min(frames_per_block as u128) as usize;
            let samples = block_frames * channels;
            let consumed = self
                .audio
                .render_callback(&mut self.software_audio_mix[..samples], &mut self.clock);
            rendered |= consumed > 0;
            // 缓冲耗尽时停止，尾部静音由主时钟按本轮起点补齐。
            if consumed < samples {
                return if rendered {
                    SoftwareAudioFill::Partial
                } else {
                    SoftwareAudioFill::Empty
                };
            }
            frames -= block_frames as u128;
        }
        SoftwareAudioFill::Full
    }

    fn advance_software_clock(&mut self, start_pts_ms: i64, delta_ms: i64) {
        let scaled = ((delta_ms as f64) * f64::from(self.clock.playback_rate())).round() as i64;
        self.clock
            .advance_to(self.clock.pts_ms().max(start_pts_ms.saturating_add(scaled)));
    }

    /// 更新后台字幕，暂停期间也可接收 Seek 后的新结果。
    pub fn poll_live_subtitles(&mut self) {
        if let Some(inference) = &mut self.live_inference {
            let target_ms = self.demux_config.prefetch_target_ms(&self.clock);
            let subtitle_pts_ms = subtitle_query_pts(self.clock.pts_ms(), self.subtitle_offset_ms);
            let (original, translated, replaced_windows) =
                inference.step(subtitle_pts_ms, target_ms);
            for (start_ms, end_ms) in replaced_windows {
                self.subtitles.remove_start_range(start_ms, end_ms);
            }
            for segment in original {
                self.subtitles.insert(segment);
            }
            for segment in translated {
                self.subtitles.apply_translation(segment);
            }
        }
    }

    /// 按桌面定时帧间隔推进播放主时钟，并合成当前时刻的视频+字幕 RGBA8 帧。
    pub fn step_demo_frame(
        &mut self,
        delta_ms: i64,
        width: u32,
        height: u32,
    ) -> Result<Option<ComposedRgbaFrame>, String> {
        self.step_demo_with(delta_ms, width, height, &mut FrameComposer::compose)
    }

    fn step_demo_with<T>(
        &mut self,
        delta_ms: i64,
        width: u32,
        height: u32,
        compose: &mut impl FnMut(
            &mut FrameComposer,
            &VideoFrame,
            &[RgbaBitmapSlice],
        ) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        if self.clock.state() == PlaybackState::Playing {
            let scaled =
                ((delta_ms.max(0) as f64) * f64::from(self.clock.playback_rate())).round() as i64;
            let next_pts = self.clock.pts_ms().saturating_add(scaled);
            self.clock.advance_to(next_pts);
        }
        let frame = echo_render::generate_demo_video_frame(width, height, self.clock.pts_ms());
        self.compose_frame(&frame, &[], compose).map(Some)
    }

    #[must_use]
    pub fn current_video(&self) -> Option<&PathBuf> {
        self.current_video.as_ref()
    }

    #[must_use]
    pub const fn state(&self) -> PlaybackState {
        self.clock.state()
    }

    pub fn toggle_play_pause(&mut self) {
        if self.playback_error.is_some() {
            return;
        }
        if self.playback_completion != PlaybackCompletion::Running {
            self.seek_ms(0);
            if self.playback_error.is_some() {
                return;
            }
        }
        match self.clock.state() {
            PlaybackState::Playing => self.clock.pause(),
            PlaybackState::Paused | PlaybackState::Stopped => self.clock.play(),
        }
        #[cfg(feature = "device-output")]
        if let Some(output) = &self.device_audio {
            output.set_playing(self.clock.state() == PlaybackState::Playing);
        }
    }

    /// 响应 Seek：递增会话代际号、向双 Sidecar 发送 `CancelJob` 抢占重置并清空音频缓冲。
    pub fn seek_ms(&mut self, target_ms: i64) -> u64 {
        if self.playback_error.is_some() {
            return self.clock.generation();
        }
        let clamped = target_ms.max(0);
        self.playback_completion = PlaybackCompletion::Running;
        self.reset_video_tail();
        let gen_id = self.clock.seek(clamped);
        self.ass_vertical_bounds = None;
        self.overlay_frame = None;
        self.refresh_overlay = false;
        self.audio_seek_floor = Pts::from_millis(clamped);
        self.audio_frames_queued = 0;
        self.reset_subtitles(gen_id);
        if let Some(inference) = &mut self.live_inference {
            let inference_target = inference_seek_target(clamped, self.subtitle_offset_ms);
            inference.seek(gen_id, inference_target);
        }
        self.audio.reset_for_seek(clamped);
        #[cfg(feature = "device-output")]
        if let Some(output) = &mut self.device_audio {
            output.reset_for_seek(clamped);
        }
        #[cfg(feature = "device-output")]
        {
            let has_audio = self
                .pipeline
                .as_ref()
                .is_some_and(|pipe| !pipe.info().audio_streams.is_empty());
            self.device_recovery.after_seek(
                self.use_device_audio,
                self.device_audio.is_some(),
                has_audio,
            );
        }
        self.preview_pending = self.background_decode && self.pipeline.is_some();
        if let Some(pipe) = self.pipeline.as_mut()
            && let Err(error) = seek_playback_pipeline(pipe, Pts::from_millis(clamped))
                .and_then(|()| pipe.pump_playback())
        {
            self.fail_playback(error);
        }
        gen_id
    }

    fn reset_subtitles(&mut self, generation: u64) {
        self.subtitles = SubtitleIndex::new();
        self.subtitles.set_min_generation(generation);
        if matches!(
            self.subtitle_track,
            SubtitleTrack::Automatic | SubtitleTrack::ExternalSrt
        ) {
            for mut segment in self.file_subtitles.iter().cloned() {
                segment.generation = generation;
                self.subtitles.insert(segment);
            }
        }
        if self.subtitle_track == SubtitleTrack::FullTranslation {
            for mut segment in self.full_translation_subtitles.iter().cloned() {
                segment.generation = generation;
                self.subtitles.insert(segment);
            }
        }
    }

    #[must_use]
    pub fn prefetch_target_ms(&self) -> i64 {
        self.demux_config.prefetch_target_ms(&self.clock)
    }

    pub fn push_subtitle(&mut self, segment: SubtitleSegment) -> bool {
        self.subtitles.insert(segment)
    }

    #[must_use]
    pub fn active_subtitles(&self) -> Vec<&SubtitleSegment> {
        self.active_subtitles_at(0)
    }

    /// 按偏移后的媒体位置查询字幕；正偏移表示字幕延后显示。
    #[must_use]
    pub fn active_subtitles_at(&self, offset_ms: i64) -> Vec<&SubtitleSegment> {
        self.iter_active_subtitles_at(offset_ms).collect()
    }

    /// 借用当前时刻的字幕，供双语显示在一次遍历中取得原文和译文。
    pub fn iter_active_subtitles_at(
        &self,
        offset_ms: i64,
    ) -> impl Iterator<Item = &SubtitleSegment> {
        self.subtitles
            .iter_active_at(subtitle_query_pts(self.clock.pts_ms(), offset_ms))
    }

    /// 返回已加载或已确认写入字幕缓存的识别窗口。
    #[must_use]
    pub fn timeline_ranges(&self) -> &[(i64, i64)] {
        self.live_inference
            .as_ref()
            .map_or(&[], LiveInference::timeline_ranges)
    }

    /// 返回当前代际实际执行中的 ASR 与翻译窗口，顺序为 `[ASR, LLM]`。
    #[must_use]
    pub fn timeline_work(&self) -> [Option<(i64, i64)>; 2] {
        self.live_inference
            .as_ref()
            .map_or([None, None], LiveInference::timeline_work)
    }

    /// 返回最近合成帧中 ASS 位图覆盖画布的归一化垂直范围。
    #[must_use]
    pub const fn ass_vertical_bounds(&self) -> Option<(f32, f32)> {
        self.ass_vertical_bounds
    }

    /// 按音频主时钟同步并合成一帧视频 + ASS 特效字幕。
    pub fn try_present_video_frame(
        &mut self,
        frame: &VideoFrame,
        ass_slices: &[RgbaBitmapSlice],
    ) -> Result<Option<ComposedRgbaFrame>, String> {
        match evaluate_frame_sync(frame.pts, &self.clock, VIDEO_SYNC_TOLERANCE_MS) {
            FrameSyncDecision::DropLate | FrameSyncDecision::WaitMs(_) => Ok(None),
            FrameSyncDecision::PresentNow => self
                .compose_frame(frame, ass_slices, &mut FrameComposer::compose)
                .map(Some),
        }
    }

    fn present_playback_frame<T>(
        &mut self,
        frame: VideoFrame,
        compose: &mut impl FnMut(
            &mut FrameComposer,
            &VideoFrame,
            &[RgbaBitmapSlice],
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = self.compose_frame(&frame, &[], compose);
        if self.ass_loaded && result.is_ok() {
            self.overlay_frame = Some(frame);
        }
        result
    }

    fn compose_frame<T>(
        &mut self,
        frame: &VideoFrame,
        ass_slices: &[RgbaBitmapSlice],
        compose: &mut impl FnMut(
            &mut FrameComposer,
            &VideoFrame,
            &[RgbaBitmapSlice],
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        let rendered = if self.wants_ass() {
            self.overlay
                .render_at(frame.pts.as_millis())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let combined = combine_ass_slices(ass_slices, rendered);
        let result = compose(&mut self.composer, frame, &combined);
        self.ass_vertical_bounds = result
            .as_ref()
            .ok()
            .and_then(|_| ass_vertical_bounds(&combined, frame.width, frame.height));
        result
    }

    /// 返回组合根关联的两个独立 Sidecar 可执行文件名。
    #[must_use]
    pub fn worker_binaries() -> [String; 2] {
        [
            WorkerKind::Asr.binary_filename(),
            WorkerKind::Llm.binary_filename(),
        ]
    }
}

fn subtitle_query_pts(playback_pts_ms: i64, offset_ms: i64) -> i64 {
    playback_pts_ms.saturating_sub(offset_ms)
}

fn inference_seek_target(playback_target_ms: i64, offset_ms: i64) -> i64 {
    playback_target_ms.saturating_sub(offset_ms.max(0)).max(0)
}

/// 外部位图先绘制，libass 结果在上层。单一来源不复制像素或列表。
fn combine_ass_slices(
    supplied: &[RgbaBitmapSlice],
    mut rendered: Vec<RgbaBitmapSlice>,
) -> Cow<'_, [RgbaBitmapSlice]> {
    if rendered.is_empty() {
        return Cow::Borrowed(supplied);
    }
    if !supplied.is_empty() {
        rendered.splice(..0, supplied.iter().cloned());
    }
    Cow::Owned(rendered)
}

fn ass_vertical_bounds(slices: &[RgbaBitmapSlice], width: u32, height: u32) -> Option<(f32, f32)> {
    if slices.is_empty() || width == 0 || height == 0 {
        return None;
    }
    let canvas_width = width as f32;
    let canvas_height = height as f32;
    let mut top = canvas_height;
    let mut bottom = 0.0_f32;
    for slice in slices {
        if slice.width == 0 || slice.height == 0 {
            continue;
        }
        let slice_left = (slice.x as f32).clamp(0.0, canvas_width);
        let slice_right = ((slice.x as f32) + slice.width as f32).clamp(0.0, canvas_width);
        let slice_top = (slice.y as f32).clamp(0.0, canvas_height);
        let slice_bottom = ((slice.y as f32) + slice.height as f32).clamp(0.0, canvas_height);
        if slice_right > slice_left && slice_bottom > slice_top {
            top = top.min(slice_top);
            bottom = bottom.max(slice_bottom);
        }
    }
    (bottom > top).then_some((top / canvas_height, bottom / canvas_height))
}

fn seek_playback_pipeline(pipe: &mut PlaybackPipeline, target: Pts) -> Result<(), MediaError> {
    let floor = Pts::from_millis(target.as_millis().saturating_sub(VIDEO_SYNC_TOLERANCE_MS));
    pipe.seek_with_video_floor(target, floor)
}

// 以源 PCM 的采样帧为单位操作，缓冲区填满时保留当前块以便续写。
fn queue_timed_audio(
    chunk: &AudioPcmChunk,
    origin: Pts,
    queued_frames: &mut u64,
    available: usize,
    mut enqueue: impl FnMut(&[f32]) -> usize,
) -> bool {
    const SILENCE: [f32; 4096] = [0.0; 4096];
    let channels = usize::from(chunk.channels);
    if channels == 0 || chunk.sample_rate == 0 || !chunk.samples.len().is_multiple_of(channels) {
        return true;
    }

    let offset = i128::from(chunk.pts.as_micros()) - i128::from(origin.as_micros());
    let offset_samples = offset * i128::from(chunk.sample_rate);
    let start_frame = if offset_samples < 0 {
        offset_samples.div_euclid(1_000_000)
    } else {
        (offset_samples + 500_000) / 1_000_000
    };
    let mut remaining = available;
    while i128::from(*queued_frames) < start_frame {
        let gap = start_frame - i128::from(*queued_frames);
        let frames = gap.min((remaining.min(SILENCE.len()) / channels) as i128) as usize;
        if frames == 0 {
            return false;
        }
        let padded = enqueue(&SILENCE[..frames * channels]);
        if padded == 0 {
            return false;
        }
        *queued_frames += (padded / channels) as u64;
        remaining -= padded;
    }

    let skipped = (i128::from(*queued_frames) - start_frame)
        .min((chunk.samples.len() / channels) as i128) as usize;
    let samples = &chunk.samples[skipped * channels..];
    let count = samples.len().min(remaining - remaining % channels);
    let written = if count == 0 {
        0
    } else {
        enqueue(&samples[..count])
    };
    *queued_frames += (written / channels) as u64;
    written == samples.len()
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use aoidos_media::{DemuxRole, MediaDecoder, MediaInfo, Pts};
    use aoidos_media::{HwAccelBackend, PixelFormat};

    use super::*;

    #[test]
    fn empty_autoplay_finish_slot_does_not_change_current_subtitles() {
        let mut player = PlayerController::new();
        let generation = player.clock.generation();
        assert!(player.push_subtitle(SubtitleSegment {
            start_ms: 0,
            end_ms: 500,
            source_text: "当前媒体".into(),
            translated_text: None,
            generation,
        }));

        assert!(!player.finish_live_inference_after_playback());
        player.poll_finishing_live_inference();

        assert_eq!(player.active_subtitles().len(), 1);
        assert_eq!(player.active_subtitles()[0].source_text, "当前媒体");
    }

    #[cfg(feature = "device-output")]
    #[test]
    fn device_recovery_is_reset_by_rapid_seeks() {
        let mut recovery = DeviceRecovery::new();
        recovery.failed();
        assert!(!recovery.retry_due(100), "250 ms 退避未到期时不应重开设备");
        assert!(recovery.retry_due(150), "累计 250 ms 后允许一次受控重试");

        recovery.failed();
        assert_eq!(recovery.wait_ms, Some(500));
        // 连续 Seek（由控制器对每次 Seek 调用 reset）开启新一轮有限恢复预算。
        recovery.after_seek(true, true, true);
        assert_eq!(recovery.attempts, 0, "已连接设备的 Seek 只重置旧代际");
        assert_eq!(recovery.wait_ms, None);
        assert!(!recovery.exhausted);
        assert!(
            !recovery.retry_due(10_000),
            "Seek 后需先遇到新设备故障再安排重试"
        );
    }

    #[cfg(feature = "device-output")]
    #[test]
    fn opening_stream_does_not_reset_budget_before_callback_failure() {
        let mut recovery = DeviceRecovery::new();
        recovery.failed();
        assert!(recovery.retry_due(250), "首个退避到期后应尝试重开设备");
        // 打开流成功后保持预算；若回调立即失败，只消耗下一次有限重试。
        recovery.failed();
        assert_eq!(recovery.wait_ms, Some(500));
        assert_eq!(recovery.attempts, 2);
        assert!(recovery.retry_due(500));
        recovery.failed();
        assert_eq!(recovery.wait_ms, Some(1_000));
        assert_eq!(recovery.attempts, 3);
        assert!(recovery.retry_due(1_000));
        recovery.failed();
        assert!(recovery.exhausted, "连续重开后回调失败仍须在三次预算内停止");
        assert!(!recovery.retry_due(60_000));
    }

    #[cfg(feature = "device-output")]
    #[test]
    fn releasing_media_clears_old_retry_budget_before_opening_silent_media() {
        let mut recovery = DeviceRecovery::new();
        for delay_ms in [250, 500, 1_000] {
            recovery.failed();
            assert!(recovery.retry_due(delay_ms));
        }
        recovery.failed();
        assert!(recovery.exhausted);

        recovery.after_media_release();
        recovery.after_seek(true, false, false);
        assert_eq!(recovery.attempts, 0);
        assert_eq!(recovery.wait_ms, None);
        assert!(!recovery.exhausted);
        assert!(
            !recovery.retry_due(60_000),
            "无音轨媒体不能继承旧片重开任务"
        );
    }

    #[cfg(feature = "device-output")]
    #[test]
    fn device_recovery_stops_after_three_throttled_attempts() {
        let mut recovery = DeviceRecovery::new();
        for (attempt, delay_ms) in [250, 500, 1_000].into_iter().enumerate() {
            recovery.failed();
            assert_eq!(recovery.wait_ms, Some(delay_ms));
            assert!(
                recovery.retry_due(delay_ms),
                "第 {attempt} 次退避到期后应允许重试"
            );
        }
        recovery.failed();
        assert!(recovery.exhausted, "第四次失败后应停止自动重开");
        assert_eq!(recovery.wait_ms, None);
        assert!(!recovery.retry_due(60_000), "永久失败状态不得持续尝试重开");
    }

    #[cfg(feature = "device-output")]
    #[test]
    fn seek_restarts_bounded_retries_after_exhaustion_only_for_media_with_audio() {
        let mut recovery = DeviceRecovery::new();
        for delay_ms in [250, 500, 1_000] {
            recovery.failed();
            assert!(recovery.retry_due(delay_ms), "本轮退避应允许受控重试");
        }
        recovery.failed();
        assert!(recovery.exhausted, "设备持续失败后本轮预算应耗尽");

        recovery.after_seek(true, false, true);
        assert!(!recovery.exhausted, "有效音频媒体的 Seek 应开启新一轮预算");
        assert_eq!(recovery.attempts, 1);
        assert_eq!(recovery.wait_ms, Some(250));
        assert!(!recovery.retry_due(100), "新一轮重试仍需经过退避");

        recovery.after_seek(true, false, false);
        assert_eq!(recovery.attempts, 0, "没有音轨时不应创建重开尝试");
        assert_eq!(recovery.wait_ms, None);
        assert!(!recovery.exhausted);
        assert!(!recovery.retry_due(10_000));
    }

    #[test]
    fn live_setting_changes_preserve_playback_clock_and_only_allow_ready_live_sessions() {
        let mut player = PlayerController::new();
        player.clock.play();
        player.clock.seek(4_321);
        player.clock.pause();
        player.clock.set_playback_rate(1.5);
        let generation = player.clock.generation();

        player.apply_live_settings(None, None, "ja", "en", false);

        assert_eq!(player.pts_ms(), 4_321, "更新配置不能 seek 播放时钟");
        assert_eq!(
            player.clock.generation(),
            generation,
            "更新配置不能改变播放代际"
        );
        assert_eq!(
            player.state(),
            PlaybackState::Paused,
            "更新配置不能改变播放状态"
        );
        assert_eq!(player.playback_rate(), 1.5, "更新配置不能改变播放速度");
        assert!(player.live_inference.is_none(), "未打开媒体时不启动 Worker");
        assert!(player.last_live_config.is_none());

        assert!(live_config_can_restart(true, true, true, true));
        assert!(
            !live_config_can_restart(false, true, true, true),
            "配置未变化时不重启"
        );
        assert!(
            !live_config_can_restart(true, false, true, true),
            "媒体打开中不启动 Worker"
        );
        assert!(
            !live_config_can_restart(true, true, false, true),
            "无音轨不启动 Worker"
        );
        assert!(
            !live_config_can_restart(true, true, true, false),
            "外部或关闭字幕不启动 Worker"
        );

        let unavailable = LiveInferenceConfig {
            asr_model: Some(PathBuf::from("recommended-asr.gguf")),
            llm_model: Some(PathBuf::from("recommended-llm.gguf")),
            asr_model_available: false,
            llm_model_available: false,
            source_language: "auto",
            target_language: "zh",
            vad_enabled: Some(true),
        };
        let mut installed = unavailable.clone();
        installed.asr_model_available = true;
        assert_ne!(
            unavailable, installed,
            "相同推荐路径从缺失变为已安装也必须使推理身份变化"
        );
    }

    #[test]
    fn full_translation_replaces_progressive_subtitles_survives_seek_and_rejects_stale_results()
    -> Result<(), String> {
        let mut player = PlayerController::new();
        player.current_video = Some(PathBuf::from("full-translation.mkv"));
        player.pipeline = Some(PlaybackPipeline::from_decoders(
            Box::new(echo_media::SyntheticMediaDecoder::new(
                DemuxRole::Playback,
                2,
                2,
                3_000,
            )),
            None,
            DualDemuxConfig::default(),
        ));
        player.subtitle_track = SubtitleTrack::Live;
        player.clock.play();
        player.clock.advance_to(1_000);
        let generation = player.clock.generation();
        assert!(player.push_subtitle(SubtitleSegment {
            start_ms: 900,
            end_ms: 1_100,
            source_text: "progressive".into(),
            translated_text: None,
            generation,
        }));

        let (epoch, path) = player.begin_full_translation()?;
        assert_eq!(path, PathBuf::from("full-translation.mkv"));
        assert!(player.live_inference.is_none());
        assert_eq!(player.pts_ms(), 1_000, "启动后台任务不能 seek");
        assert_eq!(
            player.state(),
            PlaybackState::Playing,
            "启动后台任务不能暂停"
        );
        assert_eq!(player.active_subtitles()[0].source_text, "progressive");

        assert!(player.apply_full_translation(
            epoch,
            vec![SubtitleSegment {
                start_ms: 500,
                end_ms: 1_500,
                source_text: "whole-film".into(),
                translated_text: Some("整片字幕".into()),
                generation,
            }],
        ));
        assert_eq!(player.subtitle_track(), SubtitleTrack::FullTranslation);
        let displayed = player.active_subtitles();
        assert_eq!(displayed.len(), 1, "完整结果替换渐进字幕");
        assert_eq!(displayed[0].source_text, "whole-film");
        assert_eq!(displayed[0].translated_text.as_deref(), Some("整片字幕"));

        player.seek_ms(750);
        let displayed_after_seek = player.active_subtitles();
        assert_eq!(
            displayed_after_seek.len(),
            1,
            "Seek 后完整字幕仍在当前时间轴显示"
        );
        assert_eq!(displayed_after_seek[0].source_text, "whole-film");

        let stale_epoch = player.full_translation_epoch();
        player.select_subtitle_track(SubtitleTrack::Off);
        assert!(!player.apply_full_translation(
            stale_epoch,
            vec![SubtitleSegment {
                start_ms: 0,
                end_ms: 2_000,
                source_text: "stale".into(),
                translated_text: None,
                generation,
            }],
        ));
        assert_eq!(player.subtitle_track(), SubtitleTrack::Off);
        Ok(())
    }

    #[test]
    fn changing_to_live_subtitles_expires_a_pending_full_translation() -> Result<(), String> {
        for starting_track in [SubtitleTrack::Off, SubtitleTrack::ExternalSrt] {
            let mut player = PlayerController::new();
            player.current_video = Some(PathBuf::from("cancel-full-translation.mkv"));
            player.pipeline = Some(PlaybackPipeline::from_decoders(
                Box::new(echo_media::SyntheticMediaDecoder::new(
                    DemuxRole::Playback,
                    2,
                    2,
                    3_000,
                )),
                None,
                DualDemuxConfig::default(),
            ));
            player.subtitle_track = starting_track;
            player.asr_model_override = Some(PathBuf::from(
                "/non-existent-full-translation-test-model.gguf",
            ));
            if starting_track == SubtitleTrack::ExternalSrt {
                player.file_subtitles.push(SubtitleSegment {
                    start_ms: 0,
                    end_ms: 1_000,
                    source_text: "外部字幕".into(),
                    translated_text: None,
                    generation: player.clock.generation(),
                });
            }

            let (pending_epoch, _) = player.begin_full_translation()?;
            player.select_subtitle_track(SubtitleTrack::Live);
            assert_ne!(
                player.full_translation_epoch(),
                pending_epoch,
                "切换到 Live 必须使挂起的整片结果过期"
            );
            assert_eq!(player.subtitle_track(), SubtitleTrack::Live);
            assert!(
                !player.apply_full_translation(
                    pending_epoch,
                    vec![SubtitleSegment {
                        start_ms: 0,
                        end_ms: 2_000,
                        source_text: "过期整片结果".into(),
                        translated_text: Some("stale".into()),
                        generation: player.clock.generation(),
                    }],
                ),
                "用户改选 Live 后不得应用旧批次结果"
            );
            assert!(player.full_translation_subtitles.is_empty());
        }
        Ok(())
    }

    #[test]
    fn switching_between_live_and_automatic_resumes_live_after_batch_retirement()
    -> Result<(), String> {
        let mut player = PlayerController::new();
        player.current_video = Some(PathBuf::from("resume-live-after-batch.mkv"));
        player.pipeline = Some(PlaybackPipeline::from_decoders(
            Box::new(echo_media::SyntheticMediaDecoder::new(
                DemuxRole::Playback,
                2,
                2,
                3_000,
            )),
            None,
            DualDemuxConfig::default(),
        ));
        player.subtitle_track = SubtitleTrack::Live;
        player.asr_model_override = Some(PathBuf::from(
            "/non-existent-full-translation-test-model.gguf",
        ));

        let (pending_epoch, _) = player.begin_full_translation()?;
        player.select_subtitle_track(SubtitleTrack::Automatic);

        assert_ne!(player.full_translation_epoch(), pending_epoch);
        assert_eq!(player.subtitle_track(), SubtitleTrack::Automatic);
        assert!(
            player.last_live_config.is_some(),
            "Automatic 与 Live 同为实时来源时，已退休的 Worker 也要从当前位置重新启动"
        );
        assert!(!player.apply_full_translation(
            pending_epoch,
            vec![SubtitleSegment {
                start_ms: 0,
                end_ms: 2_000,
                source_text: "过期整片结果".into(),
                translated_text: Some("stale".into()),
                generation: player.clock.generation(),
            }],
        ));
        Ok(())
    }

    #[test]
    fn model_path_overrides_are_retained_for_later_video_opens() {
        let mut player = PlayerController::new();
        let asr = PathBuf::from("models/asr.gguf");
        let llm = PathBuf::from("models/llm.gguf");
        player.set_model_paths(Some(asr.clone()), Some(llm.clone()));

        assert_eq!(player.asr_model_override, Some(asr));
        assert_eq!(player.llm_model_override, Some(llm));

        player.set_model_paths(None, None);
        assert_eq!(player.asr_model_override, None);
        assert_eq!(player.llm_model_override, None);
    }

    #[test]
    fn subtitle_offsets_are_signed_delays_and_volume_is_clamped() {
        let mut player = PlayerController::new();
        player.push_subtitle(SubtitleSegment {
            start_ms: 0,
            end_ms: 100,
            source_text: "edge".into(),
            translated_text: None,
            generation: player.clock.generation(),
        });
        player.clock.advance_to(50);

        assert_eq!(player.active_subtitles().len(), 1);
        assert!(player.active_subtitles_at(100).is_empty());
        assert_eq!(player.active_subtitles_at(-10).len(), 1);

        player.set_subtitle_offset_ms(300);
        assert_eq!(player.subtitle_offset_ms(), 300);
        assert_eq!(subtitle_query_pts(550, player.subtitle_offset_ms()), 250);
        assert_eq!(inference_seek_target(200, player.subtitle_offset_ms()), 0);
        assert_eq!(inference_seek_target(550, player.subtitle_offset_ms()), 250);
        assert_eq!(inference_seek_target(550, -300), 550);

        player.set_volume(1.5);
        assert_eq!(player.volume(), 1.0);
        player.set_volume(f32::NAN);
        assert_eq!(player.volume(), 1.0);

        player.open_video(PathBuf::from("subtitle-offset-reset-test.mkv"));
        assert_eq!(player.subtitle_offset_ms(), 0);
    }

    #[test]
    fn ass_slices_reuse_single_sources_and_keep_external_pixels_below_libass() {
        let pixel = |value| RgbaBitmapSlice {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            stride: 4,
            rgba: vec![value, 0, 0, 255],
        };
        let supplied = [pixel(1), pixel(2)];
        let external = combine_ass_slices(&supplied, Vec::new());
        assert_eq!(external.as_ptr(), supplied.as_ptr());
        let rendered = vec![pixel(3), pixel(4)];
        let list = rendered.as_ptr();
        let pixels = rendered[0].rgba.as_ptr();
        let native = combine_ass_slices(&[], rendered);
        assert_eq!(native.as_ptr(), list);
        let combined = combine_ass_slices(&supplied, native.into_owned());
        assert_eq!(
            combined.iter().map(|item| item.rgba[0]).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(combined[2].rgba.as_ptr(), pixels);
        assert_eq!(supplied[0].rgba[0], 1);
    }

    #[test]
    fn ass_vertical_bounds_normalize_visible_slice_union() {
        let slices = [
            RgbaBitmapSlice {
                x: -3,
                y: 80,
                width: 10,
                height: 20,
                stride: 40,
                rgba: vec![],
            },
            RgbaBitmapSlice {
                x: 2,
                y: 200,
                width: 10,
                height: 20,
                stride: 40,
                rgba: vec![],
            },
        ];
        assert_eq!(ass_vertical_bounds(&slices, 100, 100), Some((0.8, 1.0)));
        assert_eq!(ass_vertical_bounds(&slices, 0, 100), None);
    }

    #[test]
    fn software_audio_drains_a_large_tick_with_reusable_bounded_scratch() {
        let mut player = PlayerController::new();
        player.clock.play();
        let samples = vec![0.5; 9_600];
        assert_eq!(player.audio.enqueue_samples(&samples), samples.len());

        assert_eq!(
            player.render_software_audio(i64::MAX),
            SoftwareAudioFill::Partial
        );
        assert_eq!(player.pts_ms(), 100);
        assert_eq!(player.software_audio_mix.len(), 4_096);
        let scratch = player.software_audio_mix.as_ptr();

        assert_eq!(
            player.render_software_audio(i64::MAX),
            SoftwareAudioFill::Empty
        );
        assert_eq!(player.pts_ms(), 100);
        assert_eq!(player.audio.enqueue_samples(&[0.5; 96]), 96);
        assert_eq!(player.render_software_audio(1), SoftwareAudioFill::Full);
        assert_eq!(player.pts_ms(), 101);
        assert_eq!(player.software_audio_mix.as_ptr(), scratch);
    }

    #[test]
    fn software_clock_fills_the_partial_silent_tail_only_after_audio_ends() {
        for (audio_finished, expected_pts_ms) in [(true, 300), (false, 10)] {
            let mut player = PlayerController::new();
            player.enable_background_decode();
            player.clock.play();
            assert_eq!(player.audio.enqueue_samples(&[0.5; 960]), 960);

            player.advance_software_audio_clock(300, audio_finished);

            assert_eq!(player.pts_ms(), expected_pts_ms);
        }
    }

    #[test]
    fn completion_drains_selected_audio_and_ignores_an_unrelated_long_container_tail()
    -> Result<(), String> {
        struct AudioTailDecoder {
            info: MediaInfo,
            video: std::collections::VecDeque<VideoFrame>,
            audio: Option<AudioPcmChunk>,
        }

        impl MediaDecoder for AudioTailDecoder {
            fn info(&self) -> &MediaInfo {
                &self.info
            }

            fn role(&self) -> DemuxRole {
                DemuxRole::Playback
            }

            fn next_video_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
                Ok(self.video.pop_front())
            }

            fn next_audio_chunk(&mut self) -> Result<Option<AudioPcmChunk>, MediaError> {
                Ok(self.audio.take())
            }

            fn seek(&mut self, _: Pts) -> Result<(), MediaError> {
                Ok(())
            }
        }

        for (duration, last_pts) in [
            (None, 80),
            (Some(Duration::from_secs(240)), 80),
            (Some(Duration::from_secs(2)), 1_000),
        ] {
            let mut player = PlayerController::new();
            player.pipeline = Some(PlaybackPipeline::from_decoders(
                Box::new(AudioTailDecoder {
                    info: MediaInfo {
                        duration,
                        ..MediaInfo::default()
                    },
                    video: [0, last_pts]
                        .map(|pts| echo_render::generate_demo_video_frame(2, 2, pts))
                        .into(),
                    audio: Some(AudioPcmChunk {
                        pts: Pts::from_millis(0),
                        sample_rate: 48_000,
                        channels: 2,
                        samples: vec![0.5; 9_600],
                    }),
                }),
                None,
                DualDemuxConfig::default(),
            ));
            player.clock.play();

            assert!(player.step_playback(0, 2, 2)?.is_some());
            let _ = player.step_playback(50, 2, 2)?;
            assert_eq!(player.pts_ms(), 50);
            assert!(
                !player.take_playback_finished(),
                "已出队但尚未播放完的 PCM 仍需保留"
            );

            let late_by = VIDEO_SYNC_TOLERANCE_MS + 1;
            let since_first_tick = last_pts + late_by - player.pts_ms();
            let last_frame = player
                .step_playback(since_first_tick, 2, 2)?
                .ok_or("未呈现末帧")?;
            assert_eq!(last_frame.pts.as_millis(), last_pts);
            assert!(!player.take_playback_finished(), "末帧仍应停留一个帧周期");

            let _ = player.step_playback(last_pts - late_by - 1, 2, 2)?;
            assert_eq!(player.pts_ms(), 2 * last_pts - 1);
            assert!(!player.take_playback_finished(), "低帧率末帧不能提前结束");

            let _ = player.step_playback(1, 2, 2)?;
            assert!(
                player.take_playback_finished(),
                "音视频已结束，声明时长不应拖延连播"
            );
            assert_eq!(player.state(), PlaybackState::Paused);
        }
        Ok(())
    }

    #[test]
    fn long_surround_gap_fills_available_capacity_in_one_tick() {
        let chunk = AudioPcmChunk {
            pts: Pts::from_millis(1_000),
            sample_rate: 48_000,
            channels: 6,
            samples: vec![1.0; 6],
        };
        let mut queued = 0;
        let available = 33 * 48 * 6;
        let complete = queue_timed_audio(
            &chunk,
            Pts::from_millis(0),
            &mut queued,
            available,
            |samples| {
                assert!(samples.iter().all(|&sample| sample == 0.0));
                samples.len()
            },
        );
        assert!(!complete);
        assert_eq!(queued, 33 * 48);
    }

    #[test]
    fn decode_error_stops_playback_and_is_not_retried_until_open() {
        struct BrokenDecoder {
            info: MediaInfo,
            attempts: Rc<Cell<usize>>,
        }

        impl MediaDecoder for BrokenDecoder {
            fn info(&self) -> &MediaInfo {
                &self.info
            }
            fn role(&self) -> DemuxRole {
                DemuxRole::Playback
            }
            fn next_video_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
                self.attempts.set(self.attempts.get() + 1);
                Err(MediaError::DecodeFailed("示例解码失败".into()))
            }
            fn next_audio_chunk(&mut self) -> Result<Option<AudioPcmChunk>, MediaError> {
                Ok(None)
            }
            fn seek(&mut self, _: Pts) -> Result<(), MediaError> {
                Ok(())
            }
        }

        let attempts = Rc::new(Cell::new(0));
        let mut player = PlayerController::new();
        player.pipeline = Some(PlaybackPipeline::from_decoders(
            Box::new(BrokenDecoder {
                info: MediaInfo {
                    duration: None,
                    video_streams: vec![],
                    audio_streams: vec![],
                    subtitle_streams: vec![],
                },
                attempts: Rc::clone(&attempts),
            }),
            None,
            DualDemuxConfig::default(),
        ));
        player.clock.play();
        let result = player.step_playback(33, 320, 180);
        assert!(matches!(result, Err(ref error) if error.contains("示例解码失败")));
        assert_eq!(
            player.playback_error(),
            result.as_ref().err().map(String::as_str)
        );
        assert_eq!(player.state(), PlaybackState::Stopped);
        player.toggle_play_pause();
        assert_eq!(player.state(), PlaybackState::Stopped);
        assert!(matches!(player.step_playback(33, 320, 180), Ok(None)));
        assert_eq!(attempts.get(), 1);

        player.open_video(PathBuf::from("sample.mkv"));
        assert!(player.playback_error().is_some());
        assert_eq!(player.state(), PlaybackState::Stopped);
    }

    #[cfg(feature = "native-media")]
    #[test]
    fn missing_media_stops_native_playback() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("missing-video-for-test.mkv");
        let mut player = PlayerController::new();
        player.open_video(path.clone());
        assert_eq!(player.current_video(), Some(&path));
        assert_eq!(player.state(), PlaybackState::Stopped);
        assert!(
            player
                .playback_error()
                .is_some_and(|error| error.contains("播放失败"))
        );
        assert!(matches!(player.step_playback(33, 320, 180), Ok(None)));
    }

    #[test]
    fn playback_audio_pads_gaps_and_retries_the_unqueued_suffix() {
        let origin = Pts::from_millis(100);
        let chunk = AudioPcmChunk {
            pts: Pts::from_millis(102),
            sample_rate: 1_000,
            channels: 2,
            samples: vec![1.0, -1.0, 0.5, -0.5],
        };
        let mut queued = 0;
        let mut output = Vec::new();
        let mut write = |samples: &[f32]| {
            output.extend_from_slice(samples);
            samples.len()
        };
        assert!(!queue_timed_audio(
            &chunk,
            origin,
            &mut queued,
            6,
            &mut write
        ));
        assert_eq!(queued, 3);
        assert!(queue_timed_audio(
            &chunk,
            origin,
            &mut queued,
            2,
            &mut write
        ));
        assert_eq!(output, [0.0, 0.0, 0.0, 0.0, 1.0, -1.0, 0.5, -0.5]);
    }

    #[test]
    fn sub_command_routes_to_headless_cli_before_gui() {
        let mode = resolve_launch_mode(["--version"]);
        assert!(matches!(
            mode,
            Ok(LaunchMode::HeadlessCli(echo_cli::CliCommand::Version))
        ));

        let gui = resolve_launch_mode(["demo.mkv"]);
        assert_eq!(
            gui,
            Ok(LaunchMode::DesktopGui {
                initial_video: Some(PathBuf::from("demo.mkv"))
            })
        );
        assert!(MAIN_SLINT_UI.contains("EchoMainWindow"));
    }

    #[cfg(unix)]
    #[test]
    fn startup_media_path_preserves_non_utf8_arguments() {
        use std::os::unix::ffi::OsStringExt as _;

        let path = OsString::from_vec(b"movie-\xff.mkv".to_vec());
        assert_eq!(
            resolve_launch_mode_os([path.clone()]),
            Ok(LaunchMode::DesktopGui {
                initial_video: Some(PathBuf::from(path)),
            })
        );
    }

    #[test]
    fn player_controller_coordinates_seek_subtitles_and_frame_presentation()
    -> Result<(), aoidos_media::MediaError> {
        let path = PathBuf::from("injected-demo-fixture.mkv");
        let mut player = PlayerController::new();
        let mut pipeline = PlaybackPipeline::from_decoders(
            Box::new(echo_media::SyntheticMediaDecoder::new(
                aoidos_media::DemuxRole::Playback,
                8,
                8,
                180_000,
            )),
            Some(Box::new(echo_media::SyntheticMediaDecoder::new(
                aoidos_media::DemuxRole::AiPrefetch,
                8,
                8,
                180_000,
            ))),
            DualDemuxConfig::default(),
        );
        pipeline.pump_playback()?;
        player.current_video = Some(path.clone());
        player.clock.play();
        player.pipeline = Some(pipeline);
        assert_eq!(player.state(), PlaybackState::Playing);
        assert_eq!(player.current_video(), Some(&path));

        let gen_id = player.seek_ms(2_000);
        assert!(player.prefetch_target_ms() >= 17_000);
        assert!(player.push_subtitle(SubtitleSegment {
            start_ms: 1_500,
            end_ms: 3_000,
            source_text: "hello".into(),
            translated_text: Some("你好".into()),
            generation: gen_id,
        }));
        assert_eq!(player.active_subtitles().len(), 1);

        let frame = VideoFrame {
            pts: Pts::from_millis(2_005),
            width: 2,
            height: 2,
            format: PixelFormat::Rgba8,
            backend: HwAccelBackend::Software,
            planes: vec![vec![255; 16]],
            strides: vec![8],
        };
        let presented = match player.try_present_video_frame(&frame, &[]) {
            Ok(v) => v,
            Err(err) => panic!("帧合成失败：{err}"),
        };
        assert!(presented.is_some());

        // 验证 step_playback 驱动双解复用管线与音频主时钟推进
        let stepped = match player.step_playback(33, 320, 180) {
            Ok(v) => v,
            Err(err) => panic!("播放步进失败：{err}"),
        };
        assert!(stepped.is_some());
        assert!(player.pts_ms() >= 2_000);
        assert_eq!(player.active_backend(), HwAccelBackend::Software);
        Ok(())
    }

    #[cfg(feature = "native-media")]
    #[test]
    #[ignore = "需要原生 SDK 与 AOIDOS_PLAYBACK_SMOKE_DIR 中的 1080p H.264 和 HEVC 样片"]
    fn native_playback_presents_frames_and_seeks() -> Result<(), Box<dyn std::error::Error>> {
        verify_native_playback(&["h264", "hevc"])
    }

    #[cfg(feature = "native-media")]
    #[test]
    #[ignore = "需要支持软件 AV1 解码的原生 SDK 与 AOIDOS_PLAYBACK_SMOKE_DIR 中的 AV1 样片"]
    fn native_playback_presents_av1_frames_and_seeks() -> Result<(), Box<dyn std::error::Error>> {
        verify_native_playback(&["av1"])
    }

    #[cfg(feature = "native-media")]
    fn verify_native_playback(codecs: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
        let fixtures = std::env::var_os("AOIDOS_PLAYBACK_SMOKE_DIR")
            .map(PathBuf::from)
            .ok_or("缺少 AOIDOS_PLAYBACK_SMOKE_DIR")?;

        for codec in codecs {
            let mut player = PlayerController::new();
            player.open_video(fixtures.join(format!("{codec}.mkv")));
            let mut presented = 0;
            for _ in 0..30 {
                if let Some((width, height)) =
                    player.step_playback_with(33, 320, 180, |_, frame, _| {
                        Ok((frame.width, frame.height))
                    })?
                {
                    assert_eq!((width, height), (1920, 1080), "{codec} 帧尺寸应与样片一致");
                    presented += 1;
                }
            }
            assert!(
                presented >= 5,
                "{codec} 应连续呈现视频帧，实际 {presented} 帧"
            );
            assert!(player.pts_ms() >= 700, "{codec} 播放时钟应连续推进");

            player.seek_ms(250);
            let frame_pts =
                player.step_playback_with(0, 320, 180, |_, frame, _| Ok(frame.pts.as_millis()))?;
            assert!(
                frame_pts.is_some_and(|pts| (230..=400).contains(&pts)),
                "{codec} 应展示 Seek 后的帧，实际 {frame_pts:?}"
            );
        }
        Ok(())
    }

    #[cfg(feature = "native-media")]
    #[test]
    #[ignore = "需要正式 SDK 与 AOIDOS_PLAYBACK_SMOKE_DIR 中的 1080p 样片"]
    fn native_background_playback_presents_and_seeks() -> Result<(), Box<dyn std::error::Error>> {
        use std::time::{Duration, Instant};

        let fixtures = std::env::var_os("AOIDOS_PLAYBACK_SMOKE_DIR")
            .map(PathBuf::from)
            .ok_or("缺少 AOIDOS_PLAYBACK_SMOKE_DIR")?;
        let mut player = PlayerController::new();
        player.enable_background_decode();

        for codec in ["h264", "hevc", "av1"] {
            player.open_video(fixtures.join(format!("{codec}.mkv")));
            assert_eq!(player.state(), PlaybackState::Playing);
            let deadline = Instant::now() + Duration::from_secs(6);
            let mut played = 0;
            while played < 5 && Instant::now() < deadline {
                if let Some(size) = player.step_playback_with(33, 320, 180, |_, frame, _| {
                    Ok((frame.width, frame.height))
                })? {
                    assert_eq!(size, (1920, 1080));
                    played += 1;
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            assert_eq!(played, 5, "{codec} 后台解码应连续呈现画面");

            player.toggle_play_pause();
            player.seek_ms(1_000);
            player.seek_ms(250);
            let deadline = Instant::now() + Duration::from_secs(6);
            let pts = loop {
                if let Some(pts) = player
                    .step_playback_with(0, 320, 180, |_, frame, _| Ok(frame.pts.as_millis()))?
                {
                    break pts;
                }
                assert!(
                    Instant::now() < deadline,
                    "{codec} 等待暂停 Seek 后首帧超时"
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            assert!((230..=400).contains(&pts), "{codec} 最新 Seek 首帧为 {pts}");
            assert_eq!(player.state(), PlaybackState::Paused);
            assert_eq!(player.pts_ms(), 250);
            assert!(!player.needs_playback_preview());
        }
        Ok(())
    }

    #[cfg(feature = "native-media")]
    #[test]
    #[ignore = "需要原生 SDK、已安装模型和 AOIDOS_SMOKE_MEDIA 指定的音视频样片"]
    fn native_live_subtitles_recover_after_seeks() -> Result<(), Box<dyn std::error::Error>> {
        use std::time::{Duration, Instant};

        let path = std::env::var_os("AOIDOS_SMOKE_MEDIA")
            .map(PathBuf::from)
            .ok_or("缺少 AOIDOS_SMOKE_MEDIA")?;
        let mut player = PlayerController::new();
        player.enable_background_decode();
        player.open_video(path);
        player.toggle_play_pause();
        player.seek_ms(1_000);
        player.seek_ms(7_000);
        let generation = player.seek_ms(4_000);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let _ = player.step_playback_with(0, 320, 180, |_, _, _| Ok(()))?;
            if player.active_subtitles().iter().any(|subtitle| {
                subtitle.generation == generation && subtitle.translated_text.is_some()
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "连续 Seek 后 15 秒内应显示新代际双语字幕（状态：{:?}，PTS：{}）",
                player.inference_status(),
                player.pts_ms(),
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
