//! `aoidos-echo` 主二进制入口：
//! - 终端传入 `sub` / `models` / `--version` / `--help` 时在初始化 Slint 窗口前直通 `echo-cli`；
//! - 其余情况启动 Slint 桌面主窗口（`EchoMainWindow`）并绑定 [`echo_app::PlayerController`]。

use std::cell::{Cell, RefCell};
use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use echo_app::{LaunchMode, PlayerController, resolve_launch_mode_os};
use echo_core::{Locale, PlaybackState, SubtitleSegment, UiStrings};
use slint::winit_030::WinitWindowAccessor as _;
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, Timer, TimerMode, VecModel};

mod desktop_render;
mod glossary;
mod glossary_ui;
mod model_center;
mod playback_ui;
mod playlist;
mod playlist_ui;
mod recent_history;
mod settings;
mod tracks_ui;
mod window_chrome;

use desktop_render::DesktopRenderer;
use playlist::Playlist;
use recent_history::RecentHistory;
use settings::{
    AppSettings, ModelEntry, ModelManager, SUBTITLE_LANGUAGES, SettingsState, TRADITIONAL_CHINESE,
};

struct FullTranslationTask {
    epoch: u64,
    cancelled: Arc<echo_cli::FullTranslationCancellation>,
    result: Receiver<Result<Vec<SubtitleSegment>, String>>,
}

struct FullTranslationNotice {
    epoch: u64,
    text: String,
}

#[allow(unsafe_code, clippy::unwrap_used, clippy::expect_used)]
mod ui {
    slint::include_modules!();
}

