//! `sdk-lock.toml` 校验、SHA-256 摘要验证与 `.toolchain/sdk/` 原子解压逻辑。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use aoidos_media::{LockedArtifact, SdkLock, SdkPackage as MediaComponent, SdkTarget};
use aoidos_platform::FileLock;
use aoidos_xtask::paths::Project;
use aoidos_xtask::tools::{Staging, download_and_verify, verify_sha256};
use aoidos_xtask::{Result, command};

const SDK_OPERATION_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SdkPackage {
    Media,
    Ggml,
    AsrWorker,
    LlmWorker,
    GgmlCuda,
}

impl SdkPackage {
    // 对应 Release 的 package_dependencies。两个推理引擎各自携带独立版本的 ggml。
    const fn components(self) -> &'static [&'static str] {
        match self {
            Self::Media => &[
                "ffmpeg",
                "media-bridge",
                "libass",
                "harfbuzz",
                "freetype",
                "fribidi",
            ],
            Self::AsrWorker => &["asr-worker", "whisper-cpp", "silero-vad"],
            Self::LlmWorker => &["llm-worker", "llama-cpp"],
            Self::Ggml => &["ggml"],
            Self::GgmlCuda => &["ggml-cuda"],
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "media" => Ok(Self::Media),
            "ggml" => Ok(Self::Ggml),
            "asr-worker" => Ok(Self::AsrWorker),
            "llm-worker" => Ok(Self::LlmWorker),
            "ggml-cuda" => Ok(Self::GgmlCuda),
            _ => Err(format!(
                "未知 SDK package：{value}（使用 media、ggml、asr-worker、llm-worker 或 ggml-cuda）"
            )
            .into()),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Media => "media",
            Self::Ggml => "ggml",
            Self::AsrWorker => "asr-worker",
            Self::LlmWorker => "llm-worker",
            Self::GgmlCuda => "ggml-cuda",
        }
    }

    fn expected_root(self, target: SdkTarget) -> String {
        format!("aoidos-sdk-{}-{}", self.as_str(), target.as_str())
    }
}

