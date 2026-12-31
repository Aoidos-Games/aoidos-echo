//! 双独立 AI Sidecar 子进程托管与带期限的 IPC 客户端。
//!
//! stdout/stderr 与 stdin 分别由后台线程排空和写入，使调用端等待响应或管道写入时都能
//! 使用同一个单调时钟截止期限；超时会终止并回收当前进程，避免迟到帧污染后续请求。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read as _};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{
    Frame, FrameType, IpcError, WorkerKind, encode_pcm_f32_le, read_frame, validate_payload_len,
    write_frame,
};

/// 握手能力查询的默认响应期限。
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// 默认心跳间隔；调用方可在空闲期间按此频率调用 [`SidecarClient::ping`].
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// Ping/Pong 默认必须在此期限内完成。
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(3);
/// ASR 音频块默认期限，包含可能发生的首次模型初始化。
pub const AUDIO_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// 翻译批次默认期限，包含可能发生的首次模型初始化。
pub const TRANSLATE_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// 优雅关闭等待期限。
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_STDERR_LOG_LINES: usize = 128;
const MAX_STDERR_LINE_BYTES: usize = 16 * 1024;

enum WriterCommand {
    Write {
        frame: Frame,
        completed: Option<SyncSender<Result<(), IpcError>>>,
    },
}

/// 托管单个独立 AI Sidecar 进程的 IPC 客户端。
pub struct SidecarClient {
    kind: WorkerKind,
    child: Arc<Mutex<Child>>,
    writer: Arc<Mutex<Option<SyncSender<WriterCommand>>>>,
    frames: Option<Receiver<Result<Option<Frame>, IpcError>>>,
    stderr_logs: Arc<Mutex<VecDeque<String>>>,
    writer_thread: Option<JoinHandle<()>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    cancelled: Arc<AtomicBool>,
    exited: bool,
}

/// 允许控制线程抢占阻塞等候推理响应的独立子进程。
#[derive(Clone)]
pub struct SidecarCancellation {
    child: Arc<Mutex<Child>>,
    writer: Arc<Mutex<Option<SyncSender<WriterCommand>>>>,
    cancelled: Arc<AtomicBool>,
}

impl SidecarCancellation {
    /// 尝试发送协议支持的取消帧，再终止同步运行中的 Worker。
    pub fn cancel(&self) {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(writer) = self.writer.lock()
            && let Some(writer) = writer.as_ref()
        {
            let _ = writer.try_send(WriterCommand::Write {
                frame: Frame {
                    frame_type: FrameType::CancelJob,
                    payload: Vec::new(),
                },
                completed: None,
            });
        }
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
        }
    }

    /// 检查控制线程是否已请求取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

impl std::fmt::Debug for SidecarClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidecarClient")
            .field("kind", &self.kind)
            .field("exited", &self.exited)
            .finish_non_exhaustive()
    }
}

impl SidecarClient {
    /// 启动指定可执行路径的 Sidecar 子进程并建立二进制帧 IPC 管道。
    pub fn spawn(kind: WorkerKind, binary_path: &Path) -> Result<Self, IpcError> {
        Self::spawn_with_args(kind, binary_path, &[])
    }

    /// 启动 Worker 并原样传入本地模型路径与推理参数。
    pub fn spawn_with_args(
        kind: WorkerKind,
        binary_path: &Path,
        args: &[OsString],
    ) -> Result<Self, IpcError> {
        Self::spawn_with_args_and_env(kind, binary_path, args, &[])
    }

