//! 媒体快速指纹（头 64KB + 尾 64KB + 文件大小）与术语表（Glossary）。
//!
//! 本模块保持纯 Rust 与 Miri 隔离兼容，供字幕缓存与 LLM 翻译术语约束使用。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Read, Seek, SeekFrom};

/// 快速指纹采样的头部/尾部字节窗口大小（64 KiB）。
pub const FINGERPRINT_WINDOW_BYTES: usize = 64 * 1024;

/// 媒体文件快速内容指纹（BLAKE3 摘要与文件长度）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaFingerprint {
    pub file_size: u64,
    pub digest_hex: String,
}

impl MediaFingerprint {
    /// 从支持 `Read + Seek` 的媒体源计算“头 64KB + 尾 64KB + 文件大小”快速指纹。
    pub fn compute<R: Read + Seek>(reader: &mut R) -> io::Result<Self> {
        Self::compute_with_window(reader, FINGERPRINT_WINDOW_BYTES)
    }

    fn compute_with_window<R: Read + Seek>(reader: &mut R, window: usize) -> io::Result<Self> {
        let file_size = reader.seek(SeekFrom::End(0))?;
        reader.rewind()?;
        let head_len = file_size.min(window as u64) as usize;
        let tail_len = if file_size > window as u64 { window } else { 0 };
        // 头尾复用一次分配。短于两个窗口的媒体仍按原有顺序对重叠部分采样两次。
        let mut data = vec![0; head_len + tail_len];
        let (head, tail) = data.split_at_mut(head_len);
        reader.read_exact(head)?;
        if !tail.is_empty() {
            reader.seek(SeekFrom::Start(file_size - tail_len as u64))?;
            reader.read_exact(tail)?;
        }
        Ok(Self::from_slices(file_size, head, tail))
    }

    /// 基于文件大小与头/尾字节切片确定性构造指纹（便于纯内存单测）。
    #[must_use]
    pub fn from_slices(file_size: u64, head: &[u8], tail: &[u8]) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&file_size.to_le_bytes());
        hasher.update(head);
        hasher.update(tail);
        Self {
            file_size,
            digest_hex: hasher.finalize().to_hex().to_string(),
        }
    }
}

/// 离线翻译术语表（Glossary），确保系列剧专有名词与人名译法一致。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Glossary {
    entries: BTreeMap<String, String>,
}

impl Glossary {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// 插入一条术语映射（忽略空原文或空译文）。
    pub fn insert(&mut self, source: impl Into<String>, target: impl Into<String>) -> bool {
        let src = source.into();
        let dst = target.into();
        if src.trim().is_empty() || dst.trim().is_empty() {
            return false;
        }
        self.entries.insert(src, dst);
        true
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 渲染为注入 `aoidos-llm-worker` 翻译 Prompt 的术语约束片段。
    #[must_use]
    pub fn format_prompt_block(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut out = String::from("Glossary (use exact translations):\n");
        for (src, dst) in &self.entries {
            let _ = writeln!(out, "- {src} => {dst}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn fingerprint_distinguishes_tail_changes_on_large_streams() {
        // 快速模式仍覆盖不相邻的头尾窗口，只缩短交给解释器的字节序列。
        let window = if cfg!(miri) && option_env!("YUKI_MIRI_SMALL") == Some("1") {
            128
        } else {
            FINGERPRINT_WINDOW_BYTES
        };
        let buf_a = vec![0x11_u8; window * 2 + 100];
        let mut buf_b = buf_a.clone();
        if let Some(last) = buf_b.last_mut() {
            *last = 0x22;
        }

        let fp_a = match MediaFingerprint::compute_with_window(&mut Cursor::new(&buf_a), window) {
            Ok(v) => v,
            Err(err) => panic!("计算指纹 A 失败：{err}"),
        };
        let fp_b = match MediaFingerprint::compute_with_window(&mut Cursor::new(&buf_b), window) {
            Ok(v) => v,
            Err(err) => panic!("计算指纹 B 失败：{err}"),
        };
        assert_eq!(fp_a.file_size, fp_b.file_size);
        assert_ne!(fp_a.digest_hex, fp_b.digest_hex);
    }

    #[test]
    fn fingerprint_preserves_short_and_overlapping_windows() -> io::Result<()> {
        for bytes in [&b""[..], b"abcd", b"abcde", b"abcdefgh", b"abcdefghi"] {
            let actual = MediaFingerprint::compute_with_window(&mut Cursor::new(bytes), 4)?;
            let head = &bytes[..bytes.len().min(4)];
            let tail = if bytes.len() > 4 {
                &bytes[bytes.len() - 4..]
            } else {
                &[]
            };
            assert_eq!(
                actual,
                MediaFingerprint::from_slices(bytes.len() as u64, head, tail)
            );
        }
        assert_eq!(
            MediaFingerprint::compute(&mut Cursor::new(b"abc"))?,
            MediaFingerprint::from_slices(3, b"abc", &[])
        );
        Ok(())
    }

    #[test]
    fn glossary_formats_prompt() {
        let mut glossary = Glossary::new();
        assert!(!glossary.insert(" ", "空"));
        assert!(glossary.insert("Aoidos", "艾欧多斯"));
        assert!(
            glossary
                .format_prompt_block()
                .contains("- Aoidos => 艾欧多斯")
        );

        assert_eq!(glossary.len(), 1);
    }
}