/// 执行 `cargo xtask fetch-sdk` 并校验或安装指定包。
pub(crate) fn run(project: &Project, args: &[String]) -> Result {
    let mut target_override: Option<&str> = None;
    let mut from_file: Option<PathBuf> = None;
    let mut base_url: Option<&str> = None;
    let mut cache_dir = None;
    let mut package = None;
    let mut package_requested = false;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--target" => {
                let value = args
                    .get(idx + 1)
                    .ok_or("--target 需要指定目标平台（win-x64 / linux-x64 / macos-arm64）")?;
                target_override = Some(value.as_str());
                idx += 2;
            }
            "--from-file" => {
                let value = args
                    .get(idx + 1)
                    .ok_or("--from-file 需要指定归档目录或单组件文件路径")?;
                from_file = Some(PathBuf::from(value));
                idx += 2;
            }
            "--base-url" => {
                let value = args
                    .get(idx + 1)
                    .ok_or("--base-url 需要指定 Release 下载基础 URL")?;
                base_url = Some(value.as_str());
                idx += 2;
            }
            "--cache-dir" => {
                let value = args
                    .get(idx + 1)
                    .ok_or("--cache-dir 需要指定 SDK 原始归档缓存目录")?;
                cache_dir = Some(PathBuf::from(value));
                idx += 2;
            }
            "--package" => {
                let value = args.get(idx + 1).ok_or(
                    "--package 需要指定 SDK package（media / ggml / asr-worker / llm-worker / ggml-cuda）",
                )?;
                package = Some(SdkPackage::parse(value)?);
                package_requested = true;
                idx += 2;
            }
            other => return Err(format!("未知 fetch-sdk 参数：{other}").into()),
        }
    }

    if from_file.is_some() && base_url.is_some() {
        return Err("--from-file 与 --base-url 不能同时使用".into());
    }
    if from_file.is_some() && cache_dir.is_some() {
        return Err("--from-file 与 --cache-dir 不能同时使用".into());
    }

    let lock_path = project.root().join("sdk-lock.toml");
    let lock_text = fs::read_to_string(&lock_path)
        .map_err(|err| format!("读取 {} 失败：{err}", lock_path.display()))?;
    let lock = SdkLock::parse(&lock_text)?;
    let config: toml::Value = toml::from_str(&lock_text)?;

    let target = match target_override {
        Some(raw) => SdkTarget::parse(raw)?,
        None => SdkTarget::current().ok_or("当前宿主平台不在 aoidos-sdk 支持矩阵内")?,
    };
    let package = package.unwrap_or(SdkPackage::Media);
    let artifacts = resolve(&lock, &config, package, target)?;
    if !package_requested && base_url.is_none() && cache_dir.is_none() && from_file.is_none() {
        println!(
            "[xtask] SDK {} ABI {} {}：媒体锁定通过",
            lock.sdk_version,
            lock.abi_major,
            target.as_str()
        );
        return Ok(());
    }
    if from_file.as_ref().is_some_and(|p| !p.is_dir()) && artifacts.len() != 1 {
        return Err("组合安装需要 --from-file 指向包含全部组件归档的目录".into());
    }
    let sdk_root = project.root().join(".toolchain/sdk").join(target.as_str());
    let release = format!(
        "https://github.com/Aoidos-Games/aoidos-sdk/releases/download/v{}",
        lock.sdk_version
    );
    let staging = Staging::create(&sdk_root, "sdk-install")?;
    let prefix = staging.path().join("prefix");
    for artifact in artifacts {
        let archive = staging.path().join(&artifact.filename);
        if let Some(local) = &from_file {
            let path = if local.is_dir() {
                local.join(&artifact.filename)
            } else {
                local.clone()
            };
            fs::copy(path, &archive)?;
            verify_sha256(&archive, &artifact.sha256)?;
        } else {
            let base = base_url.unwrap_or(&release).trim_end_matches('/');
            let url = format!("{base}/{}", artifact.filename);
            let cached = cache_dir
                .as_ref()
                .map(|dir| dir.join(format!("{}-{}", artifact.sha256, artifact.filename)));
            download_and_verify(
                project,
                &url,
                cached.as_deref().unwrap_or(&archive),
                &artifact.sha256,
                SDK_OPERATION_TIMEOUT,
            )?;
            if let Some(file) = cached {
                fs::copy(file, &archive)?;
                verify_sha256(&archive, &artifact.sha256)?;
            }
        }
        extract_component(
            &archive,
            &prefix,
            &artifact.filename,
            target == SdkTarget::WinX64,
        )?;
    }
    let root = package.expected_root(target);
    fs::write(prefix.join("sdk-lock.toml"), lock_text)?;
    publish(&prefix, &sdk_root, &root)?;
    println!("[xtask] 已校验并安装 {}", sdk_root.join(root).display());
    Ok(())
}

/// 防止打包时沿用同名旧目录，或将不同锁文件安装的组件混到同一发行包中。
pub(crate) fn matches_lock(prefix: &Path) -> bool {
    fs::read_to_string(prefix.join("sdk-lock.toml"))
        .is_ok_and(|s| s == include_str!("../../../sdk-lock.toml"))
}

fn resolve(
    lock: &SdkLock,
    config: &toml::Value,
    package: SdkPackage,
    target: SdkTarget,
) -> Result<Vec<LockedArtifact>> {
    package
        .components()
        .iter()
        .map(|&name| {
            let platform = target.as_str();
            let missing = || format!("sdk-lock.toml 缺少 {platform} 的 {name} 组件或字段");
            if package == SdkPackage::Media {
                return Ok(lock
                    .artifact_for(target, MediaComponent::parse(name)?)
                    .ok_or_else(missing)?
                    .clone());
            }
            let table = config
                .get(name)
                .and_then(|v| v.get(platform))
                .ok_or_else(missing)?;
            let field = |key: &str| {
                table
                    .get(key)
                    .and_then(toml::Value::as_str)
                    .ok_or_else(missing)
            };
            let ext = if target == SdkTarget::WinX64 {
                "zip"
            } else {
                "tar.gz"
            };
            let filename = format!("aoidos-sdk-{name}-{platform}.{ext}");
            if field("filename")? != filename {
                return Err(format!("组件文件名应为 {filename}").into());
            }
            let sha256 = field("sha256")?.to_owned();
            if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("{filename} 的 SHA-256 格式错误").into());
            }
            Ok(LockedArtifact { filename, sha256 })
        })
        .collect()
}