    /// 启动 Worker 并仅向该子进程设置额外环境变量。
    pub fn spawn_with_args_and_env(
        kind: WorkerKind,
        binary_path: &Path,
        args: &[OsString],
        envs: &[(OsString, OsString)],
    ) -> Result<Self, IpcError> {
        let mut cmd = Command::new(binary_path);
        cmd.args(args)
            .envs(envs.iter().cloned())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = aoidos_platform::spawn_background(&mut cmd)?;
        let Some(stdin) = child.stdin.take() else {
            terminate_child(&mut child);
            return Err(std::io::Error::other("无法获取 Sidecar stdin 管道").into());
        };
        let Some(stdout) = child.stdout.take() else {
            terminate_child(&mut child);
            return Err(std::io::Error::other("无法获取 Sidecar stdout 管道").into());
        };
        let Some(stderr) = child.stderr.take() else {
            terminate_child(&mut child);
            return Err(std::io::Error::other("无法获取 Sidecar stderr 管道").into());
        };

        let child = Arc::new(Mutex::new(child));
        let (writer_tx, writer_rx) = mpsc::sync_channel(1);
        let writer_thread = match thread::Builder::new()
            .name(format!("echo-{:?}-stdin", kind).to_ascii_lowercase())
            .spawn(move || writer_loop(stdin, writer_rx))
        {
            Ok(handle) => handle,
            Err(error) => {
                terminate_shared_child(&child);
                return Err(error.into());
            }
        };
        let writer = Arc::new(Mutex::new(Some(writer_tx)));

        let (frame_tx, frames) = mpsc::sync_channel(1);
        let stdout_thread = match thread::Builder::new()
            .name(format!("echo-{:?}-stdout", kind).to_ascii_lowercase())
            .spawn(move || stdout_loop(stdout, frame_tx))
        {
            Ok(handle) => handle,
            Err(error) => {
                close_writer_sender(&writer);
                terminate_shared_child(&child);
                join_if_finished(writer_thread);
                return Err(error.into());
            }
        };

        let stderr_logs = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LOG_LINES)));
        let logs_bg = Arc::clone(&stderr_logs);
        let stderr_thread = match thread::Builder::new()
            .name(format!("echo-{:?}-stderr", kind).to_ascii_lowercase())
            .spawn(move || stderr_loop(stderr, logs_bg))
        {
            Ok(handle) => handle,
            Err(error) => {
                drop(frames);
                close_writer_sender(&writer);
                terminate_shared_child(&child);
                join_if_finished(writer_thread);
                join_if_finished(stdout_thread);
                return Err(error.into());
            }
        };

        Ok(Self {
            kind,
            child,
            writer,
            frames: Some(frames),
            stderr_logs,
            writer_thread: Some(writer_thread),
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            cancelled: Arc::new(AtomicBool::new(false)),
            exited: false,
        })
    }

    #[must_use]
    pub const fn kind(&self) -> WorkerKind {
        self.kind
    }

    /// 返回可从另一线程终止 Worker 的控制句柄。
    #[must_use]
    pub fn cancellation_handle(&self) -> SidecarCancellation {
        SidecarCancellation {
            child: Arc::clone(&self.child),
            writer: Arc::clone(&self.writer),
            cancelled: Arc::clone(&self.cancelled),
        }
    }

    /// 返回最近 128 条有效 UTF-8 日志。单行超过 16 KiB（不含行尾）时跳过整行。
    #[must_use]
    pub fn recent_stderr_logs(&self) -> Vec<String> {
        self.stderr_logs
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 发送 `ControlHello` 握手帧并读取 Worker 返回的 JSON 能力描述。
    pub fn hello(&mut self) -> Result<String, IpcError> {
        self.hello_with_timeout(HELLO_TIMEOUT)
    }

    /// 发送握手帧，并允许调用方覆盖默认期限。
    pub fn hello_with_timeout(&mut self, timeout: Duration) -> Result<String, IpcError> {
        self.request(
            FrameType::ControlHello,
            Vec::new(),
            FrameType::ControlHello,
            timeout,
        )
        .map(String::from_utf8_lossy_owned)
    }

    /// 发送心跳 `Ping` 帧并校验 `Pong` 载荷往返一致。
    pub fn ping(&mut self, nonce: &[u8]) -> Result<Vec<u8>, IpcError> {
        self.ping_with_timeout(nonce, HEARTBEAT_TIMEOUT)
    }

    /// 执行带响应期限的心跳；超时会终止当前 Worker 会话。
    pub fn ping_with_timeout(
        &mut self,
        nonce: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, IpcError> {
        self.check_request(nonce.len())?;
        let reply = self.request(FrameType::Ping, nonce.to_vec(), FrameType::Pong, timeout)?;
        if reply != nonce {
            self.fail_session();
            return Err(IpcError::HeartbeatMismatch);
        }
        Ok(reply)
    }

    /// 向 `aoidos-asr-worker` 发送 16kHz Mono `f32` PCM 块并读取 `AsrSegment` 响应。
    pub fn send_audio_pcm_16k(&mut self, samples: &[f32]) -> Result<String, IpcError> {
        self.send_audio_pcm_16k_with_timeout(samples, AUDIO_REQUEST_TIMEOUT)
    }

    /// 发送 ASR 音频块，并允许覆盖包含模型初始化时间的默认期限。
    pub fn send_audio_pcm_16k_with_timeout(
        &mut self,
        samples: &[f32],
        timeout: Duration,
    ) -> Result<String, IpcError> {
        self.check_request(std::mem::size_of_val(samples))?;
        let payload = encode_pcm_f32_le(samples);
        self.request(
            FrameType::AudioPcmChunk,
            payload,
            FrameType::AsrSegment,
            timeout,
        )
        .map(String::from_utf8_lossy_owned)
    }

    /// 向 `aoidos-llm-worker` 发送批译请求并读取 `TranslateResult` 响应。
    pub fn send_translate_batch(&mut self, request_json: &[u8]) -> Result<String, IpcError> {
        self.send_translate_batch_with_timeout(request_json, TRANSLATE_REQUEST_TIMEOUT)
    }

    /// 发送翻译批次，并允许覆盖包含模型初始化时间的默认期限。
    pub fn send_translate_batch_with_timeout(
        &mut self,
        request_json: &[u8],
        timeout: Duration,
    ) -> Result<String, IpcError> {
        self.check_request(request_json.len())?;
        self.request(
            FrameType::TranslateBatch,
            request_json.to_vec(),
            FrameType::TranslateResult,
            timeout,
        )
        .map(String::from_utf8_lossy_owned)
    }

    /// 发送 `CancelJob` 帧中断当前低优先级推理。
    pub fn cancel_job(&mut self) -> Result<(), IpcError> {
        self.send_frame(
            Frame {
                frame_type: FrameType::CancelJob,
                payload: Vec::new(),
            },
            Duration::from_secs(1),
        )
    }

    /// 发送 `Shutdown` 并在有界期限内回收 Worker。
    pub fn shutdown(&mut self) -> Result<(), IpcError> {
        if self.exited {
            return Ok(());
        }
        let _ = self.send_frame(
            Frame {
                frame_type: FrameType::Shutdown,
                payload: Vec::new(),
            },
            Duration::from_millis(250),
        );
        self.close_writer();

        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        let mut exit_result = None;
        while Instant::now() < deadline {
            let status = self
                .child
                .lock()
                .map_err(|_| std::io::Error::other("Sidecar 子进程锁异常"))?
                .try_wait()?;
            if status.is_some() {
                exit_result = Some(Ok(()));
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if exit_result.is_none() {
            let result = self.kill_and_wait();
            exit_result = Some(result);
        }
        self.join_threads();
        self.exited = true;
        exit_result.unwrap_or(Ok(()))
    }

    fn request(
        &mut self,
        req_type: FrameType,
        payload: Vec<u8>,
        expected_reply: FrameType,
        timeout: Duration,
    ) -> Result<Vec<u8>, IpcError> {
        let started = Instant::now();
        self.send_frame(
            Frame {
                frame_type: req_type,
                payload,
            },
            timeout.saturating_sub(started.elapsed()),
        )?;

        let Some(frames) = self.frames.take() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Sidecar stdout 读取线程已关闭",
            )
            .into());
        };
        let reply = loop {
            if self.cancelled.load(Ordering::Acquire) {
                drop(frames);
                self.fail_session();
                return Err(IpcError::Cancelled);
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            match frames.recv_timeout(remaining.min(CANCELLATION_POLL_INTERVAL)) {
                Ok(Ok(Some(reply))) => {
                    self.frames = Some(frames);
                    break reply;
                }
                Ok(Ok(None)) => {
                    drop(frames);
                    self.fail_session();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "Sidecar stdout 在返回响应前关闭",
                    )
                    .into());
                }
                Ok(Err(error)) => {
                    drop(frames);
                    self.fail_session();
                    return Err(error);
                }
                Err(RecvTimeoutError::Timeout) if !remaining.is_zero() => continue,
                Err(RecvTimeoutError::Timeout) => {
                    drop(frames);
                    self.fail_session();
                    return Err(IpcError::Timeout(timeout));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    drop(frames);
                    self.fail_session();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "Sidecar stdout 读取线程已退出",
                    )
                    .into());
                }
            }
        };

        if reply.frame_type != expected_reply {
            if reply.frame_type != FrameType::Error {
                self.fail_session();
            }
            return Err(IpcError::UnexpectedReply {
                expected: expected_reply,
                actual: reply.frame_type,
                detail: String::from_utf8_lossy_owned(reply.payload),
            });
        }
        Ok(reply.payload)
    }

    fn check_request(&self, bytes: usize) -> Result<(), IpcError> {
        // 保持关闭会话的错误优先级。准备载荷时可能收到取消，实际入队前仍须检查。
        self.ensure_running()?;
        validate_payload_len(bytes)
    }

    fn send_frame(&mut self, frame: Frame, timeout: Duration) -> Result<(), IpcError> {
        self.check_request(frame.payload.len())?;
        let (completed_tx, completed_rx) = mpsc::sync_channel(1);
        let command = WriterCommand::Write {
            frame,
            completed: Some(completed_tx),
        };
        let send_result = self
            .writer
            .lock()
            .map_err(|_| std::io::Error::other("Sidecar stdin 锁异常"))?
            .as_ref()
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Sidecar stdin 已关闭")
            })?
            .try_send(command);
        match send_result {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.fail_session();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "Sidecar stdin 写入队列已满",
                )
                .into());
            }
            Err(TrySendError::Disconnected(_)) => {
                self.fail_session();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "Sidecar stdin 写入线程已退出",
                )
                .into());
            }
        }

        let started = Instant::now();
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                self.fail_session();
                return Err(IpcError::Cancelled);
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            match completed_rx.recv_timeout(remaining.min(CANCELLATION_POLL_INTERVAL)) {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(error)) => {
                    self.fail_session();
                    return Err(error);
                }
                Err(RecvTimeoutError::Timeout) if !remaining.is_zero() => continue,
                Err(RecvTimeoutError::Timeout) => {
                    self.fail_session();
                    return Err(IpcError::Timeout(timeout));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.fail_session();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "Sidecar stdin 写入线程未返回状态",
                    )
                    .into());
                }
            }
        }
    }

    fn ensure_running(&self) -> Result<(), IpcError> {
        if self.exited || self.cancelled.load(Ordering::Acquire) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Sidecar 会话已关闭或取消",
            )
            .into());
        }
        Ok(())
    }

    fn fail_session(&mut self) {
        if self.exited {
            return;
        }
        self.close_writer();
        let _ = self.kill_and_wait();
        self.join_threads();
        self.exited = true;
    }

    fn close_writer(&self) {
        close_writer_sender(&self.writer);
    }

    fn kill_and_wait(&self) -> Result<(), IpcError> {
        let mut child = self
            .child
            .lock()
            .map_err(|_| std::io::Error::other("Sidecar 子进程锁异常"))?;
        let _ = child.kill();
        child.wait()?;
        Ok(())
    }

    fn join_threads(&mut self) {
        // 先关闭接收端，解除 stdout 线程在有界队列满时的 send 阻塞。
        self.frames.take();
        if let Some(handle) = self.writer_thread.take() {
            join_if_finished(handle);
        }
        if let Some(handle) = self.stdout_thread.take() {
            join_if_finished(handle);
        }
        if let Some(handle) = self.stderr_thread.take() {
            join_if_finished(handle);
        }
    }
}