fn main() -> ExitCode {
    match resolve_launch_mode_os(env::args_os().skip(1)) {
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
    initial_video: Option<PathBuf>,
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
    initial_video: Option<PathBuf>,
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
    window.set_cuda_plugin_supported(cfg!(all(target_os = "linux", target_arch = "x86_64")));
    let renderer = attach_desktop_renderer(&window, *retry_software)?;
    let startup_error = Rc::new(Cell::new(false));
    let startup_deadline = Instant::now() + Duration::from_secs(15);
    let controller = PlayerController::new();
    let controller = Rc::new(RefCell::new(controller));
    let playback_tick = Rc::new(PlaybackTick::default());
    let settings = Rc::new(RefCell::new(SettingsState::load()));
    let models = Rc::new(RefCell::new(ModelManager::new()));
    let full_translation_task = Rc::new(RefCell::new(None));
    let full_translation_notice = Rc::new(RefCell::new(None));
    {
        let current = settings.borrow().current.clone();
        let (asr, llm) = current.model_paths();
        controller.borrow_mut().apply_live_settings(
            asr,
            llm,
            current.source_language,
            current.target_language,
            current.vad_enabled,
        );
    }
    window.set_auto_hide_controls(settings.borrow().current.auto_hide);
    let selection = Rc::new(RefCell::new(initial_video));
    let playlist = Rc::new(RefCell::new(Playlist::load()));
    let history = Rc::new(RefCell::new(RecentHistory::load()));
    glossary_ui::bind(&window, &controller);

    apply_locale(&window, settings.borrow().current.locale);
    update_subtitle_language_settings(&window, &settings.borrow().current);
    update_recent_media(&window, &history.borrow());
    let osd = Rc::new(Timer::default());
    bind_media_selection(&window, &selection, &history, &playlist, &osd);
    playlist_ui::bind(&window, &playlist, &selection);
    let wait_for_gpu = DesktopRenderer::automatic_gpu_requested();

    bind_settings(&window, &settings, &models, &controller);
    bind_full_translation(
        &window,
        &settings,
        &controller,
        &full_translation_task,
        &full_translation_notice,
        &osd,
    );
    playback_ui::bind(&window, &controller, &osd);
    tracks_ui::bind(&window, &controller);

    {
        let controller = Rc::clone(&controller);
        let selection = Rc::clone(&selection);
        let playlist = Rc::clone(&playlist);
        let settings = Rc::clone(&settings);
        let playback_tick = Rc::clone(&playback_tick);
        let weak = window.as_weak();
        window.on_close_media(move |exit_fullscreen| {
            if let Some(window) = weak.upgrade() {
                selection.borrow_mut().take();
                let mut controller = controller.borrow_mut();
                controller.close_video();
                playback_tick.rebase_for(Instant::now(), &controller);
                let mut playlist = playlist.borrow_mut();
                playlist.clear_selection();
                playlist_ui::refresh_rows(&window, &playlist);
                window.set_has_media(false);
                window.set_is_playing(false);
                window.set_inference_degraded(false);
                window.set_inference_detail("".into());
                window.set_open_error("".into());
                window.set_open_status("".into());
                playback_ui::clear_media(&window);
                apply_locale(&window, settings.borrow().current.locale);
                if exit_fullscreen && window.window().is_fullscreen() {
                    window.window().set_fullscreen(false);
                }
                window.invoke_reveal_controls();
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
                w.invoke_reveal_controls();
            }
        });
    }

    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        let renderer = renderer.clone();
        let playback_tick = Rc::clone(&playback_tick);
        let settings = Rc::clone(&settings);
        let playlist = Rc::clone(&playlist);
        let seek = Rc::new(move |target_ms: i64| {
            {
                let mut controller = ctrl.borrow_mut();
                if controller.pts_ms() == target_ms {
                    return;
                }
                controller.seek_ms(target_ms);
            }
            if let Some(w) = weak.upgrade()
                && let Err(error) = sync_ui_frame(&ctrl, &renderer, &w, 0)
            {
                let mut playlist = playlist.borrow_mut();
                playlist.clear_selection();
                playlist_ui::refresh_rows(&w, &playlist);
                show_playback_error(&ctrl, &w, settings.borrow().current.locale, &error);
            }
            playback_tick.rebase_for(Instant::now(), &ctrl.borrow());
        });
        window.on_restart_media({
            let seek = Rc::clone(&seek);
            move || seek(0)
        });
        let target_controller = Rc::clone(&controller);
        window.on_seek_relative({
            let seek = Rc::clone(&seek);
            move |delta_ms| {
                let target = {
                    let c = target_controller.borrow();
                    let target = c.pts_ms().saturating_add(i64::from(delta_ms));
                    playback_ui::seek_target(target, c.duration_ms())
                };
                seek(target);
            }
        });
        let target_controller = Rc::clone(&controller);
        window.on_seek_to(move |fraction| {
            let duration = target_controller.borrow().duration_ms();
            if let Some(duration) = duration
                && fraction.is_finite()
            {
                let target = (f64::from(fraction.clamp(0.0, 1.0)) * duration as f64).round() as i64;
                seek(playback_ui::seek_target(target, Some(duration)));
            }
        });
    }

    // 定时器只安排刷新，播放推进使用实际经过的单调时间。
    let frame_timer = Timer::default();
    let open_error_timer = Timer::default();
    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        let renderer = renderer.clone();
        let startup_error = Rc::clone(&startup_error);
        let playback_tick = Rc::clone(&playback_tick);
        let history = Rc::clone(&history);
        let full_translation_task = Rc::clone(&full_translation_task);
        let full_translation_notice = Rc::clone(&full_translation_notice);
        let mut first_frame = None;
        let mut shown_status = None;
        let mut shown_diagnostic = String::new();
        let mut full_translation_seen_epoch = ctrl.borrow().full_translation_epoch();
        let mut timeline = playback_ui::Timeline::default();
        let mut next_playlist_check = Instant::now();
        let mut next_tracks_check = Instant::now();
        let mut next_download_refresh = Instant::now();
        frame_timer.start(TimerMode::Repeated, Duration::from_millis(33), move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().poll_finishing_live_inference();
                if wait_for_gpu
                    && !renderer.gpu_setup_seen()
                    && (renderer.rendering_setup_seen() || Instant::now() >= startup_deadline)
                {
                    startup_error.set(true);
                    let _ = slint::quit_event_loop();
                    return;
                }
                if wait_for_gpu && !renderer.gpu_setup_seen() {
                    return;
                }
                let current_full_epoch = ctrl.borrow().full_translation_epoch();
                if current_full_epoch != full_translation_seen_epoch {
                    full_translation_seen_epoch = current_full_epoch;
                    if full_translation_notice
                        .borrow()
                        .as_ref()
                        .is_some_and(|notice| notice.epoch != current_full_epoch)
                    {
                        full_translation_notice.borrow_mut().take();
                        w.set_full_translation_running(false);
                        shown_status = None;
                    }
                }
                if poll_full_translation_task(
                    &w,
                    settings.borrow().current.locale,
                    &ctrl,
                    &full_translation_task,
                    &full_translation_notice,
                    &osd,
                ) {
                    shown_status = None;
                }
                let download_result = models.borrow_mut().poll();
                if let Some(result) = download_result {
                    let model_installed = result
                        .as_ref()
                        .is_ok_and(|id| echo_models::find_model(id).is_some());
                    let locale = settings.borrow().current.locale;
                    let strings = UiStrings::for_locale(locale);
                    let message = match result {
                        Ok(id) => format!("{} · {id}", strings.settings_download_complete),
                        Err(error) => {
                            eprintln!("模型下载失败：{error}");
                            format!("{} {error}", strings.settings_download_error)
                        }
                    };
                    w.set_settings_message(message.into());
                    update_model_rows(&w, &models.borrow(), &settings.borrow().current);
                    if w.get_settings_open() {
                        update_model_summary(&w, &models.borrow(), locale);
                    }
                    if model_installed {
                        let current = settings.borrow().current.clone();
                        let (asr, llm) = current.model_paths();
                        ctrl.borrow_mut().apply_live_settings(
                            asr,
                            llm,
                            current.source_language,
                            current.target_language,
                            current.vad_enabled,
                        );
                    }
                } else if w.get_settings_open()
                    && models.borrow().download_active()
                    && Instant::now() >= next_download_refresh
                {
                    update_model_rows(&w, &models.borrow(), &settings.borrow().current);
                    next_download_refresh = Instant::now() + Duration::from_millis(250);
                }
                if w.get_playlist_open() && Instant::now() >= next_playlist_check {
                    playlist_ui::prune_missing(&w, &playlist, &selection);
                    next_playlist_check = Instant::now() + Duration::from_secs(1);
                }
                if first_frame.is_some() && ctrl.borrow().current_video().is_none() {
                    first_frame = None;
                }
                let requested = selection.borrow_mut().take();
                if let Some(path) = requested {
                    open_error_timer.stop();
                    match std::path::absolute(path) {
                        Ok(path) if path.is_file() => {
                            let path = {
                                let mut playlist = playlist.borrow_mut();
                                let path = playlist.select_path(path);
                                playlist_ui::refresh_rows(&w, &playlist);
                                path
                            };
                            let settings = settings.borrow();
                            let (asr, llm) = settings.current.model_paths();
                            {
                                let mut controller = ctrl.borrow_mut();
                                controller.apply_live_settings(
                                    asr,
                                    llm,
                                    settings.current.source_language,
                                    settings.current.target_language,
                                    settings.current.vad_enabled,
                                );
                                controller.set_glossary_path(glossary::playback_path(&path));
                            }
                            start_playback(&ctrl, &w, &path, settings.current.locale);
                            shown_status = None;
                            timeline = playback_ui::Timeline::default();
                            first_frame = Some(path);
                            playback_tick.rebase_for(Instant::now(), &ctrl.borrow());
                        }
                        _ => {
                            if first_frame.take().is_some() {
                                ctrl.borrow_mut().close_video();
                                let mut playlist = playlist.borrow_mut();
                                playlist.clear_selection();
                                playlist_ui::refresh_rows(&w, &playlist);
                                w.set_is_playing(false);
                            }
                            playlist_ui::prune_missing(&w, &playlist, &selection);
                            let message = UiStrings::for_locale(settings.borrow().current.locale)
                                .file_unavailable;
                            w.set_open_error(message.into());
                            w.set_open_status("".into());
                            if w.get_has_media() {
                                let window = w.as_weak();
                                open_error_timer.start(
                                    TimerMode::SingleShot,
                                    Duration::from_secs(5),
                                    move || {
                                        if let Some(window) = window.upgrade()
                                            && window.get_has_media()
                                        {
                                            window.set_open_error("".into());
                                        }
                                    },
                                );
                            }
                        }
                    }
                }
                if !w.get_has_media() && first_frame.is_none() {
                    return;
                }
                let (playing, preview) = {
                    let controller = ctrl.borrow();
                    (
                        controller.state() == PlaybackState::Playing,
                        controller.needs_playback_preview(),
                    )
                };
                let delta_ms = playback_tick.elapsed_ms(Instant::now(), playing && !preview);
                if preview || delta_ms > 0 || first_frame.is_some() {
                    match sync_ui_frame(&ctrl, &renderer, &w, delta_ms) {
                        Ok(true) => {
                            if let Some(path) = first_frame.take() {
                                w.set_has_media(true);
                                w.set_open_status("".into());
                                w.set_open_error("".into());
                                if w.get_settings_open() {
                                    w.set_dialog(ui::DesktopDialog::None);
                                }
                                w.invoke_reveal_controls();
                                w.set_media_title(media_name(&path));
                                let mut history = history.borrow_mut();
                                history.remember(path);
                                update_recent_media(&w, &history);
                            }
                        }
                        Ok(false)
                            if first_frame.is_some() && !ctrl.borrow().needs_playback_preview() =>
                        {
                            first_frame = None;
                            let mut playlist = playlist.borrow_mut();
                            playlist.clear_selection();
                            playlist_ui::refresh_rows(&w, &playlist);
                            show_playback_error(
                                &ctrl,
                                &w,
                                settings.borrow().current.locale,
                                "没有解码出视频帧",
                            );
                        }
                        Err(error) => {
                            first_frame = None;
                            let mut playlist = playlist.borrow_mut();
                            playlist.clear_selection();
                            playlist_ui::refresh_rows(&w, &playlist);
                            show_playback_error(
                                &ctrl,
                                &w,
                                settings.borrow().current.locale,
                                &error,
                            );
                        }
                        Ok(false) => {}
                    }
                    if preview {
                        playback_tick.rebase_for(Instant::now(), &ctrl.borrow());
                    }
                } else if !playing {
                    let mut controller = ctrl.borrow_mut();
                    controller.poll_live_subtitles();
                    playback_ui::sync_subtitles(&controller, &w);
                }
                let playback_finished = if !w.get_playback_timeline_dragging() {
                    ctrl.borrow_mut().take_playback_finished()
                } else {
                    false
                };
                if playback_finished {
                    playlist_ui::prune_missing(&w, &playlist, &selection);
                    let next_path = {
                        let playlist = playlist.borrow();
                        playlist
                            .current()
                            .and_then(|_| playlist_ui::neighbor_path(&playlist, true))
                    };
                    if let Some(path) = next_path {
                        ctrl.borrow_mut().finish_live_inference_after_playback();
                        selection.replace(Some(path));
                    }
                }
                if w.get_tracks_settings_visible() && Instant::now() >= next_tracks_check {
                    tracks_ui::refresh(&w, &ctrl.borrow());
                    next_tracks_check = Instant::now() + Duration::from_millis(350);
                }
                if w.get_has_media() {
                    let controller = ctrl.borrow();
                    timeline.refresh(&controller, &w);
                    let status = (
                        settings.borrow().current.locale,
                        controller.wants_live_subtitles()
                            && controller.recognition_audio().is_none(),
                        controller.inference_issues(),
                    );
                    if shown_status != Some(status) {
                        let strings = UiStrings::for_locale(status.0);
                        let issues = status.2;
                        let detail = [
                            status.1.then_some(strings.tracks_no_audio),
                            issues.asr.then_some(strings.status_asr_issue),
                            issues
                                .vad_unsupported
                                .then_some(strings.status_asr_vad_unsupported),
                            issues
                                .translation
                                .then_some(strings.status_translation_issue),
                            issues.cache.then_some(strings.status_subtitle_cache_issue),
                        ]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join("\n");
                        let degraded = !detail.is_empty();
                        let label = if degraded {
                            strings.status_ai_degraded
                        } else {
                            strings.status_badge
                        };
                        w.set_status_badge(label.into());
                        w.set_inference_detail(detail.into());
                        w.set_inference_degraded(degraded);
                        shown_status = Some(status);
                    }
                    let diagnostic = controller.inference_status().unwrap_or_default();
                    if diagnostic != shown_diagnostic {
                        if !diagnostic.is_empty() {
                            eprintln!("{diagnostic}");
                        }
                        shown_diagnostic = diagnostic;
                    }
                }
                if let Some(notice) = full_translation_notice.borrow().as_ref() {
                    w.set_status_badge(notice.text.clone().into());
                }
            }
        });
    }

    let result = window.run();
    frame_timer.stop();
    if let Some(task) = full_translation_task.borrow_mut().take() {
        task.cancelled.cancel();
    }
    window.set_full_translation_running(false);
    if !controller.borrow_mut().finish_inference_writes() {
        eprintln!("等待字幕缓存写入超时");
    }
    history.borrow_mut().finish_writes();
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
    window: &ui::EchoMainWindow,
    require_gpu: bool,
) -> Result<DesktopRenderer, slint::PlatformError> {
    let renderer = DesktopRenderer::default();
    // 当前编译的渲染器中，只有支持旋转的 FemtoVG 提供渲染通知。
    let can_rotate = renderer.attach(window.window());
    if !can_rotate && require_gpu {
        return Err(slint::PlatformError::Other("无法注册 GPU 渲染通知".into()));
    }
    window.set_welcome_motion_enabled(can_rotate);
    Ok(renderer)
}

