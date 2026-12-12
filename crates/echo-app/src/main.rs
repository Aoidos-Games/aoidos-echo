//! `aoidos-echo` 主二进制入口：
//! - 终端传入 `sub` / `models` / `--version` / `--help` 时在初始化 Slint 窗口前直通 `echo-cli`；
//! - 其余情况启动 Slint 桌面主窗口（`EchoMainWindow`）并绑定 [`echo_app::PlayerController`]。

use std::cell::{Cell, RefCell};
use std::env;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

use echo_app::{LaunchMode, PlayerController, resolve_launch_mode};
use echo_core::{Locale, PlaybackState, UiStrings};
use slint::{ComponentHandle as _, Timer, TimerMode};

mod desktop_render;

use desktop_render::DesktopRenderer;

#[allow(unsafe_code, clippy::unwrap_used, clippy::expect_used)]
mod ui {
    slint::include_modules!();
}

const RATE_PRESETS: [f32; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];

fn main() -> ExitCode {
    match resolve_launch_mode(env::args().skip(1)) {
        Ok(LaunchMode::HeadlessCli(cmd)) => match echo_cli::execute(cmd) {
            Ok(out) => {
                println!("{out}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("错误：{err}");
                ExitCode::FAILURE
            }
        },
        Ok(LaunchMode::DesktopGui { initial_video }) => {
            match run_desktop_gui_with_fallback(initial_video) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("启动桌面界面失败：{err}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(err) => {
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}

fn run_desktop_gui_with_fallback(
    initial_video: Option<std::path::PathBuf>,
) -> Result<(), slint::PlatformError> {
    let mut retry_software = DesktopRenderer::automatic_gpu_requested();
    match run_desktop_gui(initial_video, &mut retry_software) {
        Err(error) if retry_software => {
            // Slint 的平台是进程级单例，初始化失败后用新进程切换渲染器。
            eprintln!("wgpu 桌面后端启动失败，尝试软件后端：{error}");
            let executable = std::env::current_exe()
                .map_err(|err| slint::PlatformError::Other(err.to_string()))?;
            let status = std::process::Command::new(executable)
                .args(std::env::args_os().skip(1))
                .env("SLINT_BACKEND", "winit-software")
                .status()
                .map_err(|err| slint::PlatformError::Other(err.to_string()))?;
            if status.success() {
                Ok(())
            } else {
                Err(slint::PlatformError::Other(format!(
                    "软件桌面后端退出：{status}"
                )))
            }
        }
        result => result,
    }
}

fn run_desktop_gui(
    initial_video: Option<std::path::PathBuf>,
    retry_software: &mut bool,
) -> Result<(), slint::PlatformError> {
    // 安装进程级崩溃日志处理器，记录原生图形/媒体崩溃上下文
    let crash_dir = aoidos_platform::dirs::cache_dir("aoidos-echo")
        .map(|root| root.join("crash-logs"))
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_default();
    if let Err(err) = aoidos_platform::crash::install_crash_handler(&crash_dir, "aoidos-echo") {
        eprintln!("警告：安装原生崩溃日志处理器失败（{err}），继续启动。");
    }

    DesktopRenderer::select_backend()?;
    let window = ui::EchoMainWindow::new()?;
    let renderer = attach_desktop_renderer(window.window(), *retry_software)?;
    let startup_error = Rc::new(Cell::new(false));
    let startup_deadline = Instant::now() + Duration::from_secs(15);
    let controller = PlayerController::new();
    let controller = Rc::new(RefCell::new(controller));
    let playback_tick = Rc::new(PlaybackTick::default());
    let rate_idx = Rc::new(RefCell::new(1_usize));
    // 默认锚定英文（en）；可通过右上角语言胶囊实时切换 EN / 中文
    let locale = Rc::new(RefCell::new(Locale::En));
    let has_media = initial_video.is_some();

    apply_locale(&window, *locale.borrow(), has_media);

    // 自动 GPU 启动时先完成首帧渲染，再打开媒体和音频设备。
    let startup_video = Rc::new(RefCell::new(initial_video));
    let wait_for_gpu = DesktopRenderer::automatic_gpu_requested();
    if !has_media {
        controller.borrow_mut().load_demo_subtitles();
    }
    if !wait_for_gpu {
        start_playback(&controller, &window, startup_video.borrow_mut().take());
    }
    sync_ui_frame(&controller, &renderer, &window, 0);

    {
        let loc = Rc::clone(&locale);
        let weak = window.as_weak();
        window.on_cycle_locale(move || {
            let next = {
                let mut cur = loc.borrow_mut();
                *cur = cur.next();
                *cur
            };
            if let Some(w) = weak.upgrade() {
                apply_locale(&w, next, has_media);
            }
        });
    }

    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        let playback_tick = Rc::clone(&playback_tick);
        window.on_toggle_play(move || {
            let mut c = ctrl.borrow_mut();
            c.toggle_play_pause();
            playback_tick.rebase_for(Instant::now(), &c);
            if let Some(w) = weak.upgrade() {
                w.set_is_playing(c.state() == PlaybackState::Playing);
            }
        });
    }

    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        let renderer = renderer.clone();
        let playback_tick = Rc::clone(&playback_tick);
        window.on_seek_relative(move |delta_ms| {
            {
                let mut c = ctrl.borrow_mut();
                let next = c.pts_ms().saturating_add(i64::from(delta_ms)).max(0);
                let _ = c.seek_ms(next);
            }
            if let Some(w) = weak.upgrade() {
                sync_ui_frame(&ctrl, &renderer, &w, 0);
            }
            playback_tick.rebase_for(Instant::now(), &ctrl.borrow());
        });
    }

    {
        let ctrl = Rc::clone(&controller);
        let idx_cell = Rc::clone(&rate_idx);
        let weak = window.as_weak();
        window.on_cycle_rate(move || {
            let rate = {
                let mut idx = idx_cell.borrow_mut();
                *idx = (*idx + 1) % RATE_PRESETS.len();
                RATE_PRESETS[*idx]
            };
            ctrl.borrow_mut().set_playback_rate(rate);
            if let Some(w) = weak.upgrade() {
                w.set_rate_label(format!("{rate:.2}x").into());
            }
        });
    }

    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        window.on_toggle_mute(move || {
            let next = {
                let mut c = ctrl.borrow_mut();
                let target = !c.is_muted();
                c.set_muted(target);
                target
            };
            if let Some(w) = weak.upgrade() {
                w.set_is_muted(next);
            }
        });
    }

    // 定时器只安排刷新，播放推进使用实际经过的单调时间。
    let frame_timer = Timer::default();
    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        let renderer = renderer.clone();
        let startup_video = Rc::clone(&startup_video);
        let startup_error = Rc::clone(&startup_error);
        let playback_tick = Rc::clone(&playback_tick);
        frame_timer.start(TimerMode::Repeated, Duration::from_millis(33), move || {
            if let Some(w) = weak.upgrade() {
                if wait_for_gpu
                    && !renderer.gpu_setup_seen()
                    && (renderer.rendering_setup_seen() || Instant::now() >= startup_deadline)
                {
                    startup_error.set(true);
                    let _ = slint::quit_event_loop();
                    return;
                }
                if wait_for_gpu && renderer.gpu_setup_seen() {
                    let video = startup_video.borrow_mut().take();
                    if video.is_some() {
                        start_playback(&ctrl, &w, video);
                        playback_tick.rebase_for(Instant::now(), &ctrl.borrow());
                    }
                }
                let (playing, preview) = {
                    let controller = ctrl.borrow();
                    (
                        controller.state() == PlaybackState::Playing,
                        controller.needs_playback_preview(),
                    )
                };
                let delta_ms = playback_tick.elapsed_ms(Instant::now(), playing && !preview);
                if preview || delta_ms > 0 {
                    sync_ui_frame(&ctrl, &renderer, &w, delta_ms);
                    if preview {
                        playback_tick.rebase_for(Instant::now(), &ctrl.borrow());
                    }
                } else if !playing {
                    let mut controller = ctrl.borrow_mut();
                    controller.poll_live_subtitles();
                    if let Some(error) = controller.playback_error() {
                        w.set_status_badge(error.into());
                    }
                    sync_ui_subtitles(&controller, &w);
                }
            }
        });
    }

    let result = window.run();
    *retry_software &= !renderer.gpu_setup_seen();
    if startup_error.get() {
        return Err(slint::PlatformError::Other("GPU 渲染器未能初始化".into()));
    }
    result
}