fn close_writer_sender(writer: &Arc<Mutex<Option<SyncSender<WriterCommand>>>>) {
    if let Ok(mut writer) = writer.lock() {
        writer.take();
    }
}

fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn terminate_shared_child(child: &Arc<Mutex<Child>>) {
    if let Ok(mut child) = child.lock() {
        terminate_child(&mut child);
    }
}

fn join_if_finished(handle: JoinHandle<()>) {
    // 子进程可能派生继承了 stdout/stderr 的子进程；不让这些管道使主线程无限等待。
    if handle.is_finished() {
        let _ = handle.join();
    }
}

impl Drop for SidecarClient {
    fn drop(&mut self) {
        if !self.exited {
            self.close_writer();
            let _ = self.kill_and_wait();
            self.join_threads();
            self.exited = true;
        }
    }
}

fn writer_loop(mut stdin: ChildStdin, commands: Receiver<WriterCommand>) {
    while let Ok(WriterCommand::Write { frame, completed }) = commands.recv() {
        let result = write_frame(&mut stdin, &frame);
        let failed = result.is_err();
        if let Some(completed) = completed {
            let _ = completed.send(result);
        }
        if failed {
            break;
        }
    }
}

fn stdout_loop(mut stdout: ChildStdout, frames: SyncSender<Result<Option<Frame>, IpcError>>) {
    loop {
        match read_frame(&mut stdout) {
            Ok(Some(frame)) => {
                if frames.send(Ok(Some(frame))).is_err() {
                    break;
                }
            }
            Ok(None) => {
                let _ = frames.send(Ok(None));
                break;
            }
            Err(error) => {
                let _ = frames.send(Err(error));
                break;
            }
        }
    }
}

