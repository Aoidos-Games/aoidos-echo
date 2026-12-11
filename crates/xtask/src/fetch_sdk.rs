//! `sdk-lock.toml` 校验、SHA-256 摘要验证与 `.toolchain/sdk/` 原子解压逻辑。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use aoidos_media::{SdkLock, SdkRuntimeLayout, SdkTarget};
use aoidos_platform::host::HostOs;
use aoidos_xtask::Result;
use aoidos_xtask::paths::Project;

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
        verify_file_sha256(&archive_path, &artifact.sha256)?;
        extract_package_atomically(&archive_path, &sdk_root, &expected_root, is_zip)?;
        println!(
            "[xtask] 已校验并解压 {} -> {}",
            archive_path.display(),
            sdk_root.join(expected_root).display()
        );
        return Ok(());
    }

    if package_requested || base_url.is_some() {
        let release_base = base_url.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "https://github.com/Aoidos-Games/aoidos-sdk/releases/download/v{}",
                lock.sdk_version
            )
        });
        let downloads_dir = project.root().join(".toolchain").join("downloads");
        fs::create_dir_all(&downloads_dir)?;
        let staged_archive =
            downloads_dir.join(format!("{}.part-{}", artifact.filename, std::process::id()));
        let _ = fs::remove_file(&staged_archive);
        let url = format!(
            "{}/{}",
            release_base.trim_end_matches('/'),
            artifact.filename
        );

        let status = match Command::new("curl")
            .args(["-fsSL", "-o"])
            .arg(&staged_archive)
            .arg(&url)
            .status()
        {
            Ok(status) => status,
            Err(err) => {
                let _ = fs::remove_file(&staged_archive);
                return Err(format!("调用 curl 下载 {url} 失败：{err}").into());
            }
        };
        if !status.success() {
            let _ = fs::remove_file(&staged_archive);
            return Err(format!("下载 {url} 失败（退出码 {:?}）", status.code()).into());
        }

        if let Err(err) = verify_file_sha256(&staged_archive, &artifact.sha256) {
            let _ = fs::remove_file(&staged_archive);
            return Err(err);
        }
        if let Err(err) =
            extract_package_atomically(&staged_archive, &sdk_root, &expected_root, is_zip)
        {
            let _ = fs::remove_file(&staged_archive);
            return Err(err);
        }
        let _ = fs::remove_file(&staged_archive);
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

/// 校验文件真实 SHA-256 摘要是否与预期一致；不匹配时返回可读错误且不修改目标目录。
pub(crate) fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result {
    let actual = sha256_file_hex(path)?;
    if !actual.eq_ignore_ascii_case(expected_hex) {
        return Err(format!(
            "归档 {} SHA-256 校验失败：预期 {expected_hex}，实际 {actual}",
            path.display()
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
    let _lock = PackageLock::acquire(&lock_path)?;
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

struct PackageLock(File);

impl PackageLock {
    fn acquire(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(fs::TryLockError::WouldBlock) => Err(format!(
                "SDK package 正在被另一个 fetch-sdk 进程更新：{}",
                path.display()
            )
            .into()),
            Err(fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }
}

impl Drop for PackageLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// 纯标准库 FIPS 180-4 SHA-256 流式计算（零外部 crate 依赖）。
pub(crate) fn sha256_file_hex(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut state = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        state.update(&buf[..n]);
    }
    Ok(state.finalize_hex())
}

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    const fn new() -> Self {
        Self {
            h: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
        while !data.is_empty() {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = String::with_capacity(64);
        for word in self.h {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0_u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for (&k, &wi) in Self::K.iter().zip(&w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let vals = [a, b, c, d, e, f, g, h];
        for (slot, delta) in self.h.iter_mut().zip(vals) {
            *slot = slot.wrapping_add(delta);
        }
    }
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
        assert!(verify_file_sha256(&file, expected).is_ok());
        assert!(verify_file_sha256(&file, &"0".repeat(64)).is_err());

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
            PackageLock::acquire(&sdk_root.join(".aoidos-sdk-media-linux-x64.fetch.lock")).is_ok()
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