#[derive(Default)]
struct PlaybackTick {
    origin: Cell<Option<Instant>>,
}

impl PlaybackTick {
    fn rebase_for(&self, now: Instant, controller: &PlayerController) {
        let advancing =
            controller.state() == PlaybackState::Playing && !controller.needs_playback_preview();
        self.origin.set(advancing.then_some(now));
    }

    fn elapsed_ms(&self, now: Instant, advancing: bool) -> i64 {
        if !advancing {
            self.origin.set(None);
            return 0;
        }
        let origin = self.origin.get().unwrap_or(now);
        let whole_ms =
            i64::try_from(now.saturating_duration_since(origin).as_millis()).unwrap_or(i64::MAX);
        // 只移走已交付的整毫秒，保留定时器间的亚毫秒余量。
        self.origin
            .set(Some(origin + Duration::from_millis(whole_ms as u64)));
        whole_ms
    }
}

fn attach_desktop_renderer(
    window: &slint::Window,
    require_gpu: bool,
) -> Result<DesktopRenderer, slint::PlatformError> {
    let renderer = DesktopRenderer::default();
    if !renderer.attach(window) && require_gpu {
        return Err(slint::PlatformError::Other("无法注册 GPU 渲染通知".into()));
    }
    Ok(renderer)
}

fn start_playback(
    controller: &Rc<RefCell<PlayerController>>,
    window: &ui::EchoMainWindow,
    initial_video: Option<std::path::PathBuf>,
) {
    if let Some(video) = initial_video {
        let title = video
            .file_name()
            .and_then(|name| name.to_str())
            .map_or_else(|| video.display().to_string(), str::to_owned);
        let mut controller = controller.borrow_mut();
        controller.enable_device_audio();
        controller.enable_background_decode();
        controller.open_video(video);
        window.set_media_title(title.into());
        window.set_is_playing(controller.state() == PlaybackState::Playing);
        if let Some(error) = controller.playback_error() {
            window.set_status_badge(error.into());
        }
    }
}