fn stderr_loop(stderr: std::process::ChildStderr, logs: Arc<Mutex<VecDeque<String>>>) {
    read_stderr_lines(BufReader::new(stderr), &logs);
}

fn read_stderr_lines(mut reader: impl BufRead, logs: &Mutex<VecDeque<String>>) {
    // 上限外只多读 CRLF 两字节。超长记录直接排空，避免阻塞 Worker 的下一次写入。
    const LIMIT: usize = MAX_STDERR_LINE_BYTES + 2;
    let mut line = Vec::with_capacity(LIMIT);
    loop {
        line.clear();
        if matches!(
            reader
                .by_ref()
                .take(LIMIT as u64)
                .read_until(b'\n', &mut line),
            Ok(0) | Err(_)
        ) {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        } else if line.len() == LIMIT {
            if reader.skip_until(b'\n').is_err() {
                break;
            }
            continue;
        }
        if line.len() <= MAX_STDERR_LINE_BYTES
            && let Ok(text) = std::str::from_utf8(&line)
            && let Ok(mut guard) = logs.lock()
        {
            if guard.len() == MAX_STDERR_LOG_LINES {
                guard.pop_front();
            }
            guard.push_back(text.to_owned());
        }
    }
}

#[cfg(test)]
mod stderr_tests {
    use super::*;
    use std::io::Cursor;

