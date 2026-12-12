//! `sdk-lock.toml` 校验、SHA-256 摘要验证与 `.toolchain/sdk/` 原子解压逻辑。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use aoidos_media::{SdkLock, SdkRuntimeLayout, SdkTarget};
use aoidos_platform::FileLock;
use aoidos_platform::host::HostOs;
use aoidos_xtask::paths::Project;
use aoidos_xtask::tools::{Staging, verify_sha256};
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
    const ALL: [Self; 5] = [
        Self::Media,
        Self::Ggml,
        Self::AsrWorker,
        Self::LlmWorker,
        Self::GgmlCuda,
    ];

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

    fn expected_filename(self, target: SdkTarget) -> String {
        let extension = if target == SdkTarget::WinX64 {
            "zip"
        } else {
            "tar.gz"
        };
        format!(
            "aoidos-sdk-{}-{}.{}",
            self.as_str(),
            target.as_str(),
            extension
        )
    }

    fn expected_root(self, target: SdkTarget) -> String {
        format!("aoidos-sdk-{}-{}", self.as_str(), target.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LockedPackageArtifact {
    filename: String,
    sha256: String,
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
                    .ok_or("--from-file 需要指定本地归档文件路径")?;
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

    if from_file.is_some() && cache_dir.is_some() {
        return Err("--from-file 与 --cache-dir 不能同时使用".into());
    }

    let lock_path = project.root().join("sdk-lock.toml");
    let lock_text = fs::read_to_string(&lock_path)
        .map_err(|err| format!("读取 {} 失败：{err}", lock_path.display()))?;
    let lock = SdkLock::parse(&lock_text)?;
    let package_lock = parse_package_lock(&lock_text)?;

    let target = match target_override {
        Some(raw) => SdkTarget::parse(raw)?,
        None => SdkTarget::current().ok_or("当前宿主平台不在 aoidos-sdk 支持矩阵内")?,
    };
    let package = package.unwrap_or(SdkPackage::Media);
    let artifact = if package == SdkPackage::Media {
        let media = lock
            .media_for(target)
            .ok_or_else(|| format!("sdk-lock.toml 未声明目标 {} 的 media 产物", target.as_str()))?;
        LockedPackageArtifact {
            filename: media.filename.clone(),
            sha256: media.sha256.clone(),
        }
    } else {
        package_lock
            .get(&(package, target))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "sdk-lock.toml 未声明目标 {} 的 {} 产物",
                    target.as_str(),
                    package.as_str()
                )
            })?
    };
    validate_artifact(package, target, &artifact)?;

    let target_os = match target {
        SdkTarget::WinX64 => HostOs::Windows,
        SdkTarget::LinuxX64 => HostOs::Linux,
        SdkTarget::MacOsArm64 => HostOs::Macos,
    };
    let sdk_root = project
        .root()
        .join(".toolchain")
        .join("sdk")
        .join(target.as_str());
    let layout = SdkRuntimeLayout::new(&sdk_root, target_os);
    let expected_root = package.expected_root(target);
    let is_zip = target == SdkTarget::WinX64;

    if let Some(archive_path) = from_file {
        verify_sha256(&archive_path, &artifact.sha256)?;
        extract_package_atomically(&archive_path, &sdk_root, &expected_root, is_zip)?;
        println!(
            "[xtask] 已校验并解压 {} -> {}",
            archive_path.display(),
            sdk_root.join(expected_root).display()
        );
        return Ok(());
    }

    if package_requested || base_url.is_some() || cache_dir.is_some() {
        let release_base = base_url.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "https://github.com/Aoidos-Games/aoidos-sdk/releases/download/v{}",
                lock.sdk_version
            )
        });
        let default_downloads = project.root().join(".toolchain").join("downloads");
        let downloads_dir = cache_dir.as_deref().unwrap_or(&default_downloads);
        fs::create_dir_all(downloads_dir)?;
        let cached = cache_dir
            .as_ref()
            .map(|dir| dir.join(format!("{}-{}", artifact.sha256, artifact.filename)));
        let _cache_lock = if let Some(archive) = &cached {
            Some(FileLock::acquire(
                &archive.with_extension("cache-lock"),
                SDK_OPERATION_TIMEOUT,
            )?)
        } else {
            None
        };
        if let Some(archive) = &cached
            && archive.is_file()
        {
            match verify_sha256(archive, &artifact.sha256) {
                Ok(()) => {
                    extract_package_atomically(archive, &sdk_root, &expected_root, is_zip)?;
                    println!("[xtask] 已校验并解压缓存归档 {}", archive.display());
                    return Ok(());
                }
                Err(error) => eprintln!("[xtask] {error}，将重新下载"),
            }
        }

        let staging = Staging::create(downloads_dir, "sdk-download")?;
        let staged_archive = staging.path().join(&artifact.filename);
        let url = format!(
            "{}/{}",
            release_base.trim_end_matches('/'),
            artifact.filename
        );
        let mut curl = Command::new("curl");
        curl.args(["-fsSL", "--retry", "3", "--retry-all-errors", "-o"])
            .arg(&staged_archive)
            .arg(&url);
        command::timed(&mut curl, SDK_OPERATION_TIMEOUT)?;
        verify_sha256(&staged_archive, &artifact.sha256)?;
        extract_package_atomically(&staged_archive, &sdk_root, &expected_root, is_zip)?;
        if let Some(archive) = cached {
            fs::rename(&staged_archive, &archive)?;
        }
        println!(
            "[xtask] 已下载、校验并解压 {} -> {}",
            artifact.filename,
            sdk_root.join(expected_root).display()
        );
        return Ok(());
    }

    println!(
        "[xtask] sdk-lock.toml 校验通过：sdk_version={} abi_major={} target={} package={} archive={} sha256={} dest={}",
        lock.sdk_version,
        lock.abi_major,
        target.as_str(),
        package.as_str(),
        artifact.filename,
        artifact.sha256,
        layout.sdk_root().display()
    );
    Ok(())
}

