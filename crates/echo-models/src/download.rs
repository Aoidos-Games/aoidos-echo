//! 使用系统 `curl` 续传模型权重，按锁定的字节长度和 SHA-256 校验后再发布。

use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;

use sha2::{Digest as _, Sha256};

use crate::{ModelMirror, ModelSpec, publish_model_without_replace};

/// 下载、中断恢复与完整性校验的失败原因。
#[derive(Debug)]
pub enum DownloadError {
    InvalidSpec,
    InvalidSource,
    Busy,
    Io(io::Error),
    Transfer {
        status: ExitStatus,
        http_status: Option<u16>,
        detail: String,
    },
    Incomplete {
        expected: u64,
        received: u64,
    },
    SizeMismatch {
        expected: u64,
        actual: u64,
    },
    DigestMismatch {
        expected: String,
        actual: String,
    },
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec => write!(f, "模型条目缺少有效的文件名、长度或 SHA-256"),
            Self::InvalidSource => write!(f, "模型源必须是 HTTP 或 HTTPS 下载地址"),
            Self::Busy => write!(f, "相同模型权重已有下载任务正在运行"),
            Self::Io(err) => write!(f, "{err}"),
            Self::Transfer {
                status,
                http_status,
                detail,
            } => {
                write!(f, "curl 下载失败（{status}")?;
                if let Some(code) = http_status {
                    write!(f, "，HTTP {code}")?;
                }
                write!(f, "）{detail}")
            }
            Self::Incomplete { expected, received } => {
                write!(
                    f,
                    "镜像仅返回到第 {received} 字节（共 {expected} 字节），可再次运行命令续传"
                )
            }
            Self::SizeMismatch { expected, actual } => {
                write!(
                    f,
                    "模型长度不匹配（期望 {expected} 字节，实际 {actual} 字节）"
                )
            }
            Self::DigestMismatch { expected, actual } => {
                write!(f, "模型 SHA-256 不匹配（期望 {expected}，实际 {actual}）")
            }
        }
    }
}

impl std::error::Error for DownloadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for DownloadError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl ModelSpec {
    /// 返回条目是否包含用于验证下载内容的长度与 SHA-256。
    #[must_use]
    pub fn has_download_metadata(&self) -> bool {
        self.size_bytes != 0
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && self.sha256.bytes().any(|b| b != b'0')
    }
}

struct DownloadLock(File);

impl Drop for DownloadLock {
    fn drop(&mut self) {
        // 显式解锁，避免其他线程并发 spawn 时短暂继承的句柄延迟释放。
        let _ = self.0.unlock();
    }
}

/// 下载清单锁定的模型权重，并返回已校验的本地路径。
///
/// 暂存文件按摘要命名，可跨镜像续传。只在长度与摘要吻合时发布到模型目录。
///
/// # Errors
///
/// 条目或模型源无效、同一权重正在下载、系统 `curl` 不可用、传输失败、
/// 校验失败或文件操作失败时返回错误。传输中断后保留可续传的部分文件。
pub fn download_model(
    spec: &ModelSpec,
    mirror: &ModelMirror,
    models_dir: &Path,
) -> Result<PathBuf, DownloadError> {
    let filename = &spec.filename;
    if filename.is_empty()
        || matches!(filename.as_str(), "." | "..")
        || filename.ends_with('.')
        || !filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        || !spec.has_download_metadata()
    {
        return Err(DownloadError::InvalidSpec);
    }

    match mirror {
        ModelMirror::CustomBaseUrl(base) => ModelMirror::validate_custom_base_url(base),
        ModelMirror::CustomUrlTemplate(template) => {
            ModelMirror::validate_custom_url_template(template)
        }
        _ => Ok(()),
    }
    .map_err(|_| DownloadError::InvalidSource)?;
    let url = spec.download_url(mirror);

    let target = spec.local_path(models_dir);
    if let Some(size) = regular_file_size(&target)? {
        verify_file(&target, size, spec)?;
        return Ok(target);
    }

    let digest = spec.sha256.to_ascii_lowercase();
    let staging_dir = models_dir.join(".downloads");
    fs::create_dir_all(&staging_dir)?;
    let lock_path = staging_dir.join(format!("{digest}.lock"));
    let _ = regular_file_size(&lock_path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    let _lock = match lock.try_lock() {
        Ok(()) => DownloadLock(lock),
        Err(TryLockError::WouldBlock) => return Err(DownloadError::Busy),
        Err(TryLockError::Error(err)) => return Err(err.into()),
    };

    // 保留锁文件，让后续进程与已打开该文件的进程互斥。
    if let Some(size) = regular_file_size(&target)? {
        verify_file(&target, size, spec)?;
        return Ok(target);
    }
    let part = staging_dir.join(format!("{digest}.part"));
    let mut offset = regular_file_size(&part)?.unwrap_or(0);
    if offset > spec.size_bytes {
        fs::remove_file(&part)?;
        offset = 0;
    }
    if offset < spec.size_bytes {
        transfer(&url, &part, offset, spec.size_bytes)?;
    }

    let size = regular_file_size(&part)?.unwrap_or(0);
    match verify_file(&part, size, spec) {
        Ok(()) => {}
        Err(err @ (DownloadError::SizeMismatch { .. } | DownloadError::DigestMismatch { .. })) => {
            if regular_file_size(&part)?.is_some() {
                fs::remove_file(&part)?;
            }
            return Err(err);
        }
        Err(err) => return Err(err),
    }
    File::options().write(true).open(&part)?.sync_all()?;

    match publish_model_without_replace(&part, &target) {
        Ok(()) => Ok(target),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let size = regular_file_size(&target)?.ok_or(err)?;
            verify_file(&target, size, spec)?;
            fs::remove_file(&part)?;
            Ok(target)
        }
        Err(err) => Err(err.into()),
    }
}

