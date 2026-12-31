//! 字幕识别区间与翻译结果的 SQLite WAL 持久化。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::time::{Duration, Instant};

use echo_core::{MediaFingerprint, SubtitleSegment};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};

use crate::{InferenceError, WorkerConfig};

/// 同一媒体、音轨和推理配置构成独立缓存任务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    pub media: MediaFingerprint,
    pub audio_track: u32,
    pub profile: String,
}

/// 已完成区间与绑定到当前会话代际的字幕。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheSnapshot {
    pub segments: Vec<SubtitleSegment>,
    pub completed: Vec<(i64, i64)>,
    pub finished: bool,
}

impl CacheSnapshot {
    /// 检查闭区间是否被所有已完成区间的并集覆盖。
    #[must_use]
    pub fn covers(&self, start_ms: i64, end_ms: i64) -> bool {
        if start_ms < 0 || end_ms < start_ms {
            return false;
        }
        let mut ranges = self.completed.clone();
        ranges.sort_unstable();
        let mut next = start_ms;
        for (start, end) in ranges {
            if end < next {
                continue;
            }
            if start > next {
                return false;
            }
            if end >= end_ms {
                return true;
            }
            next = end.saturating_add(1);
        }
        false
    }
}

impl CacheKey {
    /// 构造推理配置身份；外部 SRT 路径存在时将其内容纳入身份。
    pub fn for_job(
        input: &Path,
        config: &WorkerConfig,
        target_language: Option<&str>,
        glossary: &BTreeMap<String, String>,
        external_srt: Option<&Path>,
    ) -> Result<Self, InferenceError> {
        let media = fingerprint(input)?;
        let mut profile = blake3::Hasher::new();
        add(&mut profile, b"aoidos-subtitle-profile-v2");
        add(&mut profile, config.asr.source_language.as_str().as_bytes());
        add(&mut profile, &[u8::from(config.asr.cpu)]);
        if let Some(path) = external_srt {
            add(&mut profile, b"external-srt");
            add(&mut profile, &full_file_digest(path)?);
        } else {
            // SDK v1 按容器起点归一化时间，旧版绝对 PTS 的字幕与完成区间不能复用。
            add(&mut profile, b"asr-container-relative-v1");
            add_fingerprint(&mut profile, &fingerprint(&config.asr.model)?);
            if !config.asr.vad_enabled {
                add(&mut profile, b"vad-disabled");
            } else if let Some(path) = &config.asr.vad_model {
                add(&mut profile, b"vad-explicit-model");
                add_fingerprint(&mut profile, &fingerprint(path)?);
            } else {
                add(&mut profile, b"vad-sdk-default");
            }
        }
        if let Some(language) = target_language {
            add(&mut profile, b"translate");
            add(&mut profile, language.as_bytes());
            add_fingerprint(&mut profile, &fingerprint(&config.llm.model)?);
            add(
                &mut profile,
                &config.llm.gpu_layers.unwrap_or(u32::MAX).to_le_bytes(),
            );
            for (source, target) in glossary {
                add(&mut profile, source.as_bytes());
                add(&mut profile, target.as_bytes());
            }
        } else {
            add(&mut profile, b"no-translation");
        }
        Ok(Self {
            media,
            audio_track: 0,
            profile: profile.finalize().to_hex().to_string(),
        })
    }
}

fn fingerprint(path: &Path) -> Result<MediaFingerprint, InferenceError> {
    let mut file = File::open(path).map_err(|error| {
        InferenceError::new(format!("读取缓存指纹 {} 失败：{error}", path.display()))
    })?;
    MediaFingerprint::compute(&mut file).map_err(|error| {
        InferenceError::new(format!("计算缓存指纹 {} 失败：{error}", path.display()))
    })
}

fn full_file_digest(path: &Path) -> Result<[u8; 32], InferenceError> {
    let mut file = File::open(path).map_err(storage_error)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let count = file.read(&mut buffer).map_err(storage_error)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(*hasher.finalize().as_bytes())
}

fn add(hasher: &mut blake3::Hasher, value: &[u8]) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn add_fingerprint(hasher: &mut blake3::Hasher, fingerprint: &MediaFingerprint) {
    add(hasher, &fingerprint.file_size.to_le_bytes());
    add(hasher, fingerprint.digest_hex.as_bytes());
}

