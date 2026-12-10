//! `echo-app`：L4 桌面播放器组合根。
//!
//! - 终端传入 `sub` 子命令时，在初始化任何 GUI/窗口系统前直接分发至 [`echo_cli`]；
//! - 桌面播放模式由 [`PlayerController`] 统一装配主时钟、音频引擎、视频/ASS 合成器、
//!   双解复用预读策略、播放列表与字幕区间索引。

use std::path::PathBuf;

use aoidos_media::{RgbaBitmapSlice, VideoFrame};
use echo_audio::{AudioEngine, AudioOutputSpec};
use echo_core::{AudioMasterClock, PlaybackState, SubtitleIndex, SubtitleSegment};
use echo_ipc::{SidecarClient, WorkerKind};
use echo_media::{DualDemuxConfig, SubtitleOverlayEngine};
use echo_render::{
    ColorSpace, ComposedRgbaFrame, FrameComposer, FrameSyncDecision, evaluate_frame_sync,
};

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
    subtitles: SubtitleIndex,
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
            subtitles: SubtitleIndex::new(),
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
        let srt_candidate = path.with_extension("srt");
        let idx = self.playlist.len();
        self.playlist.push(path);
        self.current_index = Some(idx);
        let gen_id = self.clock.seek(0);
        self.subtitles.set_min_generation(gen_id);
        self.audio.reset_for_seek(0);
        self.clock.play();

        // 若同目录存在同名外挂 .srt，自动解析载入字幕索引
        if let Ok(srt_text) = std::fs::read_to_string(&srt_candidate)
            && let Ok(parsed) = echo_models::parse_srt(&srt_text)
        {
            for mut seg in parsed {
                seg.generation = gen_id;
                self.subtitles.insert(seg);
            }
        }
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
        let gen_id = self.clock.seek(target_ms);
        self.subtitles.set_min_generation(gen_id);
        self.audio.reset_for_seek(target_ms);
        if let Some(asr) = self.asr_worker.as_mut() {
            let _ = asr.cancel_job();
        }
        if let Some(llm) = self.llm_worker.as_mut() {
            let _ = llm.cancel_job();
        }
        gen_id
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
    }
}
