//! `echo-app`：L4 桌面播放器组合根。
//!
//! - 终端传入 `sub` 子命令时，在初始化任何 GUI/窗口系统前直接分发至 [`echo_cli`]；
//! - 桌面播放模式由 [`PlayerController`] 统一装配主时钟、音频引擎、视频/ASS 合成器、
//!   双解复用预读策略、播放列表与字幕区间索引。

use std::path::PathBuf;

use aoidos_media::{HwAccelBackend, Pts, RgbaBitmapSlice, VideoFrame};
use echo_audio::{AudioEngine, AudioOutputSpec};
use echo_core::{AudioMasterClock, PlaybackState, SubtitleIndex, SubtitleSegment};
use echo_ipc::{SidecarClient, WorkerKind};
use echo_media::{DualDemuxConfig, PlaybackPipeline, SubtitleOverlayEngine};
use echo_render::{
    ColorSpace, ComposedRgbaFrame, FrameComposer, FrameSyncDecision, evaluate_frame_sync,
};

mod live_inference;

use live_inference::LiveInference;

/// 声明式 Slint 主窗口源码（供桌面端 Slint 编译与校验引用）。
pub const MAIN_SLINT_UI: &str = include_str!("../ui/main.slint");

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
    let tokens: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    match tokens.first().map(String::as_str) {
        None => Ok(LaunchMode::DesktopGui {
            initial_video: None,
        }),
        Some("sub" | "models" | "-V" | "--version" | "-h" | "--help") => {
            Ok(LaunchMode::HeadlessCli(echo_cli::parse_args(tokens)?))
        }
        Some(flag) if flag.starts_with('-') => Err(format!("未知参数：{flag}")),
        Some(path) => Ok(LaunchMode::DesktopGui {
            initial_video: Some(PathBuf::from(path)),
        }),
    }
}

