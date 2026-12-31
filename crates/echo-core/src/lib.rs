//! `echo-core`：播放状态机、音频主同步时钟、混合字幕 `BTreeMap` 区间索引与 `.srt` 安全导出。
//!
//! 本 crate 属于 L1 领域核心，禁止引入媒体、GPU、音频设备或 GUI 依赖。

pub mod cache;
pub mod i18n;

pub use cache::{FINGERPRINT_WINDOW_BYTES, Glossary, MediaFingerprint};
pub use i18n::{Locale, UiStrings};

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// 播放器运行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

/// 音画同步主时钟与会话代际号（Seek 或切换音轨时递增，用于丢弃旧代际迟到字幕）。
#[derive(Debug, Clone, PartialEq)]
pub struct AudioMasterClock {
    state: PlaybackState,
    pts_ms: i64,
    playback_rate: f32,
    generation: u64,
}

impl Default for AudioMasterClock {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioMasterClock {
    /// 创建初始停止状态的主时钟（默认 1.0x 倍速）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: PlaybackState::Stopped,
            pts_ms: 0,
            playback_rate: 1.0,
            generation: 1,
        }
    }

    #[must_use]
    pub const fn state(&self) -> PlaybackState {
        self.state
    }

    #[must_use]
    pub const fn pts_ms(&self) -> i64 {
        self.pts_ms
    }

    #[must_use]
    pub const fn playback_rate(&self) -> f32 {
        self.playback_rate
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn play(&mut self) {
        self.state = PlaybackState::Playing;
    }

    pub fn pause(&mut self) {
        if self.state == PlaybackState::Playing {
            self.state = PlaybackState::Paused;
        }
    }

    /// 停止播放并保留最后的呈现位置。
    pub fn stop(&mut self) {
        self.state = PlaybackState::Stopped;
    }

    /// 设置倍速并钳位到 `[0.25, 4.0]`。
    pub fn set_playback_rate(&mut self, rate: f32) {
        if rate.is_finite() {
            self.playback_rate = rate.clamp(0.25, 4.0);
        }
    }

    /// 响应音频回调推进当前展示时间戳。
    pub fn advance_to(&mut self, pts_ms: i64) {
        self.pts_ms = pts_ms.max(0);
    }

    /// Seek 至目标位置并递增会话代际号，返回新代际号供主进程丢弃旧预读任务结果。
    pub fn seek(&mut self, target_ms: i64) -> u64 {
        self.pts_ms = target_ms.max(0);
        self.generation = self.generation.saturating_add(1);
        self.generation
    }
}

/// 单条双语字幕片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleSegment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub source_text: String,
    pub translated_text: Option<String>,
    pub generation: u64,
}

/// 只追踪最长时长及其出现次数。删掉最后一条最长字幕时才重新扫描。
#[derive(Debug, Default)]
struct LongestDuration {
    millis: u64,
    count: usize,
}

impl LongestDuration {
    fn record(&mut self, segment: &SubtitleSegment) {
        let duration = segment.end_ms.abs_diff(segment.start_ms);
        match duration.cmp(&self.millis) {
            std::cmp::Ordering::Less => {}
            std::cmp::Ordering::Equal => self.count += 1,
            std::cmp::Ordering::Greater => {
                self.millis = duration;
                self.count = 1;
            }
        }
    }
}

/// 基于 `BTreeMap` 的字幕时间区间索引，支持按当前 PTS 快速检索与 `.srt` 导出。
#[derive(Debug, Default)]
pub struct SubtitleIndex {
    by_start: BTreeMap<i64, Vec<SubtitleSegment>>,
    min_generation: u64,
    longest: LongestDuration,
}

