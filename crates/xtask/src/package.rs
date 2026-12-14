//! 构建并准备可发布的 GUI 与独立 CLI staging 目录。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use aoidos_media::SdkTarget;
use aoidos_platform::{display_portable_path, executable_name, set_unix_mode};
use aoidos_xtask::paths::Project;
use aoidos_xtask::tools::{Staging, install_lock, sha256_file};
use aoidos_xtask::{Result, command};

// 各 Worker 安装目录已合入对应引擎的 ggml CPU/GPU 后端；不重复打包独立 ggml SDK。
const SDK_PACKAGES: [&str; 3] = ["media", "asr-worker", "llm-worker"];
// 启动器和 Worker 自检无需加载模型。限制单次检查耗时，防止启动异常阻塞打包。
const SMOKE_TIMEOUT: Duration = Duration::from_secs(60);
const PACKAGE_MARKER: &str = ".aoidos-echo-package-root";

pub(crate) fn run(project: &Project, args: &[String]) -> Result {
    let host = SdkTarget::current()
        .ok_or("release packaging supports only x86_64 Windows/Linux and arm64 macOS hosts")?;
    let mut target = host;
    let mut out_dir = project.root().join("target/release-package");
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--target" => {
                target = SdkTarget::parse(args.get(index + 1).ok_or("--target 缺少值")?)?;
                index += 2;
            }
            "--out-dir" => {
                out_dir = PathBuf::from(args.get(index + 1).ok_or("--out-dir 缺少路径")?);
                if out_dir.is_relative() {
                    out_dir = project.root().join(out_dir);
                }
                index += 2;
            }
            other => return Err(format!("未知 package 参数：{other}").into()),
        }
    }
    if target != host {
        return Err(format!(
            "cargo xtask package 必须在目标平台原生 runner 上运行（host={} target={}）",
            host.as_str(),
            target.as_str()
        )
        .into());
    }
    let _package_lock = install_lock(project, "release-package")?;
    check_output(&out_dir)?;

    let sdk_root = project.root().join(".toolchain/sdk").join(target.as_str());
    for package in SDK_PACKAGES {
        let source = sdk_root.join(format!("aoidos-sdk-{package}-{}", target.as_str()));
        if !crate::fetch_sdk::matches_lock(&source) {
            return Err(format!(
                "缺少与当前锁文件一致的 SDK package {}；先运行 cargo xtask fetch-sdk --target {} --package {package}",
                source.display(),
                target.as_str()
            )
            .into());
        }
    }
    let media_lib = sdk_root.join(format!("aoidos-sdk-media-{}/lib", target.as_str()));
    let profile = project.root().join("target/release");
    let mut build_gui = project.cargo();
    build_gui.args([
        "build",
        "--locked",
        "--release",
        "-p",
        "echo-app",
        "--features",
        "native-media",
    ]);
    build_gui
        .env("AOIDOS_SDK_DIR", &sdk_root)
        .env("AOIDOS_SDK_MEDIA_LIB_DIR", &media_lib);
    command::run(&mut build_gui)?;
    let mut build_cli = project.cargo();
    build_cli.args([
        "build",
        "--locked",
        "--release",
        "-p",
        "echo-cli-bin",
        "--features",
        "native-media",
    ]);
    build_cli
        .env("AOIDOS_SDK_DIR", &sdk_root)
        .env("AOIDOS_SDK_MEDIA_LIB_DIR", &media_lib);
    command::run(&mut build_cli)?;
    let parent = out_dir
        .parent()
        .ok_or("package output must have a parent directory")?;
    let staging = Staging::create(parent, "release-package")?;
    let stage = staging.path();
    let gui = stage.join("aoidos-echo");
    let cli = stage.join("aoidos-echo-cli");
    // 已校验目标与宿主一致，构建产物和启动器统一使用宿主的可执行文件后缀。
    let launchers = [(&gui, "aoidos-echo"), (&cli, "aoidos-echo-cli")];
    for (package, name) in launchers {
        let bin = package.join("bin");
        fs::create_dir_all(&bin)?;
        copy_file(
            &profile.join(executable_name(name)),
            &bin.join(executable_name(&format!("{name}-real"))),
        )?;
    }

    // GUI 与独立 CLI 都包含动态媒体库和两个 Sidecar，以便 CLI 也能执行离线推理。
    let gui_sdk = gui.join("sdk");
    let cli_sdk = cli.join("sdk");
    fs::create_dir_all(&gui_sdk)?;
    fs::create_dir_all(&cli_sdk)?;
    copy_sdk_package(&sdk_root, target, "media", &gui_sdk)?;
    copy_sdk_package(&sdk_root, target, "media", &cli_sdk)?;
    for package in ["asr-worker", "llm-worker"] {
        copy_sdk_package(&sdk_root, target, package, &gui_sdk)?;
        copy_sdk_package(&sdk_root, target, package, &cli_sdk)?;
    }
    if target == SdkTarget::WinX64 {
        let gui_media = gui_sdk.join(format!("aoidos-sdk-media-{}/bin", target.as_str()));
        let cli_media = cli_sdk.join(format!("aoidos-sdk-media-{}/bin", target.as_str()));
        copy_tree(&gui_media, &gui.join("bin"))?;
        copy_tree(&cli_media, &cli.join("bin"))?;
    }
    copy_licenses(project.root(), &sdk_root, target, &gui)?;
    copy_licenses(project.root(), &sdk_root, target, &cli)?;
    if target == SdkTarget::WinX64 {
        for package in [&gui, &cli] {
            fs::write(
                package.join("WINDOWS_RUNTIME.md"),
                "# Windows runtime requirement\n\nThe x64 desktop and CLI packages require the Microsoft Visual C++ 2015–2022 Redistributable (x64) for MSVC runtime DLLs. Install it from Microsoft's official page: https://aka.ms/vs/17/release/vc_redist.x64.exe\n",
            )?;
        }
    }
    copy_cargo_licenses(project.root(), &gui)?;
    copy_cargo_licenses(project.root(), &cli)?;
    for (package, name) in launchers {
        write_launcher(package, name, target)?;
        smoke_command(&package.join(executable_name(name)), "--version")?;
        smoke_workers(package, target)?;
        write_checksums(package, target)?;
    }
    let gui_bytes = tree_bytes(&gui)?;
    let cli_bytes = tree_bytes(&cli)?;
    println!(
        "Uncompressed staging size: GUI {:.1} MiB, CLI {:.1} MiB (release workflow checks compressed artifacts)",
        gui_bytes as f64 / (1024.0 * 1024.0),
        cli_bytes as f64 / (1024.0 * 1024.0)
    );
    fs::write(
        stage.join(PACKAGE_MARKER),
        "generated by cargo xtask package\n",
    )?;
    // 构建可能耗时较长，在发布前再次核对目录归属。
    staging.publish(&out_dir, |_| check_output(&out_dir))?;
    println!(
        "Prepared {} and {}",
        out_dir.join("aoidos-echo").display(),
        out_dir.join("aoidos-echo-cli").display()
    );
    Ok(())
}

