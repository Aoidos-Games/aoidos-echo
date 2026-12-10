//! `aoidos-echo` 主二进制入口：
//! - 终端传入 `sub` / `models` / `--version` / `--help` 时在初始化 Slint 窗口前直通 `echo-cli`；
//! - 其余情况启动 Slint 桌面主窗口（`EchoMainWindow`）并绑定 [`echo_app::PlayerController`]。

use std::cell::RefCell;
use std::env;
use std::process::ExitCode;
use std::rc::Rc;

use echo_app::{LaunchMode, PlayerController, resolve_launch_mode};
use echo_core::PlaybackState;
use slint::ComponentHandle as _;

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
    let pts_ms = Rc::new(RefCell::new(0_i64));
    let muted = Rc::new(RefCell::new(false));

    if let Some(video) = initial_video {
        let title = video.display().to_string();
        controller.borrow_mut().open_video(video);
        window.set_media_title(title.into());
        window.set_is_playing(true);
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
        let pts = Rc::clone(&pts_ms);
        let weak = window.as_weak();
        window.on_seek_relative(move |delta_ms| {
            let next = {
                let mut cur = pts.borrow_mut();
                *cur = cur.saturating_add(i64::from(delta_ms)).max(0);
                *cur
            };
            let _ = ctrl.borrow_mut().seek_ms(next);
            if let Some(w) = weak.upgrade() {
                w.set_current_time_label(format_hms(next).into());
            }
        });
    }

    {
        let idx_cell = Rc::clone(&rate_idx);
        let weak = window.as_weak();
        window.on_cycle_rate(move || {
            let rate = {
                let mut idx = idx_cell.borrow_mut();
                *idx = (*idx + 1) % RATE_PRESETS.len();
                RATE_PRESETS[*idx]
            };
            if let Some(w) = weak.upgrade() {
                w.set_rate_label(format!("{rate:.2}x").into());
            }
        });
    }

    {
        let muted_cell = Rc::clone(&muted);
        let weak = window.as_weak();
        window.on_toggle_mute(move || {
            let next = {
                let mut m = muted_cell.borrow_mut();
                *m = !*m;
                *m
            };
            if let Some(w) = weak.upgrade() {
                w.set_is_muted(next);
            }
        });
    }

    window.run()
}

fn format_hms(ms: i64) -> String {
    let total_secs = ms.max(0) / 1_000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3_600;
    format!("{hours:02}:{mins:02}:{secs:02}")
}