    fn capture(input: Vec<u8>) -> VecDeque<String> {
        let logs = Mutex::new(VecDeque::new());
        read_stderr_lines(BufReader::with_capacity(31, Cursor::new(input)), &logs);
        logs.into_inner().unwrap_or_else(|_| panic!("日志锁异常"))
    }

    #[test]
    fn skips_invalid_and_oversized_lines_without_losing_the_next_record() {
        let mut input = b"first\r\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', MAX_STDERR_LINE_BYTES * 2 + 7));
        input.extend_from_slice(b"\n\xffinvalid\nlast-without-newline");
        assert_eq!(capture(input), ["first", "last-without-newline"]);
    }

    #[test]
    fn retains_only_recent_stderr_records() {
        let lines = (0..=MAX_STDERR_LOG_LINES)
            .map(|i| i.to_string())
            .collect::<Vec<_>>();
        assert_eq!(capture(lines.join("\n").into_bytes()), &lines[1..]);
    }

    #[test]
    fn accepts_exact_limit_with_crlf_and_rejects_an_extra_byte() {
        let exact = "a".repeat(MAX_STDERR_LINE_BYTES);
        let input = format!("{exact}\r\n{exact}b\n{exact}c");
        assert_eq!(capture(input.into_bytes()), [exact]);
    }
}