fn extract_component(archive: &Path, prefix: &Path, filename: &str, is_zip: bool) -> Result {
    let expected = filename.trim_end_matches(if is_zip { ".zip" } else { ".tar.gz" });
    let temp = Staging::create(prefix.parent().ok_or("安装目录缺少父目录")?, "component")?;
    unpack_archive(archive, temp.path(), is_zip)?;
    let source = temp.path().join(expected);
    if fs::read_dir(temp.path())?.count() != 1
        || !source.symlink_metadata().is_ok_and(|m| m.is_dir())
    {
        return Err(format!("归档根目录应为 {expected}").into());
    }
    merge(&source, prefix)
}

// 各组件共享许可证和清单。只允许内容相同的普通文件重名，保留动态库符号链接。
fn merge(source: &Path, dest: &Path) -> Result {
    fs::create_dir_all(dest)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        let path = item.path();
        let to = dest.join(item.file_name());
        let kind = item.file_type()?;
        match to.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::rename(path, to)?,
            Err(e) => return Err(e.into()),
            Ok(m) if m.is_dir() && kind.is_dir() => merge(&path, &to)?,
            Ok(m) if m.is_file() && kind.is_file() && fs::read(&path)? == fs::read(&to)? => {}
            _ => return Err(format!("SDK 组件文件冲突：{}", to.display()).into()),
        }
    }
    Ok(())
}