fn check_output(path: &Path) -> Result {
    if aoidos_platform::exists_without_following(path)? && !is_owned_package_directory(path) {
        return Err(format!("拒绝替换非本工具生成的输出目录 {}", path.display()).into());
    }
    Ok(())
}

fn is_owned_package_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
        && fs::read_to_string(path.join(PACKAGE_MARKER))
            .is_ok_and(|marker| marker == "generated by cargo xtask package\n")
}

fn smoke_command(program: &Path, argument: &str) -> Result {
    // 保留 stderr 中的运行时诊断，Kit 负责报告命令、退出状态和超时清理结果。
    command::timed(
        Command::new(program).arg(argument).stdout(Stdio::null()),
        SMOKE_TIMEOUT,
    )
}

fn smoke_workers(package: &Path, target: SdkTarget) -> Result {
    for (package_name, worker_name) in [
        ("asr-worker", "aoidos-asr-worker"),
        ("llm-worker", "aoidos-llm-worker"),
    ] {
        let worker = package
            .join("sdk")
            .join(format!("aoidos-sdk-{package_name}-{}", target.as_str()))
            .join("bin")
            .join(executable_name(worker_name));
        smoke_command(&worker, "--self-test")?;
    }
    Ok(())
}

fn copy_file(source: &Path, dest: &Path) -> Result {
    fs::copy(source, dest)
        .map_err(|e| format!("copy {} -> {}: {e}", source.display(), dest.display()).into())
        .map(|_| ())
}