impl SubtitleIndex {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            by_start: BTreeMap::new(),
            min_generation: 0,
            longest: LongestDuration {
                millis: 0,
                count: 0,
            },
        }
    }

    /// 记录当前有效会话代际号；低于该代际号的迟到字幕将被自动忽略。
    pub fn set_min_generation(&mut self, generation: u64) {
        self.min_generation = generation;
    }

    /// 插入一条字幕片段；若时间区间非法或属于过时代际则返回 `false`。
    pub fn insert(&mut self, segment: SubtitleSegment) -> bool {
        if segment.end_ms <= segment.start_ms || segment.generation < self.min_generation {
            return false;
        }
        self.longest.record(&segment);
        self.by_start
            .entry(segment.start_ms)
            .or_default()
            .push(segment);
        true
    }

    /// 删除起点落在闭区间内的字幕片段，并返回被移除的记录。
    pub fn remove_start_range(&mut self, start_ms: i64, end_ms: i64) -> Vec<SubtitleSegment> {
        if end_ms < start_ms {
            return Vec::new();
        }
        let mut removed = Vec::new();
        for (_, mut group) in self.by_start.extract_if(start_ms..=end_ms, |_, _| true) {
            for segment in &group {
                if segment.end_ms.abs_diff(segment.start_ms) == self.longest.millis {
                    self.longest.count -= 1;
                }
            }
            if removed.is_empty() {
                removed = group;
            } else {
                removed.append(&mut group);
            }
        }
        if self.longest.count == 0 && !removed.is_empty() {
            self.longest = LongestDuration::default();
            for segment in self.by_start.values().flatten() {
                self.longest.record(segment);
            }
        }
        removed
    }

    /// 将翻译回填到对应的当前代际字幕，保持原有时间轴与顺序。
    pub fn apply_translation(&mut self, translated: SubtitleSegment) -> bool {
        if translated.generation < self.min_generation || translated.translated_text.is_none() {
            return false;
        }
        let Some(segment) = self
            .by_start
            .get_mut(&translated.start_ms)
            .and_then(|group| {
                group.iter_mut().find(|segment| {
                    segment.end_ms == translated.end_ms
                        && segment.generation == translated.generation
                        && segment.source_text == translated.source_text
                })
            })
        else {
            return false;
        };
        segment.translated_text = translated.translated_text;
        true
    }

    /// 查询在 `pts_ms` 时刻应当显示的所有字幕片段。
    #[must_use]
    pub fn active_at(&self, pts_ms: i64) -> Vec<&SubtitleSegment> {
        self.iter_active_at(pts_ms).collect()
    }

    /// 按开始时间和插入顺序借用活跃字幕，供逐帧查询与双语显示复用。
    pub fn iter_active_at(&self, pts_ms: i64) -> impl Iterator<Item = &SubtitleSegment> {
        // 活跃字幕的起点距当前 PTS 不会超过索引中的最长有效区间，因此只需扫描该范围。
        let earliest_start = pts_ms.saturating_sub_unsigned(self.longest.millis);
        self.by_start
            .range(earliest_start..=pts_ms)
            .flat_map(|(_, items)| items.iter())
            .filter(move |seg| pts_ms < seg.end_ms)
    }

    /// 导出标准 `.srt` 文本（`bilingual = true` 时输出双语：译文在上、原文在下）。
    #[must_use]
    pub fn export_srt(&self, bilingual: bool) -> String {
        export_ordered_srt(self.by_start.values().flatten(), bilingual)
    }
}

/// 从按时间顺序排列的片段输出 SRT。跳过无效区间，保留同一时间点各句的先后顺序。
#[must_use]
pub fn export_ordered_srt<'a>(
    segments: impl IntoIterator<Item = &'a SubtitleSegment>,
    bilingual: bool,
) -> String {
    let mut out = String::new();
    for (index, seg) in segments
        .into_iter()
        .filter(|s| s.start_ms < s.end_ms)
        .enumerate()
    {
        let seq = index + 1;
        let _ = writeln!(out, "{seq}");
        let _ = writeln!(
            out,
            "{} --> {}",
            format_srt_ms(seg.start_ms),
            format_srt_ms(seg.end_ms)
        );
        match (&seg.translated_text, bilingual) {
            (Some(trans), true) if !trans.is_empty() => {
                let _ = writeln!(out, "{trans}");
                let _ = writeln!(out, "{}", seg.source_text);
            }
            (Some(trans), false) if !trans.is_empty() => {
                let _ = writeln!(out, "{trans}");
            }
            _ => {
                let _ = writeln!(out, "{}", seg.source_text);
            }
        }
        out.push('\n');
    }
    out
}

/// 格式化毫秒时间戳为标准 `.srt` 时间码（`HH:MM:SS,mmm`）。
#[must_use]
pub fn format_srt_ms(ms: i64) -> String {
    let clamped = ms.max(0);
    let millis = clamped % 1_000;
    let total_secs = clamped / 1_000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;
    format!("{hours:02}:{mins:02}:{secs:02},{millis:03}")
}

