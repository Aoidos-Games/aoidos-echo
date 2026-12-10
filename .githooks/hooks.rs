//! 按安装后的文件名执行 Git 提交或推送检查。

use std::env;
use std::path::Path;
use std::process::{self, Command, Stdio};

fn main() {
    match run() {
        Ok(status) => process::exit(status),
        Err(error) => {
            eprintln!("Git 钩子：{error}");
            process::exit(1);
        }
    }
}

fn run() -> Result<i32, String> {
    let executable = env::args_os().next();
    match executable
        .as_deref()
        .map(Path::new)
        .and_then(Path::file_stem)
        .and_then(|stem| stem.to_str())
    {
        Some("pre-commit") => pre_commit(),
        Some("pre-push") => pre_push(),
        _ => Err("无法识别 Git 钩子名称。".into()),
    }
}

fn pre_commit() -> Result<i32, String> {
    let output = Command::new("git")
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("读取 Git HEAD 失败：{error}"))?;
    match output.status.code() {
        Some(0) if output.stdout.trim_ascii_end() == b"refs/heads/main" => {
            Err("main 禁止直接提交，请切换到工作分支后重试。".into())
        }
        // --quiet 在 HEAD 分离时返回 1，允许在分离状态下提交。
        Some(0 | 1) => Ok(0),
        _ => Err(format!("读取 Git HEAD 失败（{}）", output.status)),
    }
}

fn pre_push() -> Result<i32, String> {
    let mut command = Command::new("cargo");
    command.args(["format", "--check"]);
    if let Ok(root) = env::current_dir() {
        let cache = root.join(".toolchain");
        if cache.join("cargo").is_dir() && env::var_os("CARGO_HOME").is_none() {
            command.env("CARGO_HOME", cache.join("cargo"));
        }
        if cache.join("rustup").is_dir() && env::var_os("RUSTUP_HOME").is_none() {
            command.env("RUSTUP_HOME", cache.join("rustup"));
        }
    }
    command
        .status()
        .map(|status| status.code().unwrap_or(1))
        .map_err(|error| format!("启动 cargo format --check 失败：{error}"))
}
