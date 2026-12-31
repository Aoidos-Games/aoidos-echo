//! 使用系统 `curl` 续传模型权重，按锁定的字节长度和 SHA-256 校验后再发布。

use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use sha2::{Digest as _, Sha256};

use crate::{ModelMirror, ModelSpec, publish_model_without_replace, try_model_download_lock};

/// 下载、中断恢复与完整性校验的失败原因。
#[derive(Debug)]
pub enum DownloadError {
    InvalidSpec,
    InvalidSource,
    Busy,
    Paused {
        received: u64,
    },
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
            Self::Paused { received } => write!(f, "模型下载已暂停（已接收 {received} 字节）"),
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

/// 可在线程间共享的下载暂停开关；暂停保留 `.part`，再次启动时自动续传。
#[derive(Debug, Clone, Default)]
pub struct DownloadControl(Arc<AtomicBool>);

impl DownloadControl {
    /// 请求暂停当前下载。
    pub fn pause(&self) {
        self.0.store(true, Ordering::Release);
    }
    /// 清除暂停标记，供恢复任务使用。
    pub fn resume(&self) {
        self.0.store(false, Ordering::Release);
    }
    /// 返回当前是否处于暂停状态。
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// 下载进度快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub received: u64,
    pub total: u64,
}

#[cfg(test)]
mod control_tests {
    use super::DownloadControl;

    #[test]
    fn download_control_pause_and_resume_are_shared_across_clones() {
        let control = DownloadControl::default();
        let worker = control.clone();
        assert!(!worker.is_paused());
        control.pause();
        assert!(worker.is_paused());
        worker.resume();
        assert!(!control.is_paused());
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
    download_model_with_progress(
        spec,
        mirror,
        models_dir,
        &DownloadControl::default(),
        |_| {},
    )
}

/// 带暂停控制和进度通知的可续传模型下载。
pub fn download_model_with_progress(
    spec: &ModelSpec,
    mirror: &ModelMirror,
    models_dir: &Path,
    control: &DownloadControl,
    mut progress: impl FnMut(DownloadProgress),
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
    let _lock = try_model_download_lock(&lock_path)?.ok_or(DownloadError::Busy)?;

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
        transfer(&url, &part, offset, spec.size_bytes, control, &mut progress)?;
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

fn transfer(
    url: &str,
    part: &Path,
    mut offset: u64,
    size: u64,
    control: &DownloadControl,
    progress: &mut impl FnMut(DownloadProgress),
) -> Result<(), DownloadError> {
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
        let mut child = aoidos_platform::spawn_background(curl.arg("--url").arg(url))
            .map_err(|err| io::Error::new(err.kind(), format!("无法运行系统 curl：{err}")))?;
        let limit = (size - offset).saturating_add(1);
        // 由持锁进程写入，主进程被终止后 curl 无法再改变暂存文件。
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let child = Mutex::new(child);
        let pause_observed = AtomicBool::new(false);
        let (copied, status, diagnostics, paused) = thread::scope(|scope| {
            let (finish, finished) = mpsc::channel::<()>();
            let observed_pause = &pause_observed;
            let watched_child = &child;
            let watchdog = scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    finished.recv_timeout(std::time::Duration::from_millis(25))
                {
                    if control.is_paused() {
                        observed_pause.store(true, Ordering::Release);
                        if let Ok(mut process) = watched_child.lock() {
                            let _ = process.kill();
                        }
                        break;
                    }
                }
            });
            let diagnostics = scope.spawn(move || -> io::Result<Vec<u8>> {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = stderr {
                    pipe.read_to_end(&mut bytes)?;
                }
                Ok(bytes)
            });
            let copied = stdout
                .ok_or_else(|| io::Error::other("无法获取 curl stdout 管道"))
                .and_then(|mut pipe| {
                    let mut received = 0_u64;
                    let mut buffer = [0_u8; 64 * 1024];
                    loop {
                        if control.is_paused() {
                            pause_observed.store(true, Ordering::Release);
                            break;
                        }
                        let allowance =
                            limit.saturating_sub(received).min(buffer.len() as u64) as usize;
                        if allowance == 0 {
                            break;
                        }
                        let count = pipe.read(&mut buffer[..allowance])?;
                        if count == 0 {
                            break;
                        }
                        file.write_all(&buffer[..count])?;
                        received = received.saturating_add(count as u64);
                        progress(DownloadProgress {
                            received: offset.saturating_add(received),
                            total: size,
                        });
                    }
                    Ok(received)
                });
            // 先退出观察线程，再回收 curl，避免暂停请求触及已经结束的进程。
            drop(finish);
            watchdog
                .join()
                .map_err(|_| io::Error::other("curl 暂停监视线程异常退出"))?;
            let paused = pause_observed.load(Ordering::Acquire);
            let mut child = child
                .lock()
                .map_err(|_| io::Error::other("curl 进程句柄不可用"))?;
            if paused || !copied.as_ref().is_ok_and(|count| *count <= size - offset) {
                let _ = child.kill();
            }
            let status = child.wait()?;
            let diagnostics = diagnostics
                .join()
                .map_err(|_| io::Error::other("curl stderr 读取线程异常退出"))??;
            Ok::<_, io::Error>((copied?, status, diagnostics, paused))
        })?;
        let (detail, http_status) = parse_curl_status(&diagnostics);
        let actual = offset.saturating_add(copied);
        if paused {
            file.sync_all()?;
            return Err(DownloadError::Paused { received: actual });
        }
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
            detail: String::from_utf8_lossy(detail).trim().to_owned(),
        });
    }
}

// curl 将状态码追加到 stderr 的最后一行。失败时才需要解码前面的本地化诊断。
fn parse_curl_status(diagnostics: &[u8]) -> (&[u8], Option<u16>) {
    let Some((detail, code)) = diagnostics.rsplit_once(|&byte| byte == b'\n') else {
        return (diagnostics, None);
    };
    let status = std::str::from_utf8(code)
        .ok()
        .and_then(|text| text.parse().ok())
        .filter(|&code| code != 0);
    (detail, status)
}

#[test]
fn curl_status_uses_only_the_final_line_and_preserves_diagnostic_bytes() {
    assert_eq!(parse_curl_status(b"\n206"), (&b""[..], Some(206)));
    assert_eq!(
        parse_curl_status(b"\xff\nline\n416"),
        (&b"\xff\nline"[..], Some(416))
    );
    for code in [b"000".as_slice(), b"", b"\xff"] {
        let input = [b"failure\n".as_slice(), code].concat();
        assert_eq!(parse_curl_status(&input), (&b"failure"[..], None));
    }
    assert_eq!(parse_curl_status(b"error"), (&b"error"[..], None));
}

#[cfg(all(test, not(miri)))]
mod tests;
