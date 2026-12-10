//! `aoidos-echo` 主二进制入口：
//! - 终端传入 `sub` / `--version` / `--help` 时在初始化 GUI 前直通 `echo-cli`；
//! - 其余情况初始化 [`echo_app::PlayerController`] 并启动桌面播放界面。

use std::env;
use std::process::ExitCode;

use echo_app::{LaunchMode, PlayerController, resolve_launch_mode};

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
            let mut player = PlayerController::new();
            if let Some(video) = initial_video {
                player.open_video(video);
            }
            let workers = PlayerController::worker_binaries();
            println!(
                "aoidos-echo {} 桌面组合根已就绪（state={:?}, workers={:?}）",
                env!("CARGO_PKG_VERSION"),
                player.state(),
                workers
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}