fn publish(unpacked_root: &Path, sdk_root: &Path, expected_root: &str) -> Result {
    let target = sdk_root.join(expected_root);
    let lock_path = sdk_root.join(format!(".{expected_root}.fetch.lock"));
    let _lock = FileLock::acquire(&lock_path, SDK_OPERATION_TIMEOUT)?;
    let backup = sdk_root.join(format!(".{expected_root}.backup"));
    if backup.exists() {
        if target.exists() {
            fs::remove_dir_all(&backup)?;
        } else {
            fs::rename(&backup, &target)?;
        }
    }
    let had_target = target.exists();
    if had_target {
        fs::rename(&target, &backup)
            .map_err(|err| format!("备份现有 SDK package {} 失败：{err}", target.display()))?;
    }
    if let Err(err) = fs::rename(unpacked_root, &target) {
        let rollback = if had_target {
            fs::rename(&backup, &target).err()
        } else {
            None
        };

        if let Some(rollback_error) = rollback {
            return Err(format!(
                "发布 SDK package {} 失败：{err}；恢复原 package 失败：{rollback_error}（原目录保留在 {}）",
                target.display(),
                backup.display()
            )
            .into());
        }
        return Err(format!("发布 SDK package {} 失败：{err}", target.display()).into());
    }

    if had_target {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(())
}

fn unpack_archive(archive: &Path, staging: &Path, is_zip: bool) -> Result {
    if is_zip {
        let unzip = command::timed(
            Command::new("unzip")
                .arg("-q")
                .arg(archive)
                .arg("-d")
                .arg(staging),
            SDK_OPERATION_TIMEOUT,
        );
        if unzip.is_ok() {
            return Ok(());
        }
        // Windows 自带的 bsdtar 也支持 ZIP，回退前清空本次解压产生的文件。
        fs::remove_dir_all(staging)?;
        fs::create_dir(staging)?;
    }
    command::timed(
        Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(staging),
        SDK_OPERATION_TIMEOUT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(miri))]
    #[test]
    fn sha256_matches_fips_vectors_and_rejects_tampered_file() -> Result {
        let dir = Staging::create(&std::env::temp_dir(), "echo-sha")?;
        let file = dir.path().join("sample.bin");
        fs::write(&file, b"abc")?;
        verify_sha256(
            &file,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )?;
        assert!(
            matches!(verify_sha256(&file,&"0".repeat(64)),Err(e) if e.to_string().contains("SHA-256"))
        );
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn merges_components_and_keeps_installed_packages_on_failure() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-update")?;
        let dir = temp.path();
        let sdk = dir.join("sdk");
        let package = "aoidos-sdk-media-linux-x64";
        let target = sdk.join(package);
        let sibling = sdk.join("aoidos-sdk-ggml-linux-x64");
        fs::create_dir_all(&target)?;
        fs::create_dir(&sibling)?;
        fs::write(sibling.join("version"), "intact")?;
        fs::write(target.join("old"), "old")?;
        assert!(!matches_lock(&target));

        let prefix = dir.join("prefix");
        let component = |name: &str, license: &str| -> Result {
            let root = format!("aoidos-sdk-{name}-linux-x64");
            let source = dir.join(&root);
            fs::create_dir_all(source.join("lib"))?;
            fs::write(source.join("LICENSE"), license)?;
            fs::write(source.join("lib").join(name), name)?;
            let archive = dir.join(format!("{root}.tar.gz"));
            let status = Command::new("tar")
                .args(["-czf"])
                .arg(&archive)
                .arg("-C")
                .arg(dir)
                .arg(&root)
                .status()?;
            assert!(status.success(), "生成 {root} 失败");
            extract_component(&archive, &prefix, &format!("{root}.tar.gz"), false)
        };
        component("ffmpeg", "shared")?;
        component("media-bridge", "shared")?;
        fs::write(
            prefix.join("sdk-lock.toml"),
            include_str!("../../../sdk-lock.toml"),
        )?;
        publish(&prefix, &sdk, package)?;
        assert!(matches_lock(&target));
        assert!(!target.join("old").exists());
        for name in ["ffmpeg", "media-bridge"] {
            assert_eq!(fs::read_to_string(target.join("lib").join(name))?, name);
        }
        component("ffmpeg", "shared")?;
        let wrong = extract_component(
            &dir.join("aoidos-sdk-ffmpeg-linux-x64.tar.gz"),
            &prefix,
            "unexpected.tar.gz",
            false,
        );
        assert!(matches!(wrong,Err(e) if e.to_string().contains("归档根目录")));
        let conflict = component("libass", "different");
        assert!(matches!(conflict,Err(e) if e.to_string().contains("LICENSE")));
        let failed = publish(&dir.join("missing"), &sdk, package);
        assert!(matches!(failed,Err(e) if e.to_string().contains("发布 SDK")));
        assert_eq!(fs::read_to_string(target.join("LICENSE"))?, "shared");
        assert_eq!(fs::read_to_string(sibling.join("version"))?, "intact");
        Ok(())
    }

    #[test]
    fn validates_release_components_and_rejects_partial_or_wrong_locks() -> Result {
        let text = include_str!("../../../sdk-lock.toml");
        let lock = SdkLock::parse(text)?;
        let mut config: toml::Value = toml::from_str(text)?;
        for t in [
            SdkTarget::LinuxX64,
            SdkTarget::WinX64,
            SdkTarget::MacOsArm64,
        ] {
            for (pkg, count) in [
                (SdkPackage::Media, 6),
                (SdkPackage::AsrWorker, 3),
                (SdkPackage::LlmWorker, 2),
                (SdkPackage::Ggml, 1),
            ] {
                assert_eq!(resolve(&lock, &config, pkg, t)?.len(), count);
            }
        }
        let t = SdkTarget::LinuxX64;
        assert_eq!(resolve(&lock, &config, SdkPackage::GgmlCuda, t)?.len(), 1);
        config["whisper-cpp"]["linux-x64"]["filename"] = "wrong".into();
        assert!(
            matches!(resolve(&lock,&config,SdkPackage::AsrWorker,t),Err(e) if e.to_string().contains("whisper-cpp"))
        );
        assert!(
            matches!(resolve(&lock,&config,SdkPackage::GgmlCuda,SdkTarget::WinX64),Err(e) if e.to_string().contains("缺少"))
        );
        Ok(())
    }
}