fn parse_package_lock(
    content: &str,
) -> Result<std::collections::BTreeMap<(SdkPackage, SdkTarget), LockedPackageArtifact>> {
    let root: toml::Value =
        toml::from_str(content).map_err(|err| format!("解析 sdk-lock.toml TOML 失败：{err}"))?;
    let mut artifacts = std::collections::BTreeMap::new();
    for package in SdkPackage::ALL {
        let Some(package_value) = root.get(package.as_str()) else {
            continue;
        };
        let targets = package_value
            .as_table()
            .ok_or_else(|| format!("sdk-lock.toml [{}] 必须是平台表", package.as_str()))?;
        for (target_name, value) in targets {
            let target = SdkTarget::parse(target_name)?;
            let fields = value.as_table().ok_or_else(|| {
                format!(
                    "sdk-lock.toml [{}.{target_name}] 必须是产物表",
                    package.as_str()
                )
            })?;
            let filename = fields
                .get("filename")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "sdk-lock.toml [{}.{target_name}] 缺少字符串 filename",
                        package.as_str()
                    )
                })?;
            let sha256 = fields
                .get("sha256")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "sdk-lock.toml [{}.{target_name}] 缺少字符串 sha256",
                        package.as_str()
                    )
                })?;
            let artifact = LockedPackageArtifact {
                filename: filename.to_owned(),
                sha256: sha256.to_owned(),
            };
            validate_artifact(package, target, &artifact)?;
            artifacts.insert((package, target), artifact);
        }
    }
    Ok(artifacts)
}

fn validate_artifact(
    package: SdkPackage,
    target: SdkTarget,
    artifact: &LockedPackageArtifact,
) -> Result {
    let expected_filename = package.expected_filename(target);
    if artifact.filename != expected_filename {
        return Err(format!(
            "sdk-lock.toml [{}.{}] filename 应为 {}，实际为 {}",
            package.as_str(),
            target.as_str(),
            expected_filename,
            artifact.filename
        )
        .into());
    }
    if artifact.sha256.len() != 64 || !artifact.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(format!(
            "sdk-lock.toml [{}.{}] sha256 必须为 64 位十六进制摘要",
            package.as_str(),
            target.as_str()
        )
        .into());
    }
    Ok(())
}