fn key_id(key: &CacheKey) -> String {
    let mut hash = blake3::Hasher::new();
    add(&mut hash, b"aoidos-subtitle-key-v1");
    add_fingerprint(&mut hash, &key.media);
    add(&mut hash, &key.audio_track.to_le_bytes());
    add(&mut hash, key.profile.as_bytes());
    hash.finalize().to_hex().to_string()
}

fn storage_error(error: impl std::fmt::Display) -> InferenceError {
    InferenceError::new(format!("字幕缓存失败：{error}"))
}

const CACHE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// 多个连接同时切换 WAL 时会竞争锁升级，SQLite 为避免死锁可能直接返回 SQLITE_BUSY。
/// 仅在切换期间由调用方退避，避免每次重试都叠加 SQLite 自身的等待。
fn request_wal(
    connection: &Connection,
    budget: Duration,
    mut pause: impl FnMut(Duration),
) -> rusqlite::Result<String> {
    connection.busy_timeout(Duration::ZERO)?;
    let start = Instant::now();
    let mut delay = Duration::from_millis(2);
    let mode = loop {
        // 首行给出日志模式后，仍需把语句推进至结束才能收到隐式提交的错误。
        match connection.query_one("PRAGMA journal_mode=WAL", [], |row| row.get(0)) {
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                if budget.saturating_sub(start.elapsed()) <= delay {
                    break Err(error);
                }
                pause(delay);
                if start.elapsed() >= budget {
                    break Err(error);
                }
                delay = (delay * 2).min(Duration::from_millis(64));
            }
            result => break result,
        }
    };
    connection.busy_timeout(CACHE_BUSY_TIMEOUT)?;
    mode
}

fn needs_schema(connection: &Connection) -> Result<bool, InferenceError> {
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(storage_error)?;
    match version {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(InferenceError::new(format!(
            "不支持的字幕缓存版本：{version}"
        ))),
    }
}