#[cfg(all(test, not(miri)))]
#[test]
fn missing_worker_preserves_spawn_error() -> std::io::Result<()> {
    let missing = std::env::current_exe()?.with_file_name("aoidos-missing-worker-for-test");
    let result = SidecarClient::spawn(WorkerKind::Asr, &missing);
    assert!(
        matches!(result, Err(IpcError::Io(error)) if error.kind()==std::io::ErrorKind::NotFound)
    );
    Ok(())
}

#[cfg(all(test, unix, not(miri)))]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use crate::{FrameType, WorkerKind};

    use super::SidecarClient;

    fn shell_worker(script: &str) -> SidecarClient {
        let args = [OsString::from("-c"), OsString::from(script)];
        SidecarClient::spawn_with_args(WorkerKind::Asr, Path::new("/bin/sh"), &args)
            .unwrap_or_else(|error| panic!("启动测试 Worker 失败：{error}"))
    }

    #[test]
    fn ping_succeeds_when_worker_returns_sdk_pong_frame() {
        // 只接受零载荷 Ping，读取完整帧头后按 SDK 帧格式回送空载荷 Pong。
        let mut worker = shell_worker(
            "dd bs=5 count=1 of=/dev/null 2>/dev/null; printf '\\000\\000\\000\\000\\003'",
        );
        let pong = worker.ping_with_timeout(b"", Duration::from_secs(1));
        assert!(matches!(pong, Ok(payload) if payload.is_empty()));
        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn error_reply_keeps_session_alive_and_replaces_invalid_utf8() {
        let mut worker = shell_worker(
            "dd bs=5 count=1 of=/dev/null 2>/dev/null; printf '\\003\\000\\000\\000\\377a\\377b'; dd bs=5 count=1 of=/dev/null 2>/dev/null; printf '\\000\\000\\000\\000\\003'",
        );
        let reply = worker.hello_with_timeout(Duration::from_secs(2));
        assert!(
            matches!(
                reply,
                Err(crate::IpcError::UnexpectedReply {
                    expected: FrameType::ControlHello,
                    actual: FrameType::Error,
                    ref detail,
                }) if detail == "a\u{fffd}b"
            ),
            "{reply:?}"
        );
        let pong = worker.ping_with_timeout(b"", Duration::from_secs(2));
        assert!(
            matches!(pong, Ok(ref payload) if payload.is_empty()),
            "{pong:?}"
        );
        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn extra_stdout_frames_do_not_deadlock_shutdown() {
        let mut worker = shell_worker(
            "dd bs=5 count=1 of=/dev/null 2>/dev/null; printf '\\000\\000\\000\\000\\003\\000\\000\\000\\000\\003'; dd bs=5 count=1 of=/dev/null 2>/dev/null",
        );
        assert!(
            worker
                .ping_with_timeout(b"", Duration::from_secs(1))
                .is_ok()
        );
        assert!(worker.shutdown().is_ok());
    }

    #[test]
    fn heartbeat_rejects_a_pong_with_a_different_nonce() {
        let mut worker = shell_worker(
            "dd bs=5 count=1 of=/dev/null 2>/dev/null; printf '\\001\\000\\000\\000\\003x'",
        );
        assert!(matches!(
            worker.ping_with_timeout(b"", Duration::from_secs(1)),
            Err(crate::IpcError::HeartbeatMismatch)
        ));
    }

    #[test]
    fn abnormal_exit_is_reported_as_eof_without_waiting_for_timeout() {
        let mut worker = shell_worker("exit 23");
        let started = Instant::now();
        let result = worker.ping_with_timeout(b"", Duration::from_secs(2));
        assert!(result.is_err(), "异常退出应返回 IPC 错误");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "EOF 应立即暴露退出"
        );
    }

    #[test]
    fn hung_worker_response_times_out_and_reaps_session() {
        let mut worker = shell_worker("exec sleep 30");
        let started = Instant::now();
        let result = worker.ping_with_timeout(b"", Duration::from_millis(80));
        assert!(matches!(result, Err(crate::IpcError::Timeout(_))));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "超时应终止挂起进程"
        );
        assert!(
            worker
                .ping_with_timeout(b"", Duration::from_secs(1))
                .is_err()
        );
    }

    #[test]
    fn cancellation_interrupts_response_wait_when_grandchild_holds_stdout() {
        let mut worker =
            shell_worker("sleep 1 0<&0 & dd bs=5 count=1 of=/dev/null 2>/dev/null; exit 0");
        let cancellation = worker.cancellation_handle();
        let cancel_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            cancellation.cancel();
        });

        let started = Instant::now();
        let result = worker.ping_with_timeout(b"", Duration::from_secs(3));
        assert!(matches!(result, Err(crate::IpcError::Cancelled)));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(cancel_thread.join().is_ok());
    }

    #[test]
    fn blocked_stdin_write_obeys_same_deadline() {
        let mut worker = shell_worker("exec sleep 30");
        let payload = vec![0_u8; 2 * 1024 * 1024];
        let started = Instant::now();
        let result = worker.ping_with_timeout(&payload, Duration::from_millis(80));
        assert!(matches!(result, Err(crate::IpcError::Timeout(_))));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "阻塞写入应被期限打断"
        );
    }

    #[test]
    fn cancellation_interrupts_stdin_wait_when_grandchild_holds_pipe() {
        // 异步命令的标准输入可能先被 shell 重定向到 /dev/null，先保存管道再显式传给子进程。
        let mut worker = shell_worker("exec 7<&0; sleep 2 <&7 & printf '%s\\n' pipe-ready >&2");
        let ready_deadline = Instant::now() + Duration::from_secs(1);
        while !worker
            .recent_stderr_logs()
            .iter()
            .any(|line| line == "pipe-ready")
        {
            assert!(Instant::now() < ready_deadline, "后台进程未就绪");
            std::thread::sleep(Duration::from_millis(5));
        }
        let cancellation = worker.cancellation_handle();
        let cancel_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            cancellation.cancel();
        });
        let payload = vec![0_u8; 2 * 1024 * 1024];

        let started = Instant::now();
        let result = worker.ping_with_timeout(&payload, Duration::from_secs(3));
        assert!(
            matches!(result, Err(crate::IpcError::Cancelled)),
            "写入应等到取消，而不是在管道提前关闭时退出：{result:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(cancel_thread.join().is_ok());
    }

    #[test]
    fn unexpected_sdk_frame_does_not_count_as_heartbeat() {
        let mut worker = shell_worker(
            "dd bs=5 count=1 of=/dev/null 2>/dev/null; printf '\\000\\000\\000\\000\\021'",
        );
        let result = worker.ping_with_timeout(b"", Duration::from_secs(1));
        assert!(matches!(
            result,
            Err(crate::IpcError::UnexpectedReply {
                expected: FrameType::Pong,
                actual: FrameType::AsrSegment,
                ..
            })
        ));
        assert!(matches!(
            worker.ping_with_timeout(b"", Duration::from_secs(1)),
            Err(crate::IpcError::Io(error))
                if error.kind() == std::io::ErrorKind::BrokenPipe
        ));
    }
}