fn sync_ui_frame(
    controller: &Rc<RefCell<PlayerController>>,
    renderer: &DesktopRenderer,
    window: &ui::EchoMainWindow,
    delta_ms: i64,
) {
    let mut c = controller.borrow_mut();
    if let Ok(Some(image)) = c.step_playback_with(delta_ms, 320, 180, |cpu, frame, overlay| {
        renderer.compose(cpu, frame, overlay)
    }) {
        window.set_video_frame(image);
    }
    window.set_current_time_label(format_hms(c.pts_ms()).into());
    window.set_is_playing(c.state() == PlaybackState::Playing);
    if let Some(error) = c.playback_error() {
        window.set_status_badge(error.into());
    }
    sync_ui_subtitles(&c, window);
}

fn sync_ui_subtitles(controller: &PlayerController, window: &ui::EchoMainWindow) {
    let active = controller.active_subtitles();
    let (primary, secondary) = active.first().map_or(("", ""), |segment| {
        segment.translated_text.as_deref().map_or_else(
            || (segment.source_text.as_str(), ""),
            |translation| (translation, segment.source_text.as_str()),
        )
    });
    window.set_primary_subtitle(primary.into());
    window.set_secondary_subtitle(secondary.into());
}

fn apply_locale(window: &ui::EchoMainWindow, locale: Locale, has_media: bool) {
    let s = UiStrings::for_locale(locale);
    if !has_media {
        window.set_media_title(s.no_media_title.into());
    }
    window.set_status_badge(s.status_badge.into());
    window.set_state_playing_label(s.state_playing.into());
    window.set_state_paused_label(s.state_paused.into());
    window.set_play_label(s.btn_play.into());
    window.set_pause_label(s.btn_pause.into());
    window.set_seek_back_label(s.btn_seek_back.into());
    window.set_seek_forward_label(s.btn_seek_forward.into());
    window.set_sound_label(s.btn_sound.into());
    window.set_muted_label(s.btn_muted.into());
    window.set_locale_label(s.locale_badge.into());
}

fn format_hms(ms: i64) -> String {
    let total_secs = ms.max(0) / 1_000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3_600;
    format!("{hours:02}:{mins:02}:{secs:02}")
}

#[cfg(test)]
mod playback_tick_tests {
    use super::*;

    #[test]
    fn delayed_refresh_counts_elapsed_time_and_retains_fractional_milliseconds() {
        let start = Instant::now();
        let tick = PlaybackTick::default();

        assert_eq!(tick.elapsed_ms(start, true), 0);
        assert_eq!(
            tick.elapsed_ms(start + Duration::from_micros(151_500), true),
            151
        );
        assert_eq!(
            tick.elapsed_ms(start + Duration::from_micros(152_200), true),
            1
        );
    }

