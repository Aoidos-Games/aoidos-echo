//! 用子进程提供独立环境和字幕缓存，避免并发测试修改进程全局变量。

use std::path::{Path, PathBuf};
use std::process::Command;

const ROOT: &str = "AOIDOS_ECHO_TEST_DIRECTORY";

pub(super) fn directory() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os(ROOT)?);
    assert!(
        root.is_absolute()
            && aoidos_platform::dirs::cache_dir("aoidos-echo")
                .is_some_and(|path| path.starts_with(&root)),
        "字幕缓存必须位于本次测试目录"
    );
    Some(root)
}

pub(super) fn run(
    name: &str,
    root: &Path,
    configure: impl FnOnce(&mut Command),
) -> std::io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .env(ROOT, root)
        .env("LOCALAPPDATA", root)
        .env("APPDATA", root)
        .env("HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_DATA_HOME", root);
    configure(&mut command);
    let output = command.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    eprint!("{stderr}");
    assert!(
        output.status.success(),
        "{name} 子进程失败：{}\n{stdout}",
        output.status
    );
    assert!(
        stdout.contains("test result: ok. 1 passed;"),
        "{name} 未执行：{stdout}"
    );
    Ok(())
}