fn bind_media_selection(
    window: &ui::EchoMainWindow,
    selection: &Rc<RefCell<Option<PathBuf>>>,
    history: &Rc<RefCell<RecentHistory>>,
    playlist: &Rc<RefCell<Playlist>>,
    osd: &Rc<Timer>,
) {
    let from_drop = Rc::clone(selection);
    let drop_playlist = Rc::clone(playlist);
    let weak = window.as_weak();
    window_chrome::bind(window, Rc::clone(osd), move |path| {
        if let Some(window) = weak.upgrade()
            && window.get_playlist_open()
        {
            playlist_ui::append_files(&window, &drop_playlist, &from_drop, [path]);
        } else {
            from_drop.replace(Some(path));
        }
    });

    let from_recent = Rc::clone(selection);
    let history = Rc::clone(history);
    window.on_open_recent(move |index| {
        if let Ok(index) = usize::try_from(index)
            && let Some(path) = history.borrow().paths().get(index)
        {
            from_recent.replace(Some(path.clone()));
        }
    });

    let dialog_open = Rc::new(Cell::new(false));
    let pick_files = |add_to_playlist: bool| {
        let weak = window.as_weak();
        let dialog_open = Rc::clone(&dialog_open);
        let selection = Rc::clone(selection);
        let playlist = Rc::clone(playlist);
        move || {
            let Some(window) = weak.upgrade() else { return };
            if dialog_open.replace(true) {
                return;
            }
            let locale = match window.get_locale_index() {
                1 => Locale::ZhHans,
                2 => Locale::ZhHant,
                _ => Locale::En,
            };
            let title = if add_to_playlist {
                UiStrings::for_locale(locale).playlist_add.into()
            } else {
                window.get_open_label()
            };
            let mut dialog = rfd::AsyncFileDialog::new().set_title(title.as_str());
            if let Some(parented) = window
                .window()
                .with_winit_window(|native| dialog.clone().set_parent(native))
            {
                dialog = parented;
            }
            let pending = Rc::clone(&dialog_open);
            let selection = Rc::clone(&selection);
            let playlist = Rc::clone(&playlist);
            let weak = window.as_weak();
            if let Err(error) = slint::spawn_local(async move {
                if add_to_playlist {
                    if let Some(files) = dialog.pick_files().await
                        && let Some(window) = weak.upgrade()
                    {
                        playlist_ui::append_files(
                            &window,
                            &playlist,
                            &selection,
                            files.into_iter().map(|file| file.path().to_path_buf()),
                        );
                    }
                } else if let Some(file) = dialog.pick_file().await {
                    selection.replace(Some(file.path().to_path_buf()));
                }
                pending.set(false);
            }) {
                dialog_open.set(false);
                eprintln!("无法启动文件选择器：{error}");
            }
        }
    };
    window.on_open_media(pick_files(false));
    window.on_add_playlist_files(pick_files(true));
}

fn media_name(path: &Path) -> slint::SharedString {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .as_ref()
        .into()
}

