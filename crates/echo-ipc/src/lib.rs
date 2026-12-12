//! `echo-ipc`：与 `aoidos-sdk` 双独立 Sidecar（`aoidos-asr-worker` / `aoidos-llm-worker`）
//! 严格对齐的长度前缀二进制帧协议编解码层。
//!
//! 线协议格式：`[u32_le payload_len][u8 frame_type][payload]`（`stdout` 专用于二进制帧，
//! `stderr` 专用于 JSON Lines 诊断日志）。

pub mod client;

pub mod retry;

pub use client::{
    AUDIO_REQUEST_TIMEOUT, HEARTBEAT_INTERVAL, HEARTBEAT_TIMEOUT, HELLO_TIMEOUT,
    SidecarCancellation, SidecarClient, TRANSLATE_REQUEST_TIMEOUT,
};
pub use retry::{RetryPolicy, RetryWait};

use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};

use aoidos_platform::host::executable_name;

/// 与 `aoidos-sdk/workers/common/ipc_framing.hpp` 对齐的 ABI 主版本号。
pub const IPC_ABI_MAJOR: u32 = 1;

/// 单帧最大载荷长度（16 MiB），防止损坏流触发内存溢出。
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

/// 独立 AI Sidecar 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerKind {
    /// Silero VAD + `whisper.cpp` 语音识别进程。
    Asr,
    /// `llama.cpp` / NMT 离线翻译进程。
    Llm,
}

impl WorkerKind {
    /// 返回当前宿主平台对应的可执行文件名（Windows 自动附带 `.exe`）。
    #[must_use]
    pub fn binary_filename(self) -> String {
        match self {
            Self::Asr => executable_name("aoidos-asr-worker"),
            Self::Llm => executable_name("aoidos-llm-worker"),
        }
    }
}

/// 二进制帧类型标识，与 `aoidos-sdk` C++ 侧枚举字节值一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameType {
    ControlHello = 0x01,
    Ping = 0x02,
    Pong = 0x03,
    CancelJob = 0x04,
    Shutdown = 0x05,
    AudioPcmChunk = 0x10,
    AsrSegment = 0x11,
    TranslateBatch = 0x20,
    TranslateResult = 0x21,
    Error = 0xFF,
}

impl TryFrom<u8> for FrameType {
    type Error = IpcError;

    fn try_from(value: u8) -> Result<Self, IpcError> {
        match value {
            0x01 => Ok(Self::ControlHello),
            0x02 => Ok(Self::Ping),
            0x03 => Ok(Self::Pong),
            0x04 => Ok(Self::CancelJob),
            0x05 => Ok(Self::Shutdown),
            0x10 => Ok(Self::AudioPcmChunk),
            0x11 => Ok(Self::AsrSegment),
            0x20 => Ok(Self::TranslateBatch),
            0x21 => Ok(Self::TranslateResult),
            0xFF => Ok(Self::Error),
            other => Err(IpcError::UnknownFrameType(other)),
        }
    }
}

/// 单个长度前缀二进制帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub frame_type: FrameType,
    pub payload: Vec<u8>,
}

/// IPC 协议编解码与子进程通信错误。
#[derive(Debug)]
pub enum IpcError {
    Io(io::Error),
    PayloadTooLarge(usize),
    UnknownFrameType(u8),
    UnalignedPcmBytes(usize),
    UnexpectedReply {
        expected: FrameType,
        actual: FrameType,
        detail: String,
    },
    HeartbeatMismatch,
    Timeout(std::time::Duration),
    Cancelled,
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "IPC I/O 错误：{err}"),
            Self::PayloadTooLarge(len) => {
                write!(f, "IPC 帧载荷超出上限（{len} > {MAX_PAYLOAD_BYTES} 字节）")
            }
            Self::UnknownFrameType(code) => write!(f, "未知 IPC 帧类型：0x{code:02X}"),
            Self::UnalignedPcmBytes(len) => {
                write!(f, "f32 PCM 字节长度未按 4 字节对齐：{len}")
            }
            Self::UnexpectedReply {
                expected,
                actual,
                detail,
            } => write!(
                f,
                "Sidecar 返回非预期帧类型：预期 {expected:?}，实际 {actual:?}（{detail}）"
            ),
            Self::HeartbeatMismatch => write!(f, "Sidecar Pong 载荷与 Ping nonce 不一致"),
            Self::Timeout(timeout) => write!(f, "Sidecar IPC 在 {timeout:?} 内未完成"),
            Self::Cancelled => write!(f, "Sidecar IPC 已取消"),
        }
    }
}

