//! 媒体快速指纹（头 64KB + 尾 64KB + 文件大小）、术语表（Glossary）与字幕缓存序列化。
//!
//! 本模块保持零外部依赖与 100% Miri 隔离兼容，供二次打开秒出字幕缓存与 LLM 翻译术语约束使用。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Read, Seek, SeekFrom};

use crate::SubtitleSegment;

/// 快速指纹采样的头部/尾部字节窗口大小（64 KiB）。
pub const FINGERPRINT_WINDOW_BYTES: usize = 64 * 1024;

/// 媒体文件快速内容指纹（64 位 FNV-1a 双通道 128-bit 摘要 + 文件长度，用于内存/本地缓存键）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaFingerprint {
    pub file_size: u64,
    pub digest_hex: String,
}

impl MediaFingerprint {
    /// 从支持 `Read + Seek` 的媒体源计算“头 64KB + 尾 64KB + 文件大小”快速指纹。
    pub fn compute<R: Read + Seek>(reader: &mut R) -> io::Result<Self> {
        let file_size = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;

        let head_len = usize::try_from(file_size)
            .unwrap_or(FINGERPRINT_WINDOW_BYTES)
            .min(FINGERPRINT_WINDOW_BYTES);
        let mut head = vec![0_u8; head_len];
        reader.read_exact(&mut head)?;

        let mut tail = Vec::new();
        if file_size > FINGERPRINT_WINDOW_BYTES as u64 {
            let tail_start = file_size - (FINGERPRINT_WINDOW_BYTES as u64);
            reader.seek(SeekFrom::Start(tail_start))?;
            tail.resize(FINGERPRINT_WINDOW_BYTES, 0);
            reader.read_exact(&mut tail)?;
        }

        Ok(Self::from_slices(file_size, &head, &tail))
    }

    /// 基于文件大小与头/尾字节切片确定性构造指纹（便于纯内存单测）。
    #[must_use]
    pub fn from_slices(file_size: u64, head: &[u8], tail: &[u8]) -> Self {
        let size_bytes = file_size.to_le_bytes();
        let h1 = fnv1a_64_chain(0xcbf2_9ce4_8422_2325, &[&size_bytes, head, tail]);
        let h2 = fnv1a_64_chain(0x8422_2325_cbf2_9ce4, &[tail, &size_bytes, head]);
        Self {
            file_size,
            digest_hex: format!("{h1:016x}{h2:016x}"),
        }
    }
}

fn fnv1a_64_chain(seed: u64, slices: &[&[u8]]) -> u64 {
    let mut hash = seed;
    for slice in slices {
        for &byte in *slice {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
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
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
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

/// 将字幕片段序列化为确定性 TSV 缓存文本（用于本地持久化缓存二次秒出）。
#[must_use]
pub fn serialize_segments_cache(segments: &[SubtitleSegment]) -> String {
    let mut out = String::new();
    for seg in segments {
        let src = escape_field(&seg.source_text);
        let dst = seg
            .translated_text
            .as_deref()
            .map(escape_field)
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            seg.start_ms, seg.end_ms, seg.generation, src, dst
        );
    }
    out
}

/// 从缓存文本反序列化字幕片段列表。
pub fn deserialize_segments_cache(content: &str) -> Result<Vec<SubtitleSegment>, String> {
    let mut segments = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 5 {
            return Err(format!("字幕缓存第 {} 行字段数非法（预期 5 列）", idx + 1));
        }
        let start_ms = cols[0]
            .parse::<i64>()
            .map_err(|_| format!("第 {} 行 start_ms 解析失败", idx + 1))?;
        let end_ms = cols[1]
            .parse::<i64>()
            .map_err(|_| format!("第 {} 行 end_ms 解析失败", idx + 1))?;
        let generation = cols[2]
            .parse::<u64>()
            .map_err(|_| format!("第 {} 行 generation 解析失败", idx + 1))?;
        let source_text = unescape_field(cols[3]);
        let translated_text = if cols[4].is_empty() {
            None
        } else {
            Some(unescape_field(cols[4]))
        };
        segments.push(SubtitleSegment {
            start_ms,
            end_ms,
            source_text,
            translated_text,
            generation,
        });
    }
    Ok(segments)
}

fn escape_field(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape_field(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn fingerprint_distinguishes_tail_changes_on_large_streams() {
        let buf_a = vec![0x11_u8; FINGERPRINT_WINDOW_BYTES * 2 + 100];
        let mut buf_b = buf_a.clone();
        if let Some(last) = buf_b.last_mut() {
            *last = 0x22;
        }

        let fp_a = match MediaFingerprint::compute(&mut Cursor::new(&buf_a)) {
            Ok(v) => v,
            Err(err) => panic!("计算指纹 A 失败：{err}"),
        };
        let fp_b = match MediaFingerprint::compute(&mut Cursor::new(&buf_b)) {
            Ok(v) => v,
            Err(err) => panic!("计算指纹 B 失败：{err}"),
        };
        assert_eq!(fp_a.file_size, fp_b.file_size);
        assert_ne!(fp_a.digest_hex, fp_b.digest_hex);
    }

    #[test]
    fn glossary_formats_prompt_and_cache_round_trips_multiline_subtitles() {
        let mut glossary = Glossary::new();
        assert!(!glossary.insert(" ", "空"));
        assert!(glossary.insert("Aoidos", "艾欧多斯"));
        assert!(
            glossary
                .format_prompt_block()
                .contains("- Aoidos => 艾欧多斯")
        );

        let items = vec![SubtitleSegment {
            start_ms: 500,
            end_ms: 2_500,
            source_text: "Line 1\nLine 2\tOK".into(),
            translated_text: Some("第一行\n第二行".into()),
            generation: 3,
        }];
        let encoded = serialize_segments_cache(&items);
        let decoded = match deserialize_segments_cache(&encoded) {
            Ok(v) => v,
            Err(err) => panic!("缓存反序列化失败：{err}"),
        };
        assert_eq!(decoded, items);
    }
}