fn update_recent_media(window: &ui::EchoMainWindow, history: &RecentHistory) {
    window.set_recent_media(ModelRc::new(VecModel::from(recent_media_rows(
        history.paths(),
    ))));
}

fn recent_media_rows(paths: &[PathBuf]) -> Vec<ui::RecentMediaRow> {
    paths
        .iter()
        .map(|path| {
            let name = media_name(path);
            let same_name: Vec<_> = paths
                .iter()
                .filter(|other| *other != path && media_name(other) == name)
                .collect();
            let folder = if !same_name.is_empty()
                && let Some(directory) = path.parent()
            {
                directory
                    .ancestors()
                    .find(|prefix| same_name.iter().all(|other| other.starts_with(prefix)))
                    .and_then(|prefix| directory.strip_prefix(prefix).ok())
                    .filter(|suffix| !suffix.as_os_str().is_empty())
                    .unwrap_or(directory)
                    .to_string_lossy()
                    .as_ref()
                    .into()
            } else {
                slint::SharedString::default()
            };
            ui::RecentMediaRow {
                title: name,
                folder,
                path: path.to_string_lossy().as_ref().into(),
            }
        })
        .collect()
}

fn start_playback(
    controller: &Rc<RefCell<PlayerController>>,
    window: &ui::EchoMainWindow,
    path: &Path,
    locale: Locale,
) {
    let mut controller = controller.borrow_mut();
    controller.enable_device_audio();
    controller.enable_background_decode();
    controller.open_video(path.to_path_buf());
    window.set_has_media(false);
    window.set_open_error("".into());
    window.set_open_status(UiStrings::for_locale(locale).media_opening.into());
    let strings = UiStrings::for_locale(locale);
    window.set_media_title(strings.no_media_title.into());
    window.set_status_badge(strings.settings_ai_idle.into());
    window.set_inference_degraded(false);
    window.set_inference_detail("".into());
    playback_ui::clear_media(window);
    window.set_is_playing(controller.state() == PlaybackState::Playing);
}

fn show_playback_error(
    controller: &RefCell<PlayerController>,
    window: &ui::EchoMainWindow,
    locale: Locale,
    error: &str,
) {
    eprintln!("无法播放视频：{error}");
    let mut controller = controller.borrow_mut();
    if controller.state() == PlaybackState::Playing {
        controller.toggle_play_pause();
    }
    window.set_has_media(false);
    window.set_is_playing(false);
    window.invoke_reveal_controls();
    let strings = UiStrings::for_locale(locale);
    window.set_media_title(strings.no_media_title.into());
    window.set_open_status("".into());
    window.set_open_error(
        format!(
            "{} {error}. {}",
            strings.video_unavailable, strings.media_open_recovery
        )
        .into(),
    );
    window.set_status_badge(strings.settings_ai_idle.into());
    window.set_inference_degraded(false);
    window.set_inference_detail("".into());
    playback_ui::clear_media(window);
}

fn bind_full_translation(
    window: &ui::EchoMainWindow,
    settings: &Rc<RefCell<SettingsState>>,
    controller: &Rc<RefCell<PlayerController>>,
    task_state: &Rc<RefCell<Option<FullTranslationTask>>>,
    notice: &Rc<RefCell<Option<FullTranslationNotice>>>,
    osd: &Rc<Timer>,
) {
    let weak = window.as_weak();
    let settings = Rc::clone(settings);
    let controller = Rc::clone(controller);
    let task_state = Rc::clone(task_state);
    let notice = Rc::clone(notice);
    let osd = Rc::clone(osd);
    window.on_translate_full_video(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if task_state.borrow().is_some() {
            return;
        }
        let begin_result = controller.borrow_mut().begin_full_translation();
        let (epoch, path) = match begin_result {
            Ok(started) => started,
            Err(error) => {
                let locale = settings.borrow().current.locale;
                let message = format!(
                    "{} {error}",
                    UiStrings::for_locale(locale).status_full_translation_error
                );
                window.set_settings_message(message.clone().into());
                let current_epoch = controller.borrow().full_translation_epoch();
                *notice.borrow_mut() = Some(FullTranslationNotice {
                    epoch: current_epoch,
                    text: message.clone(),
                });
                window.set_status_badge(message.into());
                playback_ui::show_osd(
                    &window,
                    &osd,
                    "translate",
                    &UiStrings::for_locale(locale).status_full_translation_error,
                );
                return;
            }
        };
        let current = settings.borrow().current.clone();
        let (asr_model, llm_model) = current.model_paths();
        let glossary = env::var_os("AOIDOS_GLOSSARY")
            .map(PathBuf::from)
            .or_else(|| glossary::playback_path(&path));
        let options = echo_cli::FullTranslationOptions {
            input_video: path,
            source_language: current.source_language.to_owned(),
            target_language: current.target_language.to_owned(),
            asr_model,
            llm_model,
            glossary,
            vad_enabled: current.vad_enabled,
        };
        let strings = UiStrings::for_locale(current.locale);
        window.set_full_translation_running(true);
        window.set_settings_message(strings.status_full_translation_running.clone().into());
        window.set_status_badge(strings.status_full_translation_running.clone().into());
        playback_ui::show_osd(
            &window,
            &osd,
            "translate",
            &strings.status_full_translation_running,
        );
        *notice.borrow_mut() = Some(FullTranslationNotice {
            epoch,
            text: strings.status_full_translation_running.clone(),
        });

        let cancelled = Arc::new(echo_cli::FullTranslationCancellation::default());
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, receiver) = mpsc::channel();
        let spawn = std::thread::Builder::new()
            .name("echo-full-translation".into())
            .spawn(move || {
                let result = echo_cli::translate_full_video(options, &worker_cancelled);
                let _ = sender.send(result);
            });
        match spawn {
            Ok(_) => {
                *task_state.borrow_mut() = Some(FullTranslationTask {
                    epoch,
                    cancelled,
                    result: receiver,
                });
            }
            Err(error) => {
                cancelled.cancel();
                controller
                    .borrow_mut()
                    .resume_live_after_full_translation(epoch);
                let message = format!("{} {error}", strings.status_full_translation_error);
                window.set_full_translation_running(false);
                window.set_settings_message(message.clone().into());
                window.set_status_badge(message.clone().into());
                playback_ui::show_osd(&window, &osd, "translate", &message);
                *notice.borrow_mut() = Some(FullTranslationNotice {
                    epoch,
                    text: message,
                });
            }
        }
    });
}