fn copy_sdk_package(
    sdk_root: &Path,
    target: SdkTarget,
    package: &str,
    destination: &Path,
) -> Result {
    let source = sdk_root.join(format!("aoidos-sdk-{package}-{}", target.as_str()));
    let dest = destination.join(format!("aoidos-sdk-{package}-{}", target.as_str()));
    fs::create_dir_all(&dest)?;
    let runtime_parts: &[&str] = if package == "media" && target == SdkTarget::WinX64 {
        &["bin"]
    } else if package == "media" {
        &["lib"]
    } else {
        &["bin", "lib", "models"]
    };
    for part in runtime_parts {
        let path = source.join(part);
        if path.is_dir() {
            copy_tree(&path, &dest.join(part))?;
        }
    }
    let manifest = source.join("manifests");
    if manifest.is_dir() {
        copy_tree(&manifest, &dest.join("manifests"))?;
    }
    copy_file(&source.join("LICENSE"), &dest.join("LICENSE"))?;
    copy_tree(
        &source.join("THIRD_PARTY_LICENSES"),
        &dest.join("THIRD_PARTY_LICENSES"),
    )?;
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> Result {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else if entry.file_type()?.is_file() {
            copy_file(&entry.path(), &target)?;
        } else if entry.file_type()?.is_symlink() {
            let link = fs::read_link(entry.path())?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link, &target)?;
            #[cfg(windows)]
            {
                let resolved = entry.path().parent().unwrap_or(source).join(&link);
                copy_file(&resolved, &target)?;
            }
        }
    }
    Ok(())
}

fn copy_licenses(root: &Path, sdk_root: &Path, target: SdkTarget, destination: &Path) -> Result {
    let licenses = destination.join("THIRD_PARTY_LICENSES");
    fs::create_dir_all(&licenses)?;
    copy_file(&root.join("LICENSE"), &destination.join("LICENSE"))?;
    copy_file(
        &root.join("LICENSE"),
        &licenses.join("aoidos-echo-GPL-3.0-only.txt"),
    )?;
    for package in SDK_PACKAGES {
        let source = sdk_root.join(format!("aoidos-sdk-{package}-{}", target.as_str()));
        for candidate in [source.join("LICENSE"), source.join("THIRD_PARTY_LICENSES")] {
            if candidate.is_dir() {
                let dest = licenses.join(format!("aoidos-sdk-{package}"));
                fs::create_dir_all(&dest)?;
                copy_tree(&candidate, &dest)?;
            } else if candidate.is_file() {
                copy_file(
                    &candidate,
                    &licenses.join(format!("aoidos-sdk-{package}-LICENSE.txt")),
                )?;
            }
        }
    }
    Ok(())
}