impl Error for IpcError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for IpcError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// 将二进制帧写入输出流并立即刷新。
pub fn write_frame<W: Write>(writer: &mut W, frame: &Frame) -> Result<(), IpcError> {
    if frame.payload.len() > MAX_PAYLOAD_BYTES {
        return Err(IpcError::PayloadTooLarge(frame.payload.len()));
    }
    let len = u32::try_from(frame.payload.len())
        .map_err(|_| IpcError::PayloadTooLarge(frame.payload.len()))?;
    let mut header = [0_u8; 5];
    header[0..4].copy_from_slice(&len.to_le_bytes());
    header[4] = frame.frame_type as u8;
    writer.write_all(&header)?;
    if !frame.payload.is_empty() {
        writer.write_all(&frame.payload)?;
    }
    writer.flush()?;
    Ok(())
}

/// 从输入流读取单个二进制帧；遇到干净 EOF 时返回 `Ok(None)`。
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Frame>, IpcError> {
    let mut header = [0_u8; 5];
    let mut filled = 0;
    while filled < header.len() {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => {
                return Err(IpcError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "IPC 帧头被截断",
                )));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(IpcError::Io(err)),
        }
    }

    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len > MAX_PAYLOAD_BYTES {
        return Err(IpcError::PayloadTooLarge(len));
    }
    let frame_type = FrameType::try_from(header[4])?;
    let mut payload = vec![0_u8; len];
    if len > 0 {
        reader.read_exact(&mut payload)?;
    }
    Ok(Some(Frame {
        frame_type,
        payload,
    }))
}

/// 将 16kHz Mono `f32` PCM 采样编码为小端字节数组供 `AudioPcmChunk` 帧直接透传。
#[must_use]
pub fn encode_pcm_f32_le(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// 将小端字节数组解码为 `f32` PCM 采样切片。
pub fn decode_pcm_f32_le(bytes: &[u8]) -> Result<Vec<f32>, IpcError> {
    if !bytes.len().is_multiple_of(4) {
        return Err(IpcError::UnalignedPcmBytes(bytes.len()));
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&chunk| f32::from_le_bytes(chunk))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn frame_round_trip_matches_wire_format() {
        let original = Frame {
            frame_type: FrameType::Ping,
            payload: b"heartbeat".to_vec(),
        };
        let mut wire = Vec::new();
        assert!(write_frame(&mut wire, &original).is_ok());

        // 4 字节小端长度 (9) + 1 字节帧类型 (0x02) + 9 字节载荷
        assert_eq!(&wire[0..5], &[9, 0, 0, 0, 0x02]);

        let mut cursor = Cursor::new(wire);
        let decoded = match read_frame(&mut cursor) {
            Ok(Some(frame)) => frame,
            other => panic!("预期解码成功，实际：{other:?}"),
        };
        assert_eq!(decoded, original);
        assert!(matches!(read_frame(&mut cursor), Ok(None)));
    }

    #[test]
    fn pcm_f32_round_trip_and_alignment_validation() {
        let samples = [0.0_f32, -0.5, 0.25, 1.0];
        let encoded = encode_pcm_f32_le(&samples);
        let decoded = match decode_pcm_f32_le(&encoded) {
            Ok(v) => v,
            Err(err) => panic!("PCM 解码失败：{err}"),
        };
        assert_eq!(decoded, samples);
        assert!(matches!(
            decode_pcm_f32_le(&[1, 2, 3]),
            Err(IpcError::UnalignedPcmBytes(3))
        ));
    }

    #[test]
    fn worker_kind_uses_host_executable_suffix() {
        let asr = WorkerKind::Asr.binary_filename();
        let llm = WorkerKind::Llm.binary_filename();
        assert!(asr.starts_with("aoidos-asr-worker"));
        assert!(llm.starts_with("aoidos-llm-worker"));
    }
}
