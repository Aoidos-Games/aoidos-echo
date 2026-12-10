//! `aoidos-echo-cli`：极薄独立无头 CLI 入口（零 Slint / wgpu / 窗口系统依赖）。

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    match echo_cli::parse_args(env::args().skip(1)).and_then(echo_cli::execute) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}