fn copy_cargo_licenses(root: &Path, destination: &Path) -> Result {
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo")))
        .ok_or("cannot locate Cargo home for dependency license collection")?;
    let sources = cargo_home.join("registry/src");
    if !sources.is_dir() {
        return Err(format!(
            "Cargo registry source cache is missing: {}",
            sources.display()
        )
        .into());
    }
    let lock: toml::Value = toml::from_str(&fs::read_to_string(root.join("Cargo.lock"))?)?;
    let packages = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or("Cargo.lock has no package list")?;
    let license_root = destination.join("THIRD_PARTY_LICENSES/rust");
    fs::create_dir_all(&license_root)?;
    let mut copied = 0_u32;
    let mut git_repositories = BTreeSet::new();
    for package in packages {
        if let Some(source) = package.get("source").and_then(toml::Value::as_str)
            && let Some(source) = source.strip_prefix("git+")
        {
            let (repo, commit) = source
                .split_once('#')
                .ok_or("git dependency has no locked commit")?;
            let repo = repo.split('?').next().unwrap_or(repo);
            let repo = repo
                .rsplit('/')
                .next()
                .unwrap_or(repo)
                .trim_end_matches(".git");
            git_repositories.insert((repo.to_owned(), commit.to_owned()));
        }
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let Some(version) = package.get("version").and_then(toml::Value::as_str) else {
            continue;
        };
        let directory = format!("{name}-{version}");
        for registry in fs::read_dir(&sources)? {
            let source = registry?.path().join(&directory);
            if source.is_dir() {
                let mut licenses = Vec::new();
                collect_license_files(&source, &mut licenses)?;
                licenses.sort();
                for license in licenses {
                    let metadata = fs::metadata(&license)?;
                    if metadata.len() == 0 || metadata.len() > 1_000_000 {
                        continue;
                    }
                    let dest = license_root
                        .join(&directory)
                        .join(license.strip_prefix(&source)?);
                    fs::create_dir_all(dest.parent().ok_or("invalid license destination")?)?;
                    copy_file(&license, &dest)?;
                    copied += 1;
                }
                break;
            }
        }
    }
    for (repo, commit) in git_repositories {
        let checkout_root = cargo_home.join("git/checkouts");
        let mut found = None;
        for checkout in fs::read_dir(&checkout_root)? {
            let checkout = checkout?.path();
            if !checkout
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(&format!("{repo}-")))
            {
                continue;
            }
            for revision in fs::read_dir(&checkout)? {
                let revision = revision?;
                let candidate = revision.path().join("LICENSE");
                if commit.starts_with(revision.file_name().to_string_lossy().as_ref())
                    && candidate.is_file()
                {
                    found = Some(candidate);
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let license = found.ok_or_else(|| {
            format!("missing checked-out git dependency license: {repo}@{commit}")
        })?;
        copy_file(
            &license,
            &license_root.join(format!("git-{repo}-{commit}-LICENSE")),
        )?;
        copied += 1;
    }
    if copied == 0 {
        return Err("no Cargo dependency license texts were found in the registry cache".into());
    }
    Ok(())
}

fn collect_license_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if entry.file_name() != "target" {
                collect_license_files(&path, files)?;
            }
        } else if entry.file_type()?.is_file() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "license"
                || name.starts_with("license.")
                || name.starts_with("license-")
                || name == "copying"
                || name.starts_with("copying.")
                || name == "notice"
                || name.starts_with("notice.")
            {
                files.push(path);
            }
        }
    }
    Ok(())
}