/// 桌面播放器状态与子系统组合根。
pub struct PlayerController {
    clock: AudioMasterClock,
    audio: AudioEngine,
    composer: FrameComposer,
    overlay: SubtitleOverlayEngine,
    demux_config: DualDemuxConfig,
    pipeline: Option<PlaybackPipeline>,
    subtitles: SubtitleIndex,
    file_subtitles: Vec<SubtitleSegment>,
    live_inference: Option<LiveInference>,
    asr_worker: Option<SidecarClient>,
    llm_worker: Option<SidecarClient>,
    playlist: Vec<PathBuf>,
    current_index: Option<usize>,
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
            composer: FrameComposer::new(ColorSpace::Bt709),
            overlay: SubtitleOverlayEngine::null(),
            demux_config: DualDemuxConfig::default(),
            pipeline: None,
            subtitles: SubtitleIndex::new(),
            file_subtitles: Vec::new(),
            live_inference: None,
            asr_worker: None,
            llm_worker: None,
            playlist: Vec::new(),
            current_index: None,
        }
    }

    /// 挂载已启动的 `aoidos-asr-worker` 客户端。
    pub fn attach_asr_worker(&mut self, worker: SidecarClient) {
        self.asr_worker = Some(worker);
    }

    /// 挂载已启动的 `aoidos-llm-worker` 客户端。
    pub fn attach_llm_worker(&mut self, worker: SidecarClient) {
        self.llm_worker = Some(worker);
    }

    pub fn open_video(&mut self, path: PathBuf) {
        self.live_inference = None;
        let srt_candidate = path.with_extension("srt");
        let ass_candidate = path.with_extension("ass");
        let ssa_candidate = path.with_extension("ssa");
        let mut pipe = PlaybackPipeline::open_or_fallback(&path, self.demux_config.clone());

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
        }

        let _ = pipe.pump_playback();
        self.pipeline = Some(pipe);

        let idx = self.playlist.len();
        self.playlist.push(path);
        self.current_index = Some(idx);
        let gen_id = self.clock.seek(0);
        self.audio.reset_for_seek(0);
        self.clock.play();

        // 若同目录存在同名外挂 .srt，自动解析载入字幕索引
        self.file_subtitles = std::fs::read_to_string(&srt_candidate)
            .ok()
            .and_then(|text| echo_models::parse_srt(&text).ok())
            .unwrap_or_default();
        self.reset_subtitles(gen_id);
        if self.file_subtitles.is_empty() && self.pipeline_fallback_reason().is_none() {
            self.live_inference = LiveInference::discover(gen_id);
        }

        // 若同目录存在同名外挂 .ass / .ssa，自动载入特效字幕渲染引擎
        if let Ok(ass_bytes) =
            std::fs::read(&ass_candidate).or_else(|_| std::fs::read(&ssa_candidate))
        {
            let _ = self.overlay.load_ass(&ass_bytes);
        }
    }

    /// 返回当前播放管线实际生效的解码后端（硬解或软件回退）。
    #[must_use]
    pub fn active_backend(&self) -> HwAccelBackend {
        self.pipeline
            .as_ref()
            .map_or(HwAccelBackend::Software, PlaybackPipeline::active_backend)
    }

    /// 若当前处于媒体管线降级模式，返回降级原因摘要。
    #[must_use]
    pub fn pipeline_fallback_reason(&self) -> Option<&str> {
        self.pipeline
            .as_ref()
            .and_then(PlaybackPipeline::fallback_reason)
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

    #[must_use]
    pub const fn playback_rate(&self) -> f32 {
        self.clock.playback_rate()
    }

    pub fn set_playback_rate(&mut self, rate: f32) {
        self.clock.set_playback_rate(rate);
    }

    #[must_use]
    pub const fn is_muted(&self) -> bool {
        self.audio.is_muted()
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.audio.set_muted(muted);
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
        self.poll_live_subtitles();
        let Some(mut pipe) = self.pipeline.take() else {
            return self.step_demo_frame(delta_ms, fallback_w, fallback_h);
        };

        let _ = pipe.pump_playback();

        if self.clock.state() == PlaybackState::Playing && delta_ms > 0 {
            // 先 peek 确认环形缓冲有足够空间再出队，避免半包丢弃与声道错位
            while let Some(chunk) = pipe.peek_audio_chunk() {
                if self.audio.available_write() < chunk.samples.len() {
                    break;
                }
                if let Some(popped) = pipe.pop_audio_chunk() {
                    let _ = self.audio.enqueue_samples(&popped.samples);
                }
            }
            let spec = self.audio.spec();
            let frames = ((u64::from(spec.sample_rate) * (delta_ms as u64)) / 1_000) as usize;
            let sample_count = frames.saturating_mul(usize::from(spec.channels.max(1)));
            let mut mix_buf = vec![0.0_f32; sample_count];
            let consumed = self.audio.render_callback(&mut mix_buf, &mut self.clock);
            if consumed == 0 {
                let scaled =
                    ((delta_ms as f64) * f64::from(self.clock.playback_rate())).round() as i64;
                let next_pts = self.clock.pts_ms().saturating_add(scaled);
                self.clock.advance_to(next_pts);
                // 同步重置音频基准，避免音频恢复后主时钟回跳
                self.audio.reset_for_seek(next_pts);
            }
        }

        // 按音频主时钟丢弃过期帧并在命中呈现窗口时合成；无论是否出错都保证归还 self.pipeline
        let mut result: Result<Option<ComposedRgbaFrame>, String> = Ok(None);
        let mut pump_retries = 0_u8;
        loop {
            let Some(front) = pipe.peek_video_frame() else {
                if pump_retries < 2 {
                    pump_retries += 1;
                    if let Ok(stats) = pipe.pump_playback()
                        && stats.video_frames_queued > 0
                    {
                        continue;
                    }
                }
                break;
            };
            match evaluate_frame_sync(front.pts, &self.clock, 20) {
                FrameSyncDecision::DropLate => {
                    let _ = pipe.pop_video_frame();
                }
                FrameSyncDecision::PresentNow => {
                    if let Some(frame) = pipe.pop_video_frame() {
                        result = self.try_present_video_frame(&frame, &[]);
                    }
                    break;
                }
                FrameSyncDecision::WaitMs(_) => {
                    // Seek 或打开首帧预览（delta_ms == 0）时直接展示下一可用帧，避免暂停态残留旧画面
                    if delta_ms == 0
                        && let Some(frame) = pipe.pop_video_frame()
                    {
                        let mut combined = Vec::new();
                        if let Ok(extra) = self.overlay.render_at(frame.pts.as_millis()) {
                            combined.extend(extra);
                        }
                        result = self.composer.compose(&frame, &combined).map(Some);
                    }
                    break;
                }
            }
        }

        self.pipeline = Some(pipe);
        result
    }

    /// 更新后台字幕，暂停期间也可接收 Seek 后的新结果。
    pub fn poll_live_subtitles(&mut self) {
        if let (Some(inference), Some(pipe)) = (&mut self.live_inference, &mut self.pipeline) {
            let (original, translated) = inference.step(pipe, &self.clock);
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
        if self.clock.state() == PlaybackState::Playing {
            let scaled =
                ((delta_ms.max(0) as f64) * f64::from(self.clock.playback_rate())).round() as i64;
            let next_pts = self.clock.pts_ms().saturating_add(scaled);
            self.clock.advance_to(next_pts);
        }
        let frame = echo_render::generate_demo_video_frame(width, height, self.clock.pts_ms());
        self.try_present_video_frame(&frame, &[])
    }

    #[must_use]
    pub fn current_video(&self) -> Option<&PathBuf> {
        self.current_index.and_then(|idx| self.playlist.get(idx))
    }

    #[must_use]
    pub const fn state(&self) -> PlaybackState {
        self.clock.state()
    }

    pub fn toggle_play_pause(&mut self) {
        match self.clock.state() {
            PlaybackState::Playing => self.clock.pause(),
            PlaybackState::Paused | PlaybackState::Stopped => self.clock.play(),
        }
    }

    /// 响应 Seek：递增会话代际号、向双 Sidecar 发送 `CancelJob` 抢占重置并清空音频缓冲。
    pub fn seek_ms(&mut self, target_ms: i64) -> u64 {
        let clamped = target_ms.max(0);
        let gen_id = self.clock.seek(clamped);
        self.reset_subtitles(gen_id);
        if let Some(inference) = &mut self.live_inference {
            inference.seek(gen_id, clamped);
        }
        self.audio.reset_for_seek(clamped);
        if let Some(pipe) = self.pipeline.as_mut() {
            let _ = pipe.seek(Pts::from_millis(clamped));
            let _ = pipe.pump_playback();
        }
        if let Some(asr) = self.asr_worker.as_mut() {
            let _ = asr.cancel_job();
        }
        if let Some(llm) = self.llm_worker.as_mut() {
            let _ = llm.cancel_job();
        }
        gen_id
    }

    fn reset_subtitles(&mut self, generation: u64) {
        self.subtitles = SubtitleIndex::new();
        self.subtitles.set_min_generation(generation);
        for mut segment in self.file_subtitles.iter().cloned() {
            segment.generation = generation;
            self.subtitles.insert(segment);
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
        self.subtitles.active_at(self.clock.pts_ms())
    }

    /// 按音频主时钟同步并合成一帧视频 + ASS 特效字幕。
    pub fn try_present_video_frame(
        &mut self,
        frame: &VideoFrame,
        ass_slices: &[RgbaBitmapSlice],
    ) -> Result<Option<ComposedRgbaFrame>, String> {
        match evaluate_frame_sync(frame.pts, &self.clock, 20) {
            FrameSyncDecision::DropLate | FrameSyncDecision::WaitMs(_) => Ok(None),
            FrameSyncDecision::PresentNow => {
                let mut combined = ass_slices.to_vec();
                if let Ok(extra) = self.overlay.render_at(frame.pts.as_millis()) {
                    combined.extend(extra);
                }
                self.composer.compose(frame, &combined).map(Some)
            }
        }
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

#[cfg(test)]
mod tests {
    use aoidos_media::{HwAccelBackend, PixelFormat, Pts};

    use super::*;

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

    #[test]
    fn player_controller_coordinates_seek_subtitles_and_frame_presentation() {
        let mut player = PlayerController::new();
        player.open_video(PathBuf::from("sample.mkv"));
        assert_eq!(player.state(), PlaybackState::Playing);
        assert_eq!(player.current_video(), Some(&PathBuf::from("sample.mkv")));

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
        player.open_video(path);
        assert!(
            player.pipeline_fallback_reason().is_none(),
            "必须使用原生媒体解复用器"
        );
        player.toggle_play_pause();
        for _ in 0..32 {
            player.poll_live_subtitles();
            std::thread::sleep(Duration::from_millis(2));
        }
        player.seek_ms(1_000);
        player.seek_ms(7_000);
        let generation = player.seek_ms(4_000);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            player.poll_live_subtitles();
            if player.active_subtitles().iter().any(|subtitle| {
                subtitle.generation == generation && subtitle.translated_text.is_some()
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "连续 Seek 后 3 秒内应显示新代际双语字幕"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