fn regular_file_size(path: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata.len())),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("模型路径必须是普通文件：{}", path.display()),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn verify_file(path: &Path, size: u64, spec: &ModelSpec) -> Result<(), DownloadError> {
    if size != spec.size_bytes {
        return Err(DownloadError::SizeMismatch {
            expected: spec.size_bytes,
            actual: size,
        });
    }
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 32 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    let digest = hash.finalize();
    let mut actual = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(actual, "{byte:02x}");
    }
    if !actual.eq_ignore_ascii_case(&spec.sha256) {
        return Err(DownloadError::DigestMismatch {
            expected: spec.sha256.clone(),
            actual,
        });
    }
    Ok(())
}

fn transfer(url: &str, part: &Path, mut offset: u64, size: u64) -> Result<(), DownloadError> {
    loop {
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(offset == 0)
            .create(true)
            .open(part)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut curl = Command::new("curl");
        curl.args([
            "--disable",
            "--globoff",
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--proto",
            "=http,https",
            "--proto-redir",
            if url.starts_with("https://") {
                "=https"
            } else {
                "=http,https"
            },
            "--connect-timeout",
            "15",
            "--speed-limit",
            "1",
            "--speed-time",
            "30",
            "--max-filesize",
        ])
        .arg(size.to_string())
        .args(["--write-out", "%{stderr}\n%{http_code}"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if offset != 0 {
            curl.arg("--continue-at").arg(offset.to_string());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            curl.creation_flags(0x0800_0000);
        }
        let mut child = curl
            .arg("--url")
            .arg(url)
            .spawn()
            .map_err(|err| io::Error::new(err.kind(), format!("无法运行系统 curl：{err}")))?;
        let limit = (size - offset).saturating_add(1);
        // 由持锁进程写入，主进程被终止后 curl 无法再改变暂存文件。
        let (copied, status, diagnostics) = thread::scope(|scope| {
            let stderr = child.stderr.take();
            let diagnostics = scope.spawn(move || -> io::Result<Vec<u8>> {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = stderr {
                    pipe.read_to_end(&mut bytes)?;
                }
                Ok(bytes)
            });
            let copied = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("无法获取 curl stdout 管道"))
                .and_then(|pipe| io::copy(&mut pipe.take(limit), &mut file));
            if !copied.as_ref().is_ok_and(|count| *count <= size - offset) {
                let _ = child.kill();
            }
            let status = child.wait()?;
            let diagnostics = diagnostics
                .join()
                .map_err(|_| io::Error::other("curl stderr 读取线程异常退出"))??;
            Ok::<_, io::Error>((copied?, status, diagnostics))
        })?;
        let diagnostics = String::from_utf8_lossy(&diagnostics);
        let (detail, code) = diagnostics.rsplit_once('\n').unwrap_or((&diagnostics, ""));
        let http_status = code.parse().ok().filter(|code| *code != 0);
        let actual = offset.saturating_add(copied);
        if actual > size {
            drop(file);
            fs::remove_file(part)?;
            return Err(DownloadError::SizeMismatch {
                expected: size,
                actual,
            });
        }
        if offset != 0 && matches!(http_status, Some(200 | 416)) {
            // 源忽略或拒绝 Range 时，用完整请求重建暂存文件。
            offset = 0;
            continue;
        }
        let expected_status = if offset == 0 { 200 } else { 206 };
        if http_status == Some(expected_status) && status.success() {
            // 镜像可用 206 返回请求区间的子集，保留有效前缀供下次续传。
            if offset != 0 && actual < size {
                return Err(DownloadError::Incomplete {
                    expected: size,
                    received: actual,
                });
            }
            return Ok(());
        }
        if http_status != Some(expected_status) && actual > offset {
            file.set_len(offset)?;
        }
        return Err(DownloadError::Transfer {
            status,
            http_status,
            detail: detail.trim().to_owned(),
        });
    }
}

#[cfg(all(test, not(miri)))]
mod tests;
