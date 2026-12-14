//! 通过已安装的原生 SDK 启动开发构建。

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

use aoidos_media::SdkTarget;
use aoidos_xtask::paths::Project;
use aoidos_xtask::{Result, command};

pub(crate) fn run(project: &Project, args: impl Iterator<Item = OsString>) -> Result {
    let mut args = args.peekable();
    args.next_if(|arg| arg == "--");
    // macOS 系统 Shell 包装脚本会清除 DYLD_*，直接使用启动 xtask 的 Cargo。
    let mut cargo = project.command(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo
        .current_dir(env::current_dir()?)
        .args(["run", "--locked", "--package", "echo-app"]);

    let first = args.peek().and_then(|arg| arg.to_str());
    let mut native_desktop = false;
    match first {
        Some(arg) if arg == "models" || arg.starts_with('-') => {}
        first => {
            let sdk = DesktopSdk::locate(project);
            match (first, sdk) {
                (_, Ok(sdk)) => {
                    native_desktop = first != Some("sub");
                    let search_paths = env::var_os(sdk.loader_path).unwrap_or_default();
                    let paths = std::iter::once(sdk.runtime).chain(env::split_paths(&search_paths));
                    cargo
                        .args(["--features", "native-media"])
                        .env("AOIDOS_SDK_DIR", sdk.root)
                        .env("AOIDOS_SDK_MEDIA_LIB_DIR", sdk.link)
                        .env(sdk.loader_path, env::join_paths(paths)?);
                }
                // 外挂 SRT 批处理可以单独使用翻译 Worker。
                (Some("sub"), Err(_)) => {}
                (_, Err(error)) => return Err(error),
            }
        }
    }

    command::run(cargo.arg("--").args(args)).map_err(|error| {
        if native_desktop {
            format!(
                "桌面播放器启动失败：{error}。如动态库无法加载，请确认媒体 SDK 完整，或重新运行 cargo xtask fetch-sdk --package media。"
            )
            .into()
        } else {
            error
        }
    })
}

struct DesktopSdk {
    root: PathBuf,
    link: PathBuf,
    runtime: PathBuf,
    loader_path: &'static str,
}

impl DesktopSdk {
    fn locate(project: &Project) -> Result<Self> {
        let target = SdkTarget::current().ok_or("当前平台没有受支持的原生媒体 SDK")?;
        let root = env::var_os("AOIDOS_SDK_DIR").map_or_else(
            || Ok(project.root().join(".toolchain/sdk").join(target.as_str())),
            std::path::absolute,
        )?;
        let media = root.join(format!("aoidos-sdk-media-{}", target.as_str()));
        // 旧版组合包目录同名，但媒体时间原点不同，不能写入新版缓存。
        if env::var_os("AOIDOS_SDK_DIR").is_none()
            && env::var_os("AOIDOS_SDK_MEDIA_LIB_DIR").is_none()
            && !crate::fetch_sdk::matches_lock(&media)
        {
            return Err(
                "托管媒体 SDK 缺失或已过期，请运行 cargo xtask fetch-sdk --package media".into(),
            );
        }
        let link = env::var_os("AOIDOS_SDK_MEDIA_LIB_DIR")
            .map_or_else(|| Ok(media.join("lib")), std::path::absolute)?;
        let (runtime, loader_path, link_files, runtime_files) = match target {
            SdkTarget::WinX64 => (
                link.with_file_name("bin"),
                "PATH",
                ["aoidos_ffmpeg_bridge.lib", "ass.lib"],
                ["aoidos_ffmpeg_bridge.dll", "ass-9.dll"],
            ),
            SdkTarget::LinuxX64 => (
                link.clone(),
                "LD_LIBRARY_PATH",
                ["libaoidos_ffmpeg_bridge.so", "libass.so"],
                ["libaoidos_ffmpeg_bridge.so", "libass.so"],
            ),
            SdkTarget::MacOsArm64 => (
                link.clone(),
                "DYLD_LIBRARY_PATH",
                ["libaoidos_ffmpeg_bridge.dylib", "libass.dylib"],
                ["libaoidos_ffmpeg_bridge.dylib", "libass.dylib"],
            ),
        };
        for file in link_files
            .map(|name| link.join(name))
            .into_iter()
            .chain(runtime_files.map(|name| runtime.join(name)))
        {
            if !file.is_file() {
                return Err(format!(
                    "缺少原生媒体库 {}。请运行 cargo xtask fetch-sdk --package media 后重试，或检查 AOIDOS_SDK_MEDIA_LIB_DIR。",
                    file.display()
                )
                .into());
            }
        }
        Ok(Self {
            root,
            link,
            runtime,
            loader_path,
        })
    }
}
