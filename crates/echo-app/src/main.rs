//! `aoidos-echo` 主二进制入口：
//! - 终端传入 `sub` / `models` / `--version` / `--help` 时在初始化 Slint 窗口前直通 `echo-cli`；
//! - 其余情况启动 Slint 桌面主窗口（`EchoMainWindow`）并绑定 [`echo_app::PlayerController`]。

use std::cell::RefCell;
use std::env;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use echo_app::{LaunchMode, PlayerController, resolve_launch_mode};
use echo_core::{Locale, PlaybackState, UiStrings};
use slint::{ComponentHandle as _, Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};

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
        Ok(LaunchMode::DesktopGui { initial_video }) => match run_desktop_gui(initial_video) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("启动桌面界面失败：{err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}

fn run_desktop_gui(initial_video: Option<std::path::PathBuf>) -> Result<(), slint::PlatformError> {
    // 安装进程级崩溃日志处理器，记录原生图形/媒体崩溃上下文
    let crash_dir = aoidos_platform::dirs::cache_dir("aoidos-echo")
        .map(|root| root.join("crash-logs"))
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_default();
    if let Err(err) = aoidos_platform::crash::install_crash_handler(&crash_dir, "aoidos-echo") {
        eprintln!("警告：安装原生崩溃日志处理器失败（{err}），继续启动。");
    }

    let window = ui::EchoMainWindow::new()?;
    let controller = Rc::new(RefCell::new(PlayerController::new()));
    let rate_idx = Rc::new(RefCell::new(1_usize));
    // 默认锚定英文（en）；可通过右上角语言胶囊实时切换 EN / 中文
    let locale = Rc::new(RefCell::new(Locale::En));
    let has_media = initial_video.is_some();

    apply_locale(&window, *locale.borrow(), has_media);

    if let Some(video) = initial_video {
        let title = video
            .file_name()
            .and_then(|s| s.to_str())
            .map_or_else(|| video.display().to_string(), str::to_owned);
        controller.borrow_mut().open_video(video);
        window.set_media_title(title.into());
        window.set_is_playing(true);
    } else {
        controller.borrow_mut().load_demo_subtitles();
    }

    // 首帧同步刷新画面与字幕
    sync_ui_frame(&controller, &window, 0);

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
        window.on_toggle_play(move || {
            let mut c = ctrl.borrow_mut();
            c.toggle_play_pause();
            if let Some(w) = weak.upgrade() {
                w.set_is_playing(c.state() == PlaybackState::Playing);
            }
        });
    }

    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        window.on_seek_relative(move |delta_ms| {
            {
                let mut c = ctrl.borrow_mut();
                let next = c.pts_ms().saturating_add(i64::from(delta_ms)).max(0);
                let _ = c.seek_ms(next);
            }
            if let Some(w) = weak.upgrade() {
                sync_ui_frame(&ctrl, &w, 0);
            }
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

    // 30fps 桌面播放驱动定时器：推进音频主时钟、合成视频帧并刷新双语字幕叠层
    let frame_timer = Timer::default();
    {
        let ctrl = Rc::clone(&controller);
        let weak = window.as_weak();
        frame_timer.start(TimerMode::Repeated, Duration::from_millis(33), move || {
            if let Some(w) = weak.upgrade() {
                let playing = ctrl.borrow().state() == PlaybackState::Playing;
                if playing {
                    sync_ui_frame(&ctrl, &w, 33);
                } else {
                    let mut controller = ctrl.borrow_mut();
                    controller.poll_live_subtitles();
                    sync_ui_subtitles(&controller, &w);
                }
            }
        });
    }

    window.run()
}

fn sync_ui_frame(
    controller: &Rc<RefCell<PlayerController>>,
    window: &ui::EchoMainWindow,
    delta_ms: i64,
) {
    let mut c = controller.borrow_mut();
    if let Ok(Some(composed)) = c.step_playback(delta_ms, 320, 180) {
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &composed.rgba,
            composed.width,
            composed.height,
        );
        window.set_video_frame(Image::from_rgba8(buffer));
    }
    window.set_current_time_label(format_hms(c.pts_ms()).into());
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