fn initialize_schema(connection: &mut Connection) -> Result<(), InferenceError> {
    // 等待期间另一个连接可能已经建表，持有写锁后按最新版本决定是否初始化。
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    if needs_schema(&tx)? {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS media_fingerprints (id TEXT PRIMARY KEY, file_size TEXT NOT NULL, digest TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS subtitle_jobs (id TEXT PRIMARY KEY, media_id TEXT NOT NULL REFERENCES media_fingerprints(id), audio_track INTEGER NOT NULL, profile TEXT NOT NULL, finished INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS subtitle_segments (job TEXT NOT NULL REFERENCES subtitle_jobs(id) ON DELETE CASCADE, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL, source TEXT NOT NULL, translation TEXT, PRIMARY KEY(job,start_ms,end_ms,source));
             CREATE TABLE IF NOT EXISTS completed_windows (job TEXT NOT NULL REFERENCES subtitle_jobs(id) ON DELETE CASCADE, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL, PRIMARY KEY(job,start_ms,end_ms));
             CREATE INDEX IF NOT EXISTS subtitle_segments_time ON subtitle_segments(job,start_ms,end_ms);
             PRAGMA user_version=1;"
        ).map_err(storage_error)?;
    }
    tx.commit().map_err(storage_error)
}

/// 单个线程拥有的 SQLite 连接；独立连接通过 WAL 与忙等待协调。
pub struct SubtitleCache {
    connection: Connection,
}

impl SubtitleCache {
    pub fn open(path: &Path) -> Result<Self, InferenceError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(storage_error)?;
        }
        let mut connection = Connection::open(path).map_err(storage_error)?;
        connection
            .busy_timeout(CACHE_BUSY_TIMEOUT)
            .map_err(storage_error)?;
        let initialize = needs_schema(&connection)?;
        connection
            .execute_batch("PRAGMA foreign_keys=ON;")
            .map_err(storage_error)?;
        let journal_mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(storage_error)?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            let actual = request_wal(&connection, CACHE_BUSY_TIMEOUT, std::thread::sleep)
                .map_err(storage_error)?;
            if !actual.eq_ignore_ascii_case("wal") {
                return Err(InferenceError::new(format!(
                    "字幕缓存无法启用 WAL：{actual}"
                )));
            }
        }
        if initialize {
            initialize_schema(&mut connection)?;
        }
        Ok(Self { connection })
    }

    pub fn open_default() -> Result<Self, InferenceError> {
        let directory = aoidos_platform::dirs::cache_dir("aoidos-echo")
            .ok_or_else(|| InferenceError::new("无法确定字幕缓存目录"))?;
        Self::open(&directory.join("subtitles.sqlite3"))
    }

    pub fn load(&self, key: &CacheKey, generation: u64) -> Result<CacheSnapshot, InferenceError> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(storage_error)?;
        let id = key_id(key);
        let finished = transaction
            .query_row(
                "SELECT finished FROM subtitle_jobs WHERE id=?1",
                [&id],
                |row| row.get::<_, bool>(0),
            )
            .optional()
            .map_err(storage_error)?
            .unwrap_or(false);
        let segments = {
            let mut statement = transaction.prepare("SELECT start_ms,end_ms,source,translation FROM subtitle_segments WHERE job=?1 ORDER BY start_ms,end_ms,source").map_err(storage_error)?;
            let rows = statement
                .query_map([&id], |row| {
                    Ok(SubtitleSegment {
                        start_ms: row.get(0)?,
                        end_ms: row.get(1)?,
                        source_text: row.get(2)?,
                        translated_text: row.get(3)?,
                        generation,
                    })
                })
                .map_err(storage_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
        };
        let completed = {
            let mut statement = transaction.prepare("SELECT start_ms,end_ms FROM completed_windows WHERE job=?1 ORDER BY start_ms,end_ms").map_err(storage_error)?;
            let rows = statement
                .query_map([&id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(storage_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
        };
        transaction.commit().map_err(storage_error)?;
        Ok(CacheSnapshot {
            segments,
            completed,
            finished,
        })
    }

    /// 原子替换区间内的字幕，保留完全匹配片段的译文；空区间同样标记完成。
    /// 已完成的任务不接受迟到的识别结果，但仍可更新译文。
    pub fn save_window(
        &mut self,
        key: &CacheKey,
        start_ms: i64,
        end_ms: i64,
        segments: &[SubtitleSegment],
    ) -> Result<(), InferenceError> {
        if start_ms < 0
            || end_ms < start_ms
            || segments.iter().any(|s| {
                s.start_ms < start_ms
                    || s.end_ms > end_ms.saturating_add(1)
                    || s.end_ms <= s.start_ms
            })
        {
            return Err(InferenceError::new("字幕缓存区间或字幕时间无效"));
        }
        let tx = self.connection.transaction().map_err(storage_error)?;
        let id = key_id(key);
        ensure_job(&tx, key, &id)?;
        let finished = tx
            .query_row(
                "SELECT finished FROM subtitle_jobs WHERE id=?1",
                [&id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(storage_error)?;
        if finished {
            return tx.commit().map_err(storage_error);
        }
        let incoming: BTreeSet<_> = segments
            .iter()
            .map(|segment| {
                (
                    segment.start_ms,
                    segment.end_ms,
                    segment.source_text.as_str(),
                )
            })
            .collect();
        let existing = {
            let mut statement = tx.prepare("SELECT start_ms,end_ms,source FROM subtitle_segments WHERE job=?1 AND start_ms>=?2 AND start_ms<=?3").map_err(storage_error)?;
            let rows = statement
                .query_map(params![id, start_ms, end_ms], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(storage_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
        };
        for (start, end, source) in existing {
            if !incoming.contains(&(start, end, source.as_str())) {
                tx.execute("DELETE FROM subtitle_segments WHERE job=?1 AND start_ms=?2 AND end_ms=?3 AND source=?4", params![id,start,end,source]).map_err(storage_error)?;
            }
        }
        for segment in segments {
            tx.execute("INSERT INTO subtitle_segments(job,start_ms,end_ms,source,translation) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(job,start_ms,end_ms,source) DO UPDATE SET translation=COALESCE(excluded.translation,subtitle_segments.translation)", params![id,segment.start_ms,segment.end_ms,segment.source_text,segment.translated_text]).map_err(storage_error)?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO completed_windows(job,start_ms,end_ms) VALUES(?1,?2,?3)",
            params![id, start_ms, end_ms],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)
    }

    /// 仅在顺序识别达到媒体 EOF 后记录完成，不代表翻译已经完成。
    pub fn mark_complete(&mut self, key: &CacheKey) -> Result<(), InferenceError> {
        let tx = self.connection.transaction().map_err(storage_error)?;
        let id = key_id(key);
        ensure_job(&tx, key, &id)?;
        tx.execute("UPDATE subtitle_jobs SET finished=1 WHERE id=?1", [&id])
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)
    }

    /// 仅更新同时间与原文的已保存字幕，不覆盖缺失译文。
    pub fn save_translations(
        &mut self,
        key: &CacheKey,
        segments: &[SubtitleSegment],
    ) -> Result<(), InferenceError> {
        let tx = self.connection.transaction().map_err(storage_error)?;
        let id = key_id(key);
        for segment in segments {
            if let Some(translation) = &segment.translated_text {
                tx.execute("UPDATE subtitle_segments SET translation=?1 WHERE job=?2 AND start_ms=?3 AND end_ms=?4 AND source=?5",params![translation,id,segment.start_ms,segment.end_ms,segment.source_text]).map_err(storage_error)?;
            }
        }
        tx.commit().map_err(storage_error)
    }
}

fn ensure_job(
    tx: &rusqlite::Transaction<'_>,
    key: &CacheKey,
    id: &str,
) -> Result<(), InferenceError> {
    let mut hash = blake3::Hasher::new();
    add_fingerprint(&mut hash, &key.media);
    let media_id = hash.finalize().to_hex().to_string();
    tx.execute(
        "INSERT OR IGNORE INTO media_fingerprints(id,file_size,digest) VALUES(?1,?2,?3)",
        params![
            media_id,
            key.media.file_size.to_string(),
            key.media.digest_hex
        ],
    )
    .map_err(storage_error)?;
    tx.execute(
        "INSERT OR IGNORE INTO subtitle_jobs(id,media_id,audio_track,profile) VALUES(?1,?2,?3,?4)",
        params![id, media_id, key.audio_track, key.profile],
    )
    .map_err(storage_error)?;
    Ok(())
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use crate::{AsrWorkerConfig, LlmWorkerConfig, SourceLanguage};

    fn key() -> CacheKey {
        CacheKey {
            media: MediaFingerprint::from_slices(3, b"abc", b""),
            audio_track: 0,
            profile: "test".into(),
        }
    }

    fn segment(
        start_ms: i64,
        end_ms: i64,
        source: &str,
        translation: Option<&str>,
    ) -> SubtitleSegment {
        SubtitleSegment {
            start_ms,
            end_ms,
            source_text: source.into(),
            translated_text: translation.map(str::to_owned),
            generation: 7,
        }
    }

    #[test]
    fn windows_are_atomic_silent_ranges_survive_and_translations_are_preserved()
    -> Result<(), InferenceError> {
        let dir = tempfile::tempdir().map_err(storage_error)?;
        let path = dir.path().join("db.sqlite");
        let mut cache = SubtitleCache::open(&path)?;
        let key = key();
        let source = segment(10, 90, "hello", None);
        cache.save_window(&key, 0, 100, std::slice::from_ref(&source))?;
        cache.save_window(&key, 100, 200, &[])?;
        let translated = segment(10, 90, "hello", Some("你好"));
        cache.save_translations(&key, std::slice::from_ref(&translated))?;
        cache.save_window(&key, 0, 100, std::slice::from_ref(&source))?;
        let error = cache
            .save_window(&key, 200, 300, &[segment(250, 302, "invalid", None)])
            .err()
            .ok_or_else(|| InferenceError::new("不应写入超过窗口的字幕"))?;
        assert_eq!(error.to_string(), "字幕缓存区间或字幕时间无效");
        cache.mark_complete(&key)?;
        drop(cache);
        let cache = SubtitleCache::open(&path)?;
        let snapshot = cache.load(&key, 99)?;
        assert_eq!(snapshot.completed, vec![(0, 100), (100, 200)]);
        assert!(snapshot.finished);
        assert!(snapshot.covers(0, 200));
        assert!(!snapshot.covers(0, 201));
        assert_eq!(
            snapshot.segments,
            vec![SubtitleSegment {
                generation: 99,
                ..translated
            }]
        );
        assert_eq!(
            cache.load(
                &CacheKey {
                    audio_track: 1,
                    ..key
                },
                1
            )?,
            CacheSnapshot::default()
        );
        Ok(())
    }

    #[test]
    fn concurrent_first_opens_keep_every_window() -> Result<(), InferenceError> {
        let dir = tempfile::tempdir().map_err(storage_error)?;
        let path = dir.path().join("cold.sqlite");
        let gate = std::sync::Barrier::new(6);
        std::thread::scope(|scope| {
            let workers = (0..6)
                .map(|i| {
                    let gate = &gate;
                    let path = &path;
                    scope.spawn(move || {
                        gate.wait();
                        let mut cache = SubtitleCache::open(path)?;
                        let timeout: i64 = cache
                            .connection
                            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                            .map_err(storage_error)?;
                        assert_eq!(timeout, 5_000, "首开后的正常读写仍应保留忙等待");
                        let start = i * 100;
                        cache.save_window(
                            &key(),
                            start,
                            start + 99,
                            &[segment(start + 1, start + 90, "speech", None)],
                        )
                    })
                })
                .collect::<Vec<_>>();
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| InferenceError::new("打开缓存的线程异常退出"))??;
            }
            Ok::<_, InferenceError>(())
        })?;
        let cache = SubtitleCache::open(&path)?;
        let snapshot = cache.load(&key(), 9)?;
        assert_eq!(
            snapshot.completed,
            (0..6).map(|i| (i * 100, i * 100 + 99)).collect::<Vec<_>>()
        );
        assert_eq!(snapshot.segments.len(), 6);
        for (line, &(start, _)) in snapshot.segments.iter().zip(&snapshot.completed) {
            assert_eq!(
                (line.start_ms, line.end_ms, line.generation),
                (start + 1, start + 90, 9)
            );
        }
        assert!(!needs_schema(&cache.connection)?);
        Ok(())
    }

    #[test]
    fn wal_contention_respects_the_budget_and_retries_after_unlock()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("busy.sqlite");
        let mut writer = Connection::open(&path)?;
        let mut blocker = Some(writer.transaction_with_behavior(TransactionBehavior::Immediate)?);
        let other = Connection::open(&path)?;
        let error = request_wal(&other, Duration::from_millis(20), std::thread::sleep)
            .err()
            .ok_or("另一个连接持有写锁时不应切换 WAL")?;
        assert_eq!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));
        let timeout: i64 = other.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        assert_eq!(timeout, 5_000);

        // 首次遇到忙状态才释放写锁，确保在同一个连接上覆盖重试成功路径。
        let mode = request_wal(&other, CACHE_BUSY_TIMEOUT, |delay| {
            assert!(!delay.is_zero());
            drop(blocker.take());
        })?;
        assert!(blocker.is_none());
        assert_eq!(mode, "wal");
        let timeout: i64 = other.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        assert_eq!(timeout, 5_000);
        Ok(())
    }

    #[test]
    fn initialization_rechecks_the_version_after_acquiring_the_write_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("upgraded.sqlite");
        let mut first = Connection::open(&path)?;
        assert!(needs_schema(&first)?);
        let other = Connection::open(&path)?;
        other.execute_batch("PRAGMA user_version=23;")?;
        let error = initialize_schema(&mut first)
            .err()
            .ok_or("不能覆盖初次读取后由其他连接写入的版本")?;
        assert_eq!(error.to_string(), "不支持的字幕缓存版本：23");
        let version: i64 = other.query_one("PRAGMA user_version", [], |row| row.get(0))?;
        assert_eq!(version, 23);
        let tables: i64 = other.query_one(
            "SELECT count(*) FROM sqlite_schema WHERE type='table'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(tables, 0);
        Ok(())
    }

    #[test]
    fn unknown_versions_remain_untouched_and_failed_schema_creation_is_atomic()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("unsupported.sqlite");
        let connection = Connection::open(&path)?;
        connection.execute_batch("PRAGMA user_version=23;")?;
        let error = SubtitleCache::open(&path).err().ok_or("不应打开更高版本")?;
        assert_eq!(error.to_string(), "不支持的字幕缓存版本：23");
        let version = || connection.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
        assert_eq!(version()?, 23);
        connection.execute_batch(
            "PRAGMA user_version=0; CREATE TABLE subtitle_segments(broken INTEGER);",
        )?;
        let error = SubtitleCache::open(&path)
            .err()
            .ok_or("冲突的旧表结构不应建表成功")?;
        assert!(
            error.to_string().contains("no such column"),
            "应在创建索引时失败：{error}"
        );
        assert_eq!(version()?, 0);
        let count: i64 = connection.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 1, "初始化失败后应只留下原表");
        Ok(())
    }

    #[test]
    fn separate_connections_merge_concurrent_windows() -> Result<(), InferenceError> {
        let dir = tempfile::tempdir().map_err(storage_error)?;
        let path = dir.path().join("db.sqlite");
        let mut first = SubtitleCache::open(&path)?;
        let mut second = SubtitleCache::open(&path)?;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let worker_barrier = barrier.clone();
            let join = scope.spawn(move || {
                worker_barrier.wait();
                first.save_window(&key(), 0, 100, &[segment(10, 90, "one", None)])
            });
            barrier.wait();
            second.save_window(&key(), 100, 200, &[segment(110, 190, "two", None)])?;
            join.join()
                .map_err(|_| InferenceError::new("缓存测试线程异常退出"))??;
            Ok::<_, InferenceError>(())
        })?;
        let snapshot = second.load(&key(), 1)?;
        assert_eq!(snapshot.completed, vec![(0, 100), (100, 200)]);
        assert_eq!(snapshot.segments.len(), 2);
        Ok(())
    }

    #[test]
    fn opening_existing_cache_reads_while_another_connection_holds_write_lock()
    -> Result<(), InferenceError> {
        let dir = tempfile::tempdir().map_err(storage_error)?;
        let path = dir.path().join("db.sqlite");
        let mut writer = SubtitleCache::open(&path)?;
        writer.save_window(&key(), 0, 100, &[segment(10, 90, "committed", None)])?;
        let tx = writer.connection.transaction().map_err(storage_error)?;
        tx.execute("UPDATE subtitle_segments SET source='uncommitted'", [])
            .map_err(storage_error)?;
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::scope(|scope| -> Result<(), InferenceError> {
            let reader_path = path.clone();
            let worker = scope.spawn(move || {
                let result =
                    SubtitleCache::open(&reader_path).and_then(|reader| reader.load(&key(), 7));
                let _ = sender.send(result);
            });
            let result = receiver.recv_timeout(Duration::from_millis(500));
            drop(tx);
            worker
                .join()
                .map_err(|_| InferenceError::new("缓存读取线程异常退出"))?;
            let snapshot = result
                .map_err(|error| InferenceError::new(format!("持锁期间读取超时：{error}")))??;
            assert_eq!(snapshot.segments, vec![segment(10, 90, "committed", None)]);
            Ok(())
        })
    }

    #[test]
    fn overlapping_window_replaces_stale_rows_preserves_translations_and_ignores_late_writes()
    -> Result<(), InferenceError> {
        let dir = tempfile::tempdir().map_err(storage_error)?;
        let mut cache = SubtitleCache::open(&dir.path().join("db.sqlite"))?;
        let key = key();
        let keep = segment(10, 20, "same", Some("保留译文"));
        let old = segment(30, 40, "old", Some("旧译文"));
        let outside = segment(150, 160, "outside", None);
        cache.save_window(&key, 0, 49, &[keep.clone(), old])?;
        cache.save_window(&key, 150, 199, std::slice::from_ref(&outside))?;
        let replacement = segment(31, 41, "new", None);
        cache.save_window(
            &key,
            0,
            99,
            &[segment(10, 20, "same", None), replacement.clone()],
        )?;
        assert_eq!(
            cache.load(&key, 7)?.segments,
            vec![keep.clone(), replacement.clone(), outside.clone()]
        );
        cache.mark_complete(&key)?;
        cache.save_window(&key, 0, 99, &[])?;
        let translated = segment(31, 41, "new", Some("新译文"));
        cache.save_translations(&key, std::slice::from_ref(&translated))?;
        assert_eq!(
            cache.load(&key, 7)?.segments,
            vec![keep, translated, outside]
        );
        Ok(())
    }

    #[test]
    fn closed_coverage_handles_adjacent_ranges_and_gaps() {
        let snapshot = CacheSnapshot {
            completed: vec![(11, 20), (0, 5), (6, 10), (30, 30)],
            ..CacheSnapshot::default()
        };
        assert!(snapshot.covers(0, 20));
        assert!(snapshot.covers(30, 30));
        assert!(!snapshot.covers(20, 30));
        assert!(!snapshot.covers(10, 9));
    }

    #[test]
    fn load_two_thousand_cues_records_elapsed_time() -> Result<(), InferenceError> {
        let dir = tempfile::tempdir().map_err(storage_error)?;
        let path = dir.path().join("db.sqlite");
        let mut cache = SubtitleCache::open(&path)?;
        let segments: Vec<_> = (0..2_000)
            .map(|index| segment(index * 100, index * 100 + 90, "cue", Some("字幕")))
            .collect();
        cache.save_window(&key(), 0, 200_000, &segments)?;
        drop(cache);
        let started = std::time::Instant::now();
        let snapshot = SubtitleCache::open(&path)?.load(&key(), 1)?;
        eprintln!("重开数据库并加载 2000 条字幕耗时：{:?}", started.elapsed());
        assert_eq!(snapshot.segments.len(), segments.len());
        assert_eq!(
            snapshot.segments[0].translated_text.as_deref(),
            Some("字幕")
        );
        Ok(())
    }

    #[test]
    fn profile_tracks_models_languages_glossary_and_external_srt() -> Result<(), InferenceError> {
        let dir = tempfile::tempdir().map_err(storage_error)?;
        let media = dir.path().join("media");
        let asr = dir.path().join("asr");
        let llm = dir.path().join("llm");
        let srt = dir.path().join("external.srt");
        for path in [&media, &asr, &llm, &srt] {
            std::fs::write(path, b"first").map_err(storage_error)?;
        }
        let config = WorkerConfig {
            asr: AsrWorkerConfig {
                binary: None,
                model: asr.clone(),
                vad_model: None,
                vad_enabled: true,
                source_language: SourceLanguage::Auto,
                cpu: false,
            },
            llm: LlmWorkerConfig {
                binary: None,
                model: llm,
                gpu_layers: None,
            },
        };
        let glossary = BTreeMap::new();
        let original = CacheKey::for_job(&media, &config, Some("zh"), &glossary, None)?;
        // 固定此夹具在 SDK v0.1.3 下的身份，升级只使音轨识别失效。
        assert_ne!(
            original.profile,
            "a463b21af19a96870271cf838d3e4339b7e6d7a0c3411317147b0c421b85b8f6"
        );
        let mut vad_off = config.clone();
        vad_off.asr.vad_enabled = false;
        assert_ne!(
            original,
            CacheKey::for_job(&media, &vad_off, Some("zh"), &glossary, None)?,
            "关闭 VAD 必须使用独立缓存身份"
        );
        let explicit_vad = dir.path().join("vad");
        std::fs::write(&explicit_vad, b"vad model").map_err(storage_error)?;
        let mut explicit_vad_config = config.clone();
        explicit_vad_config.asr.vad_model = Some(explicit_vad);
        assert_ne!(
            original,
            CacheKey::for_job(&media, &explicit_vad_config, Some("zh"), &glossary, None)?,
            "显式 VAD 模型必须与 SDK 默认 VAD 隔离"
        );
        assert_ne!(
            original,
            CacheKey::for_job(&media, &config, Some("en"), &glossary, None)?
        );
        let glossary = BTreeMap::from([("hello".into(), "你好".into())]);
        assert_ne!(
            original,
            CacheKey::for_job(&media, &config, Some("zh"), &glossary, None)?
        );
        std::fs::write(&asr, b"other").map_err(storage_error)?;
        assert_ne!(
            original,
            CacheKey::for_job(&media, &config, Some("zh"), &BTreeMap::new(), None)?
        );
        let external = CacheKey::for_job(&media, &config, Some("zh"), &glossary, Some(&srt))?;
        assert_eq!(
            external.profile,
            "0b9372476c091d0ec9a13897f33fced4ba20bb2d836fc229c97496b24d35cdd7"
        );
        std::fs::write(&srt, b"other").map_err(storage_error)?;
        assert_ne!(
            external,
            CacheKey::for_job(&media, &config, Some("zh"), &glossary, Some(&srt))?
        );
        Ok(())
    }
}