fn extract_package_atomically(
    archive: &Path,
    sdk_root: &Path,
    expected_root: &str,
    is_zip: bool,
) -> Result {
    fs::create_dir_all(sdk_root)?;
    let target = sdk_root.join(expected_root);
    let lock_path = sdk_root.join(format!(".{expected_root}.fetch.lock"));
    let _lock = FileLock::acquire(&lock_path, SDK_OPERATION_TIMEOUT)?;
    let staging = sdk_root.join(format!(".{expected_root}.stage-{}", std::process::id()));
    let backup = sdk_root.join(format!(".{expected_root}.backup"));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    if backup.exists() {
        if target.exists() {
            fs::remove_dir_all(&backup)?;
        } else {
            fs::rename(&backup, &target)?;
        }
    }
    fs::create_dir(&staging)?;

    if let Err(err) = unpack_archive(archive, &staging, is_zip) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    let entries = match fs::read_dir(&staging) {
        Ok(entries) => entries,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(err.into());
        }
    };
    let mut roots = Vec::new();
    for entry in entries {
        roots.push(entry?.file_name());
    }
    if roots.len() != 1 || roots[0] != expected_root {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!(
            "归档 {} 根目录错误：预期仅包含 {expected_root}，实际为 {:?}",
            archive.display(),
            roots
        )
        .into());
    }
    let unpacked_root = staging.join(expected_root);
    if !unpacked_root.is_dir() {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("归档缺少预期 package 目录：{expected_root}").into());
    }

    let had_target = target.exists();
    if had_target {
        fs::rename(&target, &backup).map_err(|err| {
            let _ = fs::remove_dir_all(&staging);
            format!("备份现有 SDK package {} 失败：{err}", target.display())
        })?;
    }
    if let Err(err) = fs::rename(&unpacked_root, &target) {
        let rollback = if had_target {
            fs::rename(&backup, &target).err()
        } else {
            None
        };
        let _ = fs::remove_dir_all(&staging);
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
    let _ = fs::remove_dir_all(&staging);
    if had_target {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(())
}

fn unpack_archive(archive: &Path, staging: &Path, is_zip: bool) -> Result {
    let primary = if is_zip {
        Command::new("unzip")
            .arg("-q")
            .arg(archive)
            .arg("-d")
            .arg(staging)
            .status()
    } else {
        Command::new("tar")
            .args(["-xf"])
            .arg(archive)
            .arg("-C")
            .arg(staging)
            .status()
    };
    if matches!(primary, Ok(status) if status.success()) {
        return Ok(());
    }
    if is_zip {
        let _ = fs::remove_dir_all(staging);
        fs::create_dir(staging)?;
        let fallback = Command::new("tar")
            .args(["-xf"])
            .arg(archive)
            .arg("-C")
            .arg(staging)
            .status();
        if matches!(fallback, Ok(status) if status.success()) {
            return Ok(());
        }
    }
    let detail = primary
        .err()
        .map(|err| format!("无法启动解压程序：{err}"))
        .unwrap_or_else(|| "解压程序返回失败状态".to_owned());
    Err(format!("解压归档 {} 失败：{detail}", archive.display()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_fips_vectors_and_rejects_tampered_file() {
        let dir = std::env::temp_dir().join(format!("aoidos-echo-sha-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(fs::create_dir_all(&dir).is_ok());

        let file = dir.join("sample.bin");
        assert!(fs::write(&file, b"abc").is_ok());

        // FIPS 180-4 SHA-256("abc")
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_sha256(&file, expected).is_ok());
        assert!(verify_sha256(&file, &"0".repeat(64)).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(not(miri))]
    #[test]
    fn updates_one_sdk_archive_without_removing_sibling_packages() {
        let dir =
            std::env::temp_dir().join(format!("aoidos-echo-sdk-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sdk_root = dir.join("sdk/linux-x64");
        let source = dir.join("source");
        let package = "aoidos-sdk-media-linux-x64";
        let staging_package = source.join(package);
        assert!(fs::create_dir_all(&staging_package).is_ok());
        assert!(fs::create_dir_all(sdk_root.join(package)).is_ok());
        assert!(fs::create_dir_all(sdk_root.join("aoidos-sdk-ggml-linux-x64")).is_ok());
        assert!(fs::create_dir_all(sdk_root.join("aoidos-sdk-llm-worker-linux-x64")).is_ok());
        assert!(fs::write(staging_package.join("version.txt"), "new-media").is_ok());
        assert!(fs::write(sdk_root.join(package).join("version.txt"), "old-media").is_ok());
        assert!(
            fs::write(
                sdk_root.join("aoidos-sdk-ggml-linux-x64/libggml.so"),
                "ggml-intact"
            )
            .is_ok()
        );
        assert!(
            fs::write(
                sdk_root.join("aoidos-sdk-llm-worker-linux-x64/aoidos-llm-worker"),
                "worker-intact"
            )
            .is_ok()
        );
        let archive = dir.join("aoidos-sdk-media-linux-x64.tar.gz");
        let status = Command::new("tar")
            .args(["-czf"])
            .arg(&archive)
            .args(["-C"])
            .arg(&source)
            .arg(package)
            .status();
        assert!(matches!(status, Ok(status) if status.success()));

        assert!(extract_package_atomically(&archive, &sdk_root, package, false).is_ok());
        assert_eq!(
            fs::read_to_string(sdk_root.join(package).join("version.txt"))
                .ok()
                .as_deref(),
            Some("new-media")
        );
        assert_eq!(
            fs::read_to_string(sdk_root.join("aoidos-sdk-ggml-linux-x64/libggml.so"))
                .ok()
                .as_deref(),
            Some("ggml-intact")
        );
        assert_eq!(
            fs::read_to_string(sdk_root.join("aoidos-sdk-llm-worker-linux-x64/aoidos-llm-worker"))
                .ok()
                .as_deref(),
            Some("worker-intact")
        );
        let wrong_source = dir.join("wrong-source");
        let wrong_package = wrong_source.join("unexpected-root");
        assert!(fs::create_dir_all(&wrong_package).is_ok());
        assert!(fs::write(wrong_package.join("data.txt"), "bad-archive").is_ok());
        let wrong_archive = dir.join("wrong-root.tar.gz");
        let wrong_status = Command::new("tar")
            .args(["-czf"])
            .arg(&wrong_archive)
            .args(["-C"])
            .arg(&wrong_source)
            .arg("unexpected-root")
            .status();
        assert!(matches!(wrong_status, Ok(status) if status.success()));
        assert!(extract_package_atomically(&wrong_archive, &sdk_root, package, false).is_err());
        assert_eq!(
            fs::read_to_string(sdk_root.join(package).join("version.txt"))
                .ok()
                .as_deref(),
            Some("new-media")
        );
        assert!(
            FileLock::acquire(
                &sdk_root.join(".aoidos-sdk-media-linux-x64.fetch.lock"),
                Duration::ZERO,
            )
            .is_ok()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_and_validates_optional_known_package_entries() {
        let lock = r#"
sdk_version = "0.1.0"
abi_major = 1

[media.linux-x64]
filename = "aoidos-sdk-media-linux-x64.tar.gz"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"

[ggml.linux-x64]
filename = "aoidos-sdk-ggml-linux-x64.tar.gz"
sha256 = "1111111111111111111111111111111111111111111111111111111111111111"
"#;
        let parsed = parse_package_lock(lock);
        assert!(
            matches!(parsed, Ok(entries) if entries.get(&(SdkPackage::Ggml, SdkTarget::LinuxX64)).is_some_and(|entry| entry.filename == "aoidos-sdk-ggml-linux-x64.tar.gz"))
        );
        let malformed = lock.replace("aoidos-sdk-ggml-linux-x64.tar.gz", "wrong-name.tar.gz");
        assert!(parse_package_lock(&malformed).is_err());
    }
}