    #[test]
    fn pause_seek_and_preview_start_a_new_timing_interval() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let tick = PlaybackTick::default();
        let mut controller = PlayerController::new();
        tick.rebase_for(at(0), &controller);

        controller.toggle_play_pause();
        tick.rebase_for(at(1_000), &controller);
        assert_eq!(tick.elapsed_ms(at(1_025), true), 25);

        controller.toggle_play_pause();
        tick.rebase_for(at(1_030), &controller);
        assert_eq!(tick.elapsed_ms(at(2_000), false), 0);
        controller.toggle_play_pause();
        tick.rebase_for(at(2_100), &controller);
        assert_eq!(tick.elapsed_ms(at(2_116), true), 16);

        controller.seek_ms(5_000);
        tick.rebase_for(at(2_130), &controller);
        assert_eq!(tick.elapsed_ms(at(2_132), true), 2);

        assert_eq!(tick.elapsed_ms(at(2_150), false), 0);
        assert_eq!(tick.elapsed_ms(at(2_400), false), 0);
        tick.rebase_for(at(2_410), &controller);
        assert_eq!(tick.elapsed_ms(at(2_440), true), 30);
    }
}

#[cfg(all(test, feature = "gpu-rendering"))]
mod desktop_smoke_tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use slint::{ComponentHandle as _, Timer, TimerMode};

    use super::{DesktopRenderer, PlayerController, attach_desktop_renderer, sync_ui_frame, ui};
    use std::cell::RefCell;

    /// 在真实窗口绘制回调中验证 wgpu 纹理导入和软件图像回退。
    #[test]
    #[ignore = "需要实际窗口系统；CI 使用 Xvfb 和 Mesa"]
    fn desktop_slint_smoke() -> Result<(), Box<dyn std::error::Error>> {
        let expect_gpu = std::env::var_os("SLINT_BACKEND").is_none();
        DesktopRenderer::select_backend()?;
        let window = ui::EchoMainWindow::new()?;
        let renderer = attach_desktop_renderer(window.window(), expect_gpu)?;
        let controller = Rc::new(RefCell::new(PlayerController::new()));
        window.set_is_playing(true);
        let completed = Rc::new(Cell::new(false));
        let completed_for_timer = Rc::clone(&completed);
        let renderer_for_timer = renderer.clone();
        let image_set_after_frame = Rc::new(Cell::new(None));
        let weak = window.as_weak();
        let deadline = Instant::now() + Duration::from_secs(10);
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(30), move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if let Some(frame_number) = image_set_after_frame.get() {
                if (!expect_gpu || renderer_for_timer.rendered_frames() > frame_number)
                    && let Ok(snapshot) = window.window().take_snapshot()
                    && snapshot.width() > 0
                    && snapshot.height() > 0
                {
                    let width = snapshot.width() as usize;
                    let height = snapshot.height() as usize;
                    let index = ((height / 2) * width + width / 4) * 4;
                    let pixel = &snapshot.as_bytes()[index..index + 4];
                    if pixel[0] > 20 && pixel[1] > 30 && pixel[2] > 50 {
                        completed_for_timer.set(true);
                        let _ = slint::quit_event_loop();
                    }
                }
            } else if !expect_gpu || renderer_for_timer.gpu_setup_seen() {
                sync_ui_frame(&controller, &renderer_for_timer, &window, 0);
                let image = window.get_video_frame();
                let imported = image.to_wgpu_30_texture().is_some();
                if imported == expect_gpu && image.size().width > 0 {
                    image_set_after_frame.set(Some(renderer_for_timer.rendered_frames()));
                    window.window().request_redraw();
                }
            }
            if Instant::now() >= deadline {
                let _ = slint::quit_event_loop();
            }
        });
        window.run()?;
        assert!(completed.get(), "未通过指定桌面后端合成并导入画面");
        Ok(())
    }

    /// 注入自动 GPU 启动错误，确认软件子进程能够启动并退出。
    #[test]
    #[ignore = "需要实际窗口系统；CI 使用 Xvfb"]
    fn desktop_automatic_fallback_smoke() -> Result<(), Box<dyn std::error::Error>> {
        assert!(std::env::var_os("AOIDOS_TEST_GPU_FAILURE").is_some());
        Timer::single_shot(Duration::from_millis(500), || {
            let _ = slint::quit_event_loop();
        });
        super::run_desktop_gui_with_fallback(None)?;
        Ok(())
    }
}