fn tree_bytes(directory: &Path) -> Result<u64> {
    let mut total = 0_u64;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_dir() {
            total = total.saturating_add(tree_bytes(&entry.path())?);
        } else {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
}

fn write_launcher(directory: &Path, name: &str, target: SdkTarget) -> Result {
    let launcher = directory.join(executable_name(name));
    let target_name = executable_name(&format!("{name}-real"));
    if target == SdkTarget::WinX64 {
        let wrapper_source = directory.join("aoidos_launcher.rs");
        let subsystem = if name == "aoidos-echo" {
            "#![windows_subsystem = \"windows\"]\n"
        } else {
            ""
        };
        let source = format!(
            r#"{subsystem}use std::env;
use std::process::{{self, Command}};

fn launch() -> Result<i32, Box<dyn std::error::Error>> {{
    let executable = env::current_exe()?;
    let root = executable.parent().ok_or("找不到启动器目录")?;
    let sdk = root.join("sdk");
    let media = sdk.join("aoidos-sdk-media-{target}").join("bin");
    let binary = root.join("bin").join("{target_name}");
    let inherited = env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(media.clone()).chain(env::split_paths(&inherited));
    let status = Command::new(binary)
        .args(env::args_os().skip(1))
        .env("AOIDOS_SDK_DIR", sdk)
        .env("AOIDOS_SDK_MEDIA_LIB_DIR", media)
        .env("PATH", env::join_paths(paths)?)
        .status()?;
    Ok(status.code().unwrap_or(1))
}}

fn main() {{
    match launch() {{
        Ok(code) => process::exit(code),
        Err(error) => {{
            eprintln!("启动程序失败：{{error}}");
            process::exit(1);
        }}
    }}
}}
"#,
            target = target.as_str()
        );
        fs::write(&wrapper_source, source)?;
        let result = command::run(
            Command::new("rustc")
                .args(["--edition=2024", "-C", "opt-level=2", "-o"])
                .arg(&launcher)
                .arg(&wrapper_source),
        );
        let _ = fs::remove_file(&wrapper_source);
        return result;
    }
    let media = format!("$ROOT/sdk/aoidos-sdk-media-{}/lib", target.as_str());
    let body = format!(
        "#!/bin/sh\nROOT=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\nexport AOIDOS_SDK_DIR=\"$ROOT/sdk\"\nexport AOIDOS_SDK_MEDIA_LIB_DIR=\"{media}\"\nexport LD_LIBRARY_PATH=\"{media}${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\nexport DYLD_LIBRARY_PATH=\"{media}${{DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}}\"\nexec \"$ROOT/bin/{target_name}\" \"$@\"\n"
    );
    fs::write(&launcher, body)?;
    set_unix_mode(&launcher, 0o755)?;
    Ok(())
}

fn write_checksums(root: &Path, target: SdkTarget) -> Result {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    files.sort();
    let mut lines = String::new();
    for path in files {
        let hash = sha256_file(&path)?;
        let relative = display_portable_path(path.strip_prefix(root)?);
        lines.push_str(&format!("{hash}  {relative}\n"));
    }
    fs::write(root.join("SHA256SUMS"), lines)?;
    fs::write(
        root.join("PACKAGE_TARGET"),
        format!("{}\n", target.as_str()),
    )?;
    Ok(())
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, files)?;
        } else if path
            .file_name()
            .is_some_and(|n| n != "SHA256SUMS" && n != "PACKAGE_TARGET")
        {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;

    #[test]
    fn checksums_keep_portable_relative_paths_and_exclude_metadata() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-checksums")?;
        let root = temp.path();
        let bin = root.join("bin");
        fs::create_dir(&bin)?;
        let name = executable_name("aoidos-echo-cli-real");
        let binary = bin.join(&name);
        fs::write(&binary, "cli")?;
        fs::write(root.join("SHA256SUMS"), "old")?;
        fs::write(root.join("PACKAGE_TARGET"), "old")?;
        let target = SdkTarget::LinuxX64;
        write_checksums(root, target)?;
        assert_eq!(
            fs::read_to_string(root.join("SHA256SUMS"))?,
            format!("{}  bin/{name}\n", sha256_file(&binary)?)
        );
        assert_eq!(
            fs::read_to_string(root.join("PACKAGE_TARGET"))?,
            format!("{}\n", target.as_str())
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unix_launcher_points_to_real_cli_and_is_executable() -> Result {
        use std::os::unix::fs::PermissionsExt;
        let temp = Staging::create(&std::env::temp_dir(), "echo-launcher")?;
        let target = SdkTarget::LinuxX64;
        write_launcher(temp.path(), "aoidos-echo-cli", target)?;
        let launcher = temp.path().join("aoidos-echo-cli");
        assert_eq!(fs::metadata(&launcher)?.permissions().mode() & 0o777, 0o755);
        assert!(
            fs::read_to_string(&launcher)?
                .contains(r#"exec "$ROOT/bin/aoidos-echo-cli-real" "$@""#)
        );
        Ok(())
    }

    #[test]
    fn publish_rechecks_ownership_and_keeps_unrelated_files() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-package")?;
        let dest = temp.path().join("out");
        check_output(&dest)?;
        let stage = Staging::create(temp.path(), "release")?;
        fs::create_dir(&dest)?;
        fs::write(dest.join("user"), "keep")?;
        let result = stage.publish(&dest, |_| check_output(&dest));
        assert!(matches!(result,Err(e) if e.to_string().contains("拒绝替换")));
        assert_eq!(fs::read_to_string(dest.join("user"))?, "keep");
        Ok(())
    }

    #[test]
    fn smoke_check_reports_failed_command_and_status() -> Result {
        // Rust 测试程序支持 --help，遇到未识别的 Worker 参数时应非零退出。
        let test_binary = std::env::current_exe()?;
        smoke_command(&test_binary, "--help")?;
        let Err(error) = smoke_command(&test_binary, "--self-test") else {
            return Err("自检未报告子进程失败".into());
        };
        assert!(error.to_string().contains("--self-test"), "{error}");
        let failure = error
            .downcast_ref::<command::Failure>()
            .ok_or("缺少退出状态")?;
        assert!(!failure.status.success(), "{failure}");
        Ok(())
    }
}