/// 按“绝不覆盖已有同名 `.srt`”规则解析自动落盘路径：
/// 优先 `<stem>.srt`，若已存在则依次回退 `<stem>.aoidos.srt`、`<stem>.aoidos.2.srt`...
#[must_use]
pub fn resolve_non_overwriting_srt_path(
    video_path: &Path,
    mut exists: impl FnMut(&Path) -> bool,
) -> PathBuf {
    let primary = video_path.with_extension("srt");
    if !exists(&primary) {
        return primary;
    }

    let parent = video_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("subtitle");

    let first_alt = parent.join(format!("{stem}.aoidos.srt"));
    if !exists(&first_alt) {
        return first_alt;
    }

    let mut suffix = 2_u32;
    loop {
        let candidate = parent.join(format!("{stem}.aoidos.{suffix}.srt"));
        if !exists(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn master_clock_increments_generation_on_seek_and_clamps_rate() {
        let mut clock = AudioMasterClock::new();
        assert_eq!(clock.state(), PlaybackState::Stopped);
        assert_eq!(clock.generation(), 1);

        clock.play();
        assert_eq!(clock.state(), PlaybackState::Playing);
        clock.set_playback_rate(10.0);
        assert!((clock.playback_rate() - 4.0).abs() < f32::EPSILON);
        clock.set_playback_rate(0.1);
        assert!((clock.playback_rate() - 0.25).abs() < f32::EPSILON);

        let next_gen = clock.seek(12_500);
        assert_eq!(next_gen, 2);
        assert_eq!(clock.pts_ms(), 12_500);

        clock.pause();
        assert_eq!(clock.state(), PlaybackState::Paused);
    }

    #[test]
    fn replacing_tied_longest_cues_keeps_the_remaining_lookup_window() {
        let mut index = SubtitleIndex::new();
        for (start_ms, end_ms) in [(-100, 0), (20, 120), (20, 40), (150, 170), (200, 220)] {
            assert!(index.insert(SubtitleSegment {
                start_ms,
                end_ms,
                source_text: start_ms.to_string(),
                translated_text: None,
                generation: 0,
            }));
        }
        assert_eq!(index.longest.count, 2);
        assert_eq!(index.remove_start_range(-100, -1).len(), 1);
        assert_eq!(index.longest.count, 1);
        assert_eq!(index.longest.millis, 100);
        assert_eq!(index.iter_active_at(119).count(), 1);
        assert!(index.iter_active_at(120).next().is_none());

        assert_eq!(index.remove_start_range(20, 20).len(), 2);
        assert_eq!(index.longest.count, 2);
        assert_eq!(index.longest.millis, 20);
        assert_eq!(index.remove_start_range(i64::MIN, i64::MAX).len(), 2);
        assert_eq!(index.longest.count, 0);
        assert_eq!(index.longest.millis, 0);

        assert!(index.insert(SubtitleSegment {
            start_ms: i64::MIN,
            end_ms: i64::MAX,
            source_text: String::new(),
            translated_text: None,
            generation: 0,
        }));
        assert_eq!(index.longest.millis, u64::MAX);
        assert_eq!(index.iter_active_at(i64::MAX - 1).count(), 1);
        assert_eq!(index.iter_active_at(i64::MAX).count(), 0);
    }

    #[test]
    fn subtitle_index_filters_stale_generations_and_exports_bilingual_srt() {
        let mut index = SubtitleIndex::new();
        index.set_min_generation(2);

        // 旧代际字幕应被丢弃
        assert!(!index.insert(SubtitleSegment {
            start_ms: 0,
            end_ms: 1_000,
            source_text: "stale".into(),
            translated_text: None,
            generation: 1,
        }));

        assert!(index.insert(SubtitleSegment {
            start_ms: 1_000,
            end_ms: 3_500,
            source_text: "Hello world".into(),
            translated_text: Some("你好世界".into()),
            generation: 2,
        }));

        assert!(index.active_at(999).is_empty());
        assert_eq!(index.active_at(1_000).len(), 1);
        assert!(index.active_at(3_500).is_empty());

        let srt = index.export_srt(true);
        assert!(srt.contains("00:00:01,000 --> 00:00:03,500\n你好世界\nHello world\n"));
    }

    #[test]
    fn subtitle_index_active_range_keeps_overlaps_and_half_open_boundaries() {
        let mut index = SubtitleIndex::new();
        for (start_ms, end_ms, text) in [
            (0, 1_001, "older"),
            (900, 1_100, "overlap"),
            (1_000, 1_200, "starts at query"),
            (1_100, 1_300, "touches query end"),
        ] {
            assert!(index.insert(SubtitleSegment {
                start_ms,
                end_ms,
                source_text: text.into(),
                translated_text: None,
                generation: 1,
            }));
        }

        let active = index.active_at(1_000);
        assert_eq!(
            active
                .iter()
                .map(|segment| segment.source_text.as_str())
                .collect::<Vec<_>>(),
            ["older", "overlap", "starts at query"]
        );
        assert_eq!(index.active_at(1_100).len(), 2);
        assert!(index.active_at(1_300).is_empty());
    }

    #[test]
    fn removing_subtitle_start_range_recomputes_active_duration() {
        let mut index = SubtitleIndex::new();
        for (start_ms, end_ms, text) in [
            (0, 100, "keep"),
            (100, 10_000, "replace"),
            (100, 200, "same-start"),
            (200, 210, "end-boundary"),
            (300, 400, "keep2"),
        ] {
            assert!(index.insert(SubtitleSegment {
                start_ms,
                end_ms,
                source_text: text.into(),
                translated_text: None,
                generation: 1,
            }));
        }

        assert!(index.remove_start_range(200, 100).is_empty());
        assert!(index.remove_start_range(201, 299).is_empty());
        assert_eq!(index.iter_active_at(150).count(), 2);
        assert_eq!(index.longest.millis, 9900);
        let removed = index.remove_start_range(100, 200);
        assert_eq!(
            removed
                .iter()
                .map(|s| s.source_text.as_str())
                .collect::<Vec<_>>(),
            ["replace", "same-start", "end-boundary"]
        );
        assert_eq!(index.longest.millis, 100);
        assert!(index.active_at(5_000).is_empty());
        assert_eq!(index.active_at(50).len(), 1);
        assert_eq!(index.active_at(350).len(), 1);
    }

    #[test]
    fn subtitle_index_active_range_handles_the_full_signed_timestamp_span() {
        let mut index = SubtitleIndex::new();
        assert!(index.insert(SubtitleSegment {
            start_ms: i64::MIN,
            end_ms: i64::MAX,
            source_text: "long interval".into(),
            translated_text: None,
            generation: 1,
        }));
        assert!(
            index
                .active_at(0)
                .iter()
                .any(|segment| { segment.source_text == "long interval" })
        );
        assert!(index.active_at(i64::MAX).is_empty());
    }

    #[test]
    fn ordered_srt_preserves_ties_and_skips_invalid_ranges_without_numbering_gaps() {
        let line = |end_ms, text: &str, translated: Option<&str>| SubtitleSegment {
            start_ms: 500,
            end_ms,
            source_text: text.to_owned(),
            translated_text: translated.map(str::to_owned),
            generation: 1,
        };
        let lines = [
            line(970, "one", Some("一")),
            line(500, "skip", None),
            line(990, "two", None),
        ];
        assert_eq!(
            export_ordered_srt(&lines, true),
            "1\n00:00:00,500 --> 00:00:00,970\n一\none\n\n2\n00:00:00,500 --> 00:00:00,990\ntwo\n\n"
        );
        assert_eq!(
            export_ordered_srt(&lines, false),
            "1\n00:00:00,500 --> 00:00:00,970\n一\n\n2\n00:00:00,500 --> 00:00:00,990\ntwo\n\n"
        );
    }

    #[test]
    fn non_overwriting_srt_path_uses_aoidos_suffix_on_conflict() {
        let video = Path::new("/videos/episode01.mkv");
        let existing: HashSet<PathBuf> = [
            PathBuf::from("/videos/episode01.srt"),
            PathBuf::from("/videos/episode01.aoidos.srt"),
        ]
        .into_iter()
        .collect();

        let resolved = resolve_non_overwriting_srt_path(video, |p| existing.contains(p));
        assert_eq!(resolved, PathBuf::from("/videos/episode01.aoidos.2.srt"));
    }
}