/// UI 线程只轮询结果，不等待模型载入或全片推理。
fn poll_full_translation_task(
    window: &ui::EchoMainWindow,
    locale: Locale,
    controller: &Rc<RefCell<PlayerController>>,
    task_state: &Rc<RefCell<Option<FullTranslationTask>>>,
    notice: &Rc<RefCell<Option<FullTranslationNotice>>>,
    osd: &Timer,
) -> bool {
    let outcome = {
        let task_state = task_state.borrow();
        let Some(task) = task_state.as_ref() else {
            return false;
        };
        if controller.borrow().full_translation_epoch() != task.epoch {
            None
        } else {
            match task.result.try_recv() {
                Ok(result) => Some((task.epoch, result)),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    Some((task.epoch, Err("全片翻译任务异常退出".to_owned())))
                }
            }
        }
    };
    let Some((epoch, result)) = outcome else {
        if let Some(task) = task_state.borrow_mut().take() {
            task.cancelled.cancel();
        }
        window.set_full_translation_running(false);
        notice.borrow_mut().take();
        return true;
    };
    let Some(task) = task_state.borrow_mut().take() else {
        return false;
    };
    if controller.borrow().full_translation_epoch() != epoch {
        task.cancelled.cancel();
        window.set_full_translation_running(false);
        notice.borrow_mut().take();
        return true;
    }

    let strings = UiStrings::for_locale(locale);
    let (message, applied) = match result {
        Ok(subtitles) if !subtitles.is_empty() => {
            let applied = controller
                .borrow_mut()
                .apply_full_translation(epoch, subtitles);
            (strings.status_full_translation_applied.clone(), applied)
        }
        Ok(_) => {
            controller
                .borrow_mut()
                .resume_live_after_full_translation(epoch);
            (strings.status_full_translation_empty.clone(), false)
        }
        Err(error) => {
            controller
                .borrow_mut()
                .resume_live_after_full_translation(epoch);
            (
                format!("{} {error}", strings.status_full_translation_error),
                false,
            )
        }
    };
    if !applied && controller.borrow().full_translation_epoch() != epoch {
        notice.borrow_mut().take();
        window.set_full_translation_running(false);
        return true;
    }
    window.set_full_translation_running(false);
    window.set_settings_message(message.clone().into());
    window.set_status_badge(message.clone().into());
    playback_ui::show_osd(window, osd, "translate", &message);
    *notice.borrow_mut() = Some(FullTranslationNotice {
        epoch,
        text: message,
    });
    let controller = controller.borrow();
    playback_ui::sync_subtitles(&controller, window);
    tracks_ui::refresh(window, &controller);
    true
}

fn sync_ui_frame(
    controller: &Rc<RefCell<PlayerController>>,
    renderer: &DesktopRenderer,
    window: &ui::EchoMainWindow,
    delta_ms: i64,
) -> Result<bool, String> {
    let mut c = controller.borrow_mut();
    let image = c.step_playback_with(delta_ms, 320, 180, |cpu, frame, overlay| {
        renderer.compose(cpu, frame, overlay)
    })?;
    if let Some(error) = c.playback_error() {
        return Err(error.to_owned());
    }
    let presented = image.is_some();
    if let Some(image) = image {
        let size = image.size();
        if size.height > 0 {
            window.set_video_aspect(size.width as f32 / size.height as f32);
        }
        window.set_video_frame(image);
    }
    playback_ui::sync_position(&c, window);
    let playing = c.state() == PlaybackState::Playing;
    if playing != window.get_is_playing() {
        window.set_is_playing(playing);
        window.invoke_reveal_controls();
    }
    playback_ui::sync_subtitles(&c, window);
    Ok(presented)
}

