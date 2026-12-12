//! 双独立 AI Sidecar（`aoidos-asr-worker` / `aoidos-llm-worker`）子进程托管与 IPC 客户端。
//!
//! - Windows 平台自动附加 `CREATE_NO_WINDOW` 防止弹出控制台黑窗；
//! - 独立后台线程持续排空 `stderr` JSONL 日志至有界环形缓冲，防止管道写满死锁；
//! - `Drop` 时自动优雅终止并回收子进程，避免残留僵尸进程。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{Frame, FrameType, IpcError, WorkerKind, encode_pcm_f32_le, read_frame, write_frame};

const MAX_STDERR_LOG_LINES: usize = 128;

/// 托管单个独立 AI Sidecar 进程的 IPC 客户端。
pub struct SidecarClient {
    kind: WorkerKind,
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stdout: ChildStdout,
    stderr_logs: Arc<Mutex<VecDeque<String>>>,
    stderr_thread: Option<JoinHandle<()>>,
    cancelled: Arc<AtomicBool>,
    exited: bool,
}

/// 允许控制线程抢占阻塞等候推理响应的独立子进程。
#[derive(Clone)]
pub struct SidecarCancellation {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    cancelled: Arc<AtomicBool>,
}

impl SidecarCancellation {
    /// 尽可能发送取消帧，再终止同步运行中的 Worker。
    pub fn cancel(&self) {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        let stdin = Arc::clone(&self.stdin);
        // 子进程可能已停止读取，写入与终止不共享阻塞路径。
        let _ = thread::Builder::new()
            .name("echo-sidecar-cancel".into())
            .spawn(move || {
                if let Ok(mut stdin) = stdin.try_lock()
                    && let Some(stdin) = stdin.as_mut()
                {
                    let _ = write_frame(
                        stdin,
                        &Frame {
                            frame_type: FrameType::CancelJob,
                            payload: Vec::new(),
                        },
                    );
                }
            });
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
        }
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
        let mut cmd = Command::new(binary_path);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // CREATE_NO_WINDOW = 0x0800_0000，避免桌面端弹出 Sidecar 控制台黑窗
            cmd.creation_flags(0x0800_0000);
        }

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("无法获取 Sidecar stdin 管道"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("无法获取 Sidecar stdout 管道"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("无法获取 Sidecar stderr 管道"))?;

        let stderr_logs = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LOG_LINES)));
        let logs_bg = Arc::clone(&stderr_logs);
        let stderr_thread = thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut guard) = logs_bg.lock() {
                    if guard.len() >= MAX_STDERR_LOG_LINES {
                        guard.pop_front();
                    }
                    guard.push_back(line);
                }
            }
        });

        Ok(Self {
            kind,
            child: Arc::new(Mutex::new(child)),
            stdin: Arc::new(Mutex::new(Some(stdin))),
            stdout,
            stderr_logs,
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
            stdin: Arc::clone(&self.stdin),
            cancelled: Arc::clone(&self.cancelled),
        }
    }

    /// 返回当前已收集的最近 `stderr` JSONL 日志快照。
    #[must_use]
    pub fn recent_stderr_logs(&self) -> Vec<String> {
        self.stderr_logs
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 发送 `ControlHello` 握手帧并读取 Worker 返回的 JSON 能力描述。
    pub fn hello(&mut self) -> Result<String, IpcError> {
        let reply = self.request(FrameType::ControlHello, Vec::new(), FrameType::ControlHello)?;
        Ok(String::from_utf8_lossy(&reply).into_owned())
    }

    /// 发送心跳 `Ping` 帧并校验 `Pong` 载荷往返一致。
    pub fn ping(&mut self, nonce: &[u8]) -> Result<Vec<u8>, IpcError> {
        self.request(FrameType::Ping, nonce.to_vec(), FrameType::Pong)
    }

    /// 向 `aoidos-asr-worker` 发送 16kHz Mono `f32` PCM 块并读取 `AsrSegment` 响应。
    pub fn send_audio_pcm_16k(&mut self, samples: &[f32]) -> Result<String, IpcError> {
        let payload = encode_pcm_f32_le(samples);
        let reply = self.request(FrameType::AudioPcmChunk, payload, FrameType::AsrSegment)?;
        Ok(String::from_utf8_lossy(&reply).into_owned())
    }

    /// 向 `aoidos-llm-worker` 发送批译请求并读取 `TranslateResult` 响应。
    pub fn send_translate_batch(&mut self, request_json: &[u8]) -> Result<String, IpcError> {
        let reply = self.request(
            FrameType::TranslateBatch,
            request_json.to_vec(),
            FrameType::TranslateResult,
        )?;
        Ok(String::from_utf8_lossy(&reply).into_owned())
    }

    /// 发送 `CancelJob` 帧中断当前进行中的低优先级推理（用于 Seek 抢占重置）。
    pub fn cancel_job(&mut self) -> Result<(), IpcError> {
        self.send_only(FrameType::CancelJob, Vec::new())
    }

    /// 发送 `Shutdown` 帧并等待子进程干净退出。
    pub fn shutdown(&mut self) -> Result<(), IpcError> {
        if self.exited {
            return Ok(());
        }
        let _ = self.send_only(FrameType::Shutdown, Vec::new());
        // 关闭 stdin 触发对端 EOF
        drop(
            self.stdin
                .lock()
                .map_err(|_| std::io::Error::other("Sidecar stdin 锁异常"))?
                .take(),
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            {
                let mut child = self
                    .child
                    .lock()
                    .map_err(|_| std::io::Error::other("Sidecar 子进程锁异常"))?;
                if child.try_wait()?.is_some() {
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    child.wait()?;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        self.exited = true;
        Ok(())
    }

    fn send_only(&mut self, frame_type: FrameType, payload: Vec<u8>) -> Result<(), IpcError> {
        let mut stdin = self
            .stdin
            .lock()
            .map_err(|_| std::io::Error::other("Sidecar stdin 锁异常"))?;
        let stdin = stdin.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Sidecar stdin 已关闭")
        })?;
        write_frame(
            stdin,
            &Frame {
                frame_type,
                payload,
            },
        )
    }

    fn request(
        &mut self,
        req_type: FrameType,
        payload: Vec<u8>,
        expected_reply: FrameType,
    ) -> Result<Vec<u8>, IpcError> {
        self.send_only(req_type, payload)?;
        let Some(reply) = read_frame(&mut self.stdout)? else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Sidecar stdout 在返回响应前关闭",
            )
            .into());
        };
        if reply.frame_type != expected_reply {
            return Err(IpcError::UnexpectedReply {
                expected: expected_reply,
                actual: reply.frame_type,
                detail: String::from_utf8_lossy(&reply.payload).into_owned(),
            });
        }
        Ok(reply.payload)
    }
}

impl Drop for SidecarClient {
    fn drop(&mut self) {
        if !self.exited {
            if let Ok(mut child) = self.child.lock() {
                let _ = child.kill();
                let _ = child.wait();
            }
            if let Ok(mut stdin) = self.stdin.lock() {
                drop(stdin.take());
            }
            if let Some(handle) = self.stderr_thread.take() {
                let _ = handle.join();
            }
            self.exited = true;
        }
    }
}