fn bind_settings(
    window: &ui::EchoMainWindow,
    settings: &Rc<RefCell<SettingsState>>,
    models: &Rc<RefCell<ModelManager>>,
    controller: &Rc<RefCell<PlayerController>>,
) {
    {
        let weak = window.as_weak();
        let settings = Rc::clone(settings);
        let models = Rc::clone(models);
        window.on_open_settings(move || {
            if let Some(window) = weak.upgrade() {
                let (mirror_index, custom_mirror) = models.borrow().mirror_selection();
                window.set_settings_model_mirror_index(mirror_index);
                window.set_custom_model_mirror_url(custom_mirror.into());
                update_model_rows(&window, &models.borrow(), &settings.borrow().current);
                update_model_summary(&window, &models.borrow(), settings.borrow().current.locale);
                window.set_settings_message(SharedString::default());
                window.set_dialog(ui::DesktopDialog::Settings);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_dismiss_settings(move || {
            if let Some(window) = weak.upgrade()
                && window.get_settings_open()
            {
                window.set_dialog(ui::DesktopDialog::None);
            }
        });
    }
    {
        let weak = window.as_weak();
        let settings = Rc::clone(settings);
        let models = Rc::clone(models);
        let controller = Rc::clone(controller);
        window.on_select_locale(move |index| {
            if let Ok(index) = usize::try_from(index)
                && let Some(&locale) = Locale::all().get(index)
                && let Some(window) = weak.upgrade()
            {
                let mut next = settings.borrow().current.clone();
                if next.locale != locale {
                    next.locale = locale;
                    save_settings(&window, &settings, &controller, next);
                    update_model_summary(
                        &window,
                        &models.borrow(),
                        settings.borrow().current.locale,
                    );
                }
            }
        });
    }
    let select_language = |target: bool| {
        let weak = window.as_weak();
        let settings = Rc::clone(settings);
        let controller = Rc::clone(controller);
        move |index: i32| {
            if let Ok(index) = usize::try_from(index)
                && let Some((code, _)) = subtitle_language_options(target).nth(index)
                && let Some(window) = weak.upgrade()
            {
                let mut next = settings.borrow().current.clone();
                if target {
                    next.target_language = code;
                } else {
                    next.source_language = code;
                }
                save_settings(&window, &settings, &controller, next);
            }
        }
    };
    window.on_select_source_language(select_language(false));
    window.on_select_target_language(select_language(true));

    {
        let weak = window.as_weak();
        let settings = Rc::clone(settings);
        let controller = Rc::clone(controller);
        window.on_toggle_vad(move || {
            if let Some(window) = weak.upgrade() {
                let mut next = settings.borrow().current.clone();
                next.vad_enabled = !next.vad_enabled;
                save_settings(&window, &settings, &controller, next);
            }
        });
    }

    {
        let weak = window.as_weak();
        let settings = Rc::clone(settings);
        let controller = Rc::clone(controller);
        window.on_toggle_auto_hide(move || {
            if let Some(window) = weak.upgrade() {
                let mut next = settings.borrow().current.clone();
                next.auto_hide = !next.auto_hide;
                save_settings(&window, &settings, &controller, next);
                window.invoke_reveal_controls();
            }
        });
    }
    {
        let weak = window.as_weak();
        let models = Rc::clone(models);
        let settings = Rc::clone(settings);
        window.on_download_model(move |id| {
            if let Some(window) = weak.upgrade() {
                let strings = UiStrings::for_locale(settings.borrow().current.locale);
                if !models.borrow().mirror_configured(
                    window.get_settings_model_mirror_index(),
                    &window.get_custom_model_mirror_url(),
                ) {
                    window.set_settings_message(strings.settings_custom_mirror_prompt.into());
                    return;
                }
                let message = match models.borrow_mut().start_download(&id) {
                    Ok(()) => format!("{} · {id}", strings.settings_downloading),
                    Err(error) => {
                        eprintln!("启动模型下载失败：{error}");
                        format!("{} {error}", strings.settings_download_error)
                    }
                };
                window.set_settings_message(message.into());
                update_model_rows(&window, &models.borrow(), &settings.borrow().current);
            }
        });
    }
    {
        let weak = window.as_weak();
        let models = Rc::clone(models);
        window.on_install_cuda_plugin(move || {
            if let Some(window) = weak.upgrade() {
                let message = match models.borrow_mut().start_cuda_install() {
                    Ok(()) => "正在下载并校验 CUDA 插件".to_owned(),
                    Err(error) => error,
                };
                window.set_settings_message(message.into());
            }
        });
    }
    for pause in [true, false] {
        let weak = window.as_weak();
        let models = Rc::clone(models);
        let settings = Rc::clone(settings);
        let callback = move |id: SharedString| {
            if let Some(window) = weak.upgrade() {
                if pause {
                    models.borrow_mut().pause();
                } else {
                    if !models.borrow().mirror_configured(
                        window.get_settings_model_mirror_index(),
                        &window.get_custom_model_mirror_url(),
                    ) {
                        let strings = UiStrings::for_locale(settings.borrow().current.locale);
                        window.set_settings_message(strings.settings_custom_mirror_prompt.into());
                        return;
                    }
                    models.borrow_mut().resume();
                }
                window.set_settings_message(
                    if pause {
                        "模型下载已暂停，已下载部分可续传"
                    } else {
                        "正在从已有进度继续下载"
                    }
                    .into(),
                );
                update_model_rows(&window, &models.borrow(), &settings.borrow().current);
                if pause {
                    update_model_summary(
                        &window,
                        &models.borrow(),
                        settings.borrow().current.locale,
                    );
                }
            }
            let _ = id;
        };
        if pause {
            window.on_pause_model(callback);
        } else {
            window.on_resume_model(callback);
        }
    }
    {
        let weak = window.as_weak();
        let models = Rc::clone(models);
        let settings = Rc::clone(settings);
        window.on_change_model_mirror(move |index, url| {
            if let Some(window) = weak.upgrade() {
                if index == 3 && url.is_empty() {
                    let strings = UiStrings::for_locale(settings.borrow().current.locale);
                    window.set_settings_message(strings.settings_custom_mirror_prompt.into());
                    return;
                }
                match models
                    .borrow_mut()
                    .set_mirror_selection(index, url.as_str())
                {
                    Ok(()) => window.set_settings_message("模型镜像源已更新".into()),
                    Err(error) => window.set_settings_message(error.into()),
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let models = Rc::clone(models);
        let settings = Rc::clone(settings);
        window.on_cleanup_model_cache(move || {
            if let Some(window) = weak.upgrade() {
                match models.borrow().clean_partials() {
                    Ok(bytes) => window.set_settings_message(
                        format!(
                            "已清理临时下载文件，释放 {:.1} MiB",
                            bytes as f64 / 1_048_576.0
                        )
                        .into(),
                    ),
                    Err(error) => window.set_settings_message(format!("清理失败：{error}").into()),
                }
                update_model_summary(&window, &models.borrow(), settings.borrow().current.locale);
            }
        });
    }
    {
        let weak = window.as_weak();
        let models = Rc::clone(models);
        let settings = Rc::clone(settings);
        let controller = Rc::clone(controller);
        window.on_select_model(move |id| {
            if let Some(window) = weak.upgrade() {
                let mut next = settings.borrow().current.clone();
                match models.borrow().select(&mut next, &id) {
                    Ok(()) => {
                        save_settings(&window, &settings, &controller, next);
                    }
                    Err(error) => {
                        eprintln!("选择模型失败：{error}");
                        let strings = UiStrings::for_locale(next.locale);
                        window.set_settings_message(strings.settings_model_error.into());
                    }
                }
                update_model_rows(&window, &models.borrow(), &settings.borrow().current);
            }
        });
    }
    {
        let weak = window.as_weak();
        let models = Rc::clone(models);
        let settings = Rc::clone(settings);
        let controller = Rc::clone(controller);
        window.on_reset_model(move |asr| {
            if let Some(window) = weak.upgrade() {
                let mut next = settings.borrow().current.clone();
                if asr {
                    next.asr_model = None;
                } else {
                    next.llm_model = None;
                }
                save_settings(&window, &settings, &controller, next);
                update_model_rows(&window, &models.borrow(), &settings.borrow().current);
            }
        });
    }
}

fn update_model_summary(window: &ui::EchoMainWindow, models: &ModelManager, locale: Locale) {
    let summary = models.center_summary(locale);
    let cuda_status = if summary.cuda_plugin_available {
        match locale {
            Locale::En => "CUDA translation backend installed",
            Locale::ZhHans => "已安装 CUDA 翻译后端",
            Locale::ZhHant => "已安裝 CUDA 翻譯後端",
        }
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        match locale {
            Locale::En => "Optional CUDA translation backend not installed",
            Locale::ZhHans => "可选 CUDA 翻译后端尚未安装",
            Locale::ZhHant => "可選 CUDA 翻譯後端尚未安裝",
        }
    } else {
        match locale {
            Locale::En => "CUDA plugin unavailable on this platform",
            Locale::ZhHans => "此平台无 CUDA 插件包",
            Locale::ZhHant => "此平台沒有 CUDA 外掛套件",
        }
    };
    window.set_settings_summary(ui::SettingsSummary {
        hardware: summary.hardware.into(),
        backend: format!("{} · {cuda_status}", summary.backend).into(),
        tier: summary.recommendation_tier.into(),
        asr_model: summary.asr_recommendation.into(),
        translation_model: summary.translation_recommendation.into(),
        cache: format!("{:.1} MiB", summary.cache_bytes as f64 / 1_048_576.0).into(),
        partial_downloads: format!(
            "{:.1} MiB",
            summary.partial_download_bytes as f64 / 1_048_576.0
        )
        .into(),
    });
}

fn save_settings(
    window: &ui::EchoMainWindow,
    settings: &RefCell<SettingsState>,
    controller: &RefCell<PlayerController>,
    next: AppSettings,
) {
    let mut settings = settings.borrow_mut();
    let result = settings.update(next);
    window.set_auto_hide_controls(settings.current.auto_hide);
    apply_locale(window, settings.current.locale);
    update_subtitle_language_settings(window, &settings.current);
    let current = settings.current.clone();
    let (asr, llm) = current.model_paths();
    controller.borrow_mut().apply_live_settings(
        asr,
        llm,
        current.source_language,
        current.target_language,
        current.vad_enabled,
    );
    let message = match result {
        Ok(()) => String::new(),
        Err(error) => {
            eprintln!("保存设置失败：{error}");
            UiStrings::for_locale(settings.current.locale).settings_saved_error
        }
    };
    window.set_settings_preference_error(message.into());
}

fn subtitle_language_options(target: bool) -> impl Iterator<Item = (&'static str, &'static str)> {
    (!target)
        .then_some(("auto", ""))
        .into_iter()
        .chain(SUBTITLE_LANGUAGES.iter().copied())
        .chain(target.then_some(TRADITIONAL_CHINESE))
}

fn update_subtitle_language_settings(window: &ui::EchoMainWindow, settings: &AppSettings) {
    let strings = UiStrings::for_locale(settings.locale);
    let options = |target| {
        let names: Vec<slint::SharedString> = subtitle_language_options(target)
            .map(|(code, name)| match (target, code) {
                (false, "auto") => strings.settings_detect_language.as_str().into(),
                (true, "zh") => "简体中文".into(),
                _ => name.into(),
            })
            .collect();
        ModelRc::new(VecModel::from(names))
    };
    let index = |target, selected| {
        subtitle_language_options(target)
            .position(|(code, _)| code == selected)
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or_default()
    };
    window.set_source_languages(options(false));
    window.set_target_languages(options(true));
    window.set_source_language_index(index(false, settings.source_language));
    window.set_target_language_index(index(true, settings.target_language));
    window.set_vad_enabled(settings.vad_enabled);
}

fn update_model_rows(window: &ui::EchoMainWindow, models: &ModelManager, settings: &AppSettings) {
    let (asr, llm): (Vec<_>, Vec<_>) = models
        .rows(settings)
        .into_iter()
        .partition(|entry| entry.asr);
    let model = |entries: Vec<ModelEntry>| -> Vec<_> {
        entries
            .into_iter()
            .map(|entry| {
                // 清单备注的首段为许可名称，后续中文介绍保留在命令行清单。
                let license = entry
                    .details
                    .split_once(" · ")
                    .map_or(entry.details.as_str(), |(license, _)| license);
                let details = match entry.size_bytes {
                    0 => license.to_owned(),
                    bytes => format!("{license} · {:.0} MiB", bytes as f64 / 1_048_576.0),
                };
                ui::SettingsModelRow {
                    id: entry.id.into(),
                    title: entry.title.into(),
                    details: details.into(),
                    installed: entry.installed,
                    selected: entry.selected,
                    downloading: entry.downloading,
                    available: entry.available,
                    progress: (entry.received_bytes.min(entry.total_bytes) as f64
                        / entry.total_bytes.max(1) as f64) as f32,
                    download_speed: if entry.speed_bytes_per_second == 0 {
                        SharedString::default()
                    } else {
                        format!(
                            "{:.1} MiB/s",
                            entry.speed_bytes_per_second as f64 / 1_048_576.0
                        )
                        .into()
                    },
                    paused: entry.paused,
                }
            })
            .collect()
    };
    sync_model_rows(window.get_settings_asr_models(), model(asr), |rows| {
        window.set_settings_asr_models(rows);
    });
    sync_model_rows(window.get_settings_llm_models(), model(llm), |rows| {
        window.set_settings_llm_models(rows);
    });
}

fn sync_model_rows(
    current: ModelRc<ui::SettingsModelRow>,
    rows: Vec<ui::SettingsModelRow>,
    replace: impl FnOnce(ModelRc<ui::SettingsModelRow>),
) {
    if current.row_count() != rows.len() {
        replace(ModelRc::new(VecModel::from(rows)));
        return;
    }
    // 下载进度只更新所在行，保留抽屉中已有的列表项和键盘焦点。
    for (index, row) in rows.into_iter().enumerate() {
        if current.row_data(index).as_ref() != Some(&row) {
            current.set_row_data(index, row);
        }
    }
}

fn apply_locale(window: &ui::EchoMainWindow, locale: Locale) {
    let s = UiStrings::for_locale(locale);
    playlist_ui::set_labels(window, &s);
    glossary_ui::set_labels(window, &s);
    tracks_ui::set_labels(window, &s);
    window.set_no_media_label(s.no_media_title.as_str().into());
    window.set_skip_to_start_label(s.playlist_skip_to_start.as_str().into());
    playback_ui::apply_labels(window, &s);
    if !window.get_has_media() {
        window.set_media_title(s.no_media_title.into());
    }
    let status = if !window.get_has_media() {
        s.settings_ai_idle
    } else if window.get_inference_degraded() {
        s.status_ai_degraded
    } else {
        s.status_badge
    };
    window.set_status_badge(status.into());
    window.set_open_shortcut(window_chrome::open_shortcut_label().into());
    window.set_welcome_title(s.welcome_title.into());
    if !window.get_open_status().is_empty() {
        window.set_open_status(s.media_opening.into());
    }
    window.set_open_label(s.open_label.into());
    window.set_fullscreen_label(s.btn_fullscreen.into());
    window.set_change_rate_label(s.btn_change_rate.into());
    window.set_minimize_label(s.btn_window_minimize.into());
    window.set_maximize_label(s.btn_window_maximize.into());
    window.set_close_label(s.btn_window_close.into());
    window.set_back_label(s.btn_back_to_welcome.into());
    window.set_drop_label(s.drop_label.into());
    window.set_recent_label(s.recent_label.into());
    window.set_state_playing_label(s.state_playing.into());
    window.set_state_paused_label(s.state_paused.into());
    window.set_play_label(s.btn_play.into());
    window.set_pause_label(s.btn_pause.into());
    window.set_seek_back_label(s.btn_seek_back.into());
    window.set_seek_forward_label(s.btn_seek_forward.into());
    window.set_sound_label(s.btn_sound.into());
    window.set_muted_label(s.btn_muted.into());
    window.set_full_translation_label(s.btn_full_translate.into());
    window.set_full_translation_running_label(s.status_full_translation_running.into());
    window.set_locale_index(match locale {
        Locale::En => 0,
        Locale::ZhHans => 1,
        Locale::ZhHant => 2,
    });
    let model_hint = if [
        "AOIDOS_ASR_MODEL",
        "AOIDOS_LLM_MODEL",
        "AOIDOS_ASR_SOURCE_LANGUAGE",
        "AOIDOS_TARGET_LANGUAGE",
        "AOIDOS_ASR_VAD_MODE",
    ]
    .iter()
    .any(|name| env::var_os(name).is_some())
    {
        format!("{} {}", s.settings_next_video, s.settings_model_override)
    } else {
        s.settings_next_video
    };
    window.set_settings_labels(ui::SettingsLabels {
        title: s.settings_title.into(),
        glossary: s.glossary_title.into(),
        general: s.settings_general.into(),
        offline_ai: s.settings_offline_ai.into(),
        subtitle_languages: s.settings_subtitle_languages.into(),
        source_language: s.settings_source_language.into(),
        target_language: s.settings_target_language.into(),
        vad: s.settings_vad.into(),
        vad_hint: s.settings_vad_hint.into(),
        enabled: s.settings_enabled.into(),
        disabled: s.settings_disabled.into(),
        auto_hide: s.settings_auto_hide.into(),
        language: s.settings_language.into(),
        close: s.settings_close.into(),
        asr: s.settings_asr.into(),
        translation: s.settings_translation.into(),
        download: s.settings_download.into(),
        downloading: s.settings_downloading.into(),
        paused_download: s.settings_paused_download.into(),
        pause_download: s.settings_pause_download.into(),
        resume_download: s.settings_resume_download.into(),
        custom_mirror: s.settings_custom_mirror.into(),
        clean_downloads: s.settings_clean_downloads.into(),
        cuda_plugin: s.settings_cuda_plugin.into(),
        cuda_plugin_hint: s.settings_cuda_plugin_hint.into(),
        use_model: s.settings_use_model.into(),
        selected: s.settings_selected.into(),
        automatic: s.settings_automatic.into(),
        next_video: model_hint.into(),
        unavailable: s.settings_unavailable.into(),
        model_setup: s.settings_model_setup.into(),
        model_details: s.settings_model_details.into(),
        model_details_close: s.settings_model_details_close.into(),
        summary_device: s.settings_summary_device.into(),
        summary_recommendation: s.settings_summary_recommendation.into(),
        summary_storage: s.settings_summary_storage.into(),
        summary_hardware: s.settings_summary_hardware.into(),
        summary_backend: s.settings_summary_backend.into(),
        summary_tier: s.settings_summary_tier.into(),
        summary_asr_model: s.settings_summary_asr_model.into(),
        summary_translation_model: s.settings_summary_translation_model.into(),
        summary_cache: s.settings_summary_cache.into(),
        summary_partial_downloads: s.settings_summary_partial_downloads.into(),
    });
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
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{
        ComponentHandle as _, LogicalPosition, LogicalSize, ModelRc, Timer, TimerMode, VecModel,
    };

    use super::{DesktopRenderer, PlayerController, attach_desktop_renderer, sync_ui_frame, ui};
    use std::cell::RefCell;

    /// 在最小窗口中经过欢迎页的真实命中区触发选片与最近播放。
    #[test]
    #[ignore = "需要实际窗口系统；CI 使用 Xvfb"]
    fn desktop_welcome_smoke() -> Result<(), Box<dyn std::error::Error>> {
        DesktopRenderer::select_backend()?;
        let window = ui::EchoMainWindow::new()?;
        let paths = [
            PathBuf::from("/library/cuts/render/scene.mkv"),
            PathBuf::from("/library/dailies/render/scene.mkv"),
        ];
        let rows = super::recent_media_rows(&paths);
        assert_eq!(rows[0].folder.as_str(), "cuts/render");
        assert_eq!(rows[1].folder.as_str(), "dailies/render");
        for (row, path) in rows.iter().zip(&paths) {
            assert_eq!(row.title.as_str(), "scene.mkv");
            assert_eq!(row.path.as_str(), path.to_string_lossy());
        }
        window.set_recent_media(ModelRc::new(VecModel::from(rows)));
        let opened = Rc::new(Cell::new(0));
        let open_count = Rc::clone(&opened);
        window.on_open_media(move || open_count.set(open_count.get() + 1));
        let recent = Rc::new(RefCell::new(Vec::new()));
        let recent_clicks = Rc::clone(&recent);
        window.on_open_recent(move |index| recent_clicks.borrow_mut().push(index));

        let theme = window.global::<ui::EchoTheme>();
        let size = LogicalSize::new(theme.get_window_min_width(), theme.get_window_min_height());
        window.window().set_size(size);
        let weak = window.as_weak();
        Timer::single_shot(Duration::from_millis(350), move || {
            if let Some(window) = weak.upgrade() {
                // 最小窗口内依次点击欢迎卡片的选片按钮和两列最近视频。
                for position in [
                    LogicalPosition::new(110.0, 250.0),
                    LogicalPosition::new(100.0, 410.0),
                    LogicalPosition::new(520.0, 410.0),
                ] {
                    let button = PointerEventButton::Left;
                    window
                        .window()
                        .dispatch_event(WindowEvent::PointerPressed { position, button });
                    window
                        .window()
                        .dispatch_event(WindowEvent::PointerReleased { position, button });
                }
            }
            let _ = slint::quit_event_loop();
        });
        window.run()?;
        assert!(!window.get_has_media(), "打开前应保留欢迎页");
        assert_eq!(opened.get(), 1, "欢迎页选片按钮应触发一次打开操作");
        assert_eq!(*recent.borrow(), [0, 1], "两列最近视频应保持正确的索引");
        Ok(())
    }

    /// 在真实窗口绘制回调中验证 wgpu 纹理导入和软件图像回退。
    #[test]
    #[ignore = "需要实际窗口系统；CI 使用 Xvfb 和 Mesa"]
    fn desktop_slint_smoke() -> Result<(), Box<dyn std::error::Error>> {
        let expect_gpu = std::env::var_os("SLINT_BACKEND").is_none();
        DesktopRenderer::select_backend()?;
        let window = ui::EchoMainWindow::new()?;
        let renderer = attach_desktop_renderer(&window, expect_gpu)?;
        let controller = Rc::new(RefCell::new(PlayerController::new()));
        window.set_is_playing(true);
        window.set_has_media(true);
        super::apply_locale(&window, super::Locale::En);
        window.set_timeline_ranges(ModelRc::new(VecModel::from(vec![
            ui::TimelineRange {
                start: 0.05,
                end: 0.25,
                kind: 0,
            },
            ui::TimelineRange {
                start: 0.30,
                end: 0.55,
                kind: 1,
            },
            ui::TimelineRange {
                start: 0.65,
                end: 0.90,
                kind: 2,
            },
        ])));
        let theme = window.global::<ui::EchoTheme>();
        let progress_colors = [
            theme.get_subtitle_cache_color(),
            theme.get_subtitle_recognition_color(),
            theme.get_subtitle_translation_color(),
        ];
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
                    // 三个独立区段应在字幕轨的同一行出现，而不是只画出图例色标。
                    let has_progress_track = (height * 3 / 4..height).any(|y| {
                        [width / 6, width * 2 / 5, width * 3 / 4]
                            .into_iter()
                            .zip(progress_colors)
                            .all(|(x, color)| {
                                let i = (y * width + x) * 4;
                                let expected = [color.red(), color.green(), color.blue()];
                                snapshot.as_bytes()[i..i + 3]
                                    .iter()
                                    .zip(expected)
                                    .all(|(&actual, channel)| actual.abs_diff(channel) <= 3)
                            })
                    });
                    if pixel[0] > 20 && pixel[1] > 30 && pixel[2] > 50 && has_progress_track {
                        completed_for_timer.set(true);
                        let _ = slint::quit_event_loop();
                    }
                }
            } else if !expect_gpu || renderer_for_timer.gpu_setup_seen() {
                let _ = sync_ui_frame(&controller, &renderer_for_timer, &window, 0);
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
        assert!(
            completed.get(),
            "未通过指定桌面后端呈现合成画面和字幕进度轨"
        );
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
