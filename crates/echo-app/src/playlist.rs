//! 播放列表顺序、本地缓存与当前会话选中的媒体。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAX_CACHE_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Playlist {
    entries: Vec<PathBuf>,
    current: Option<usize>,
    cache: Option<PathBuf>,
}

impl Playlist {
    pub(crate) fn load() -> Self {
        aoidos_platform::dirs::cache_dir("aoidos-echo")
            .map(|cache| Self::load_from(cache.join("playlist.json")))
            .unwrap_or_default()
    }

    fn load_from(cache: PathBuf) -> Self {
        let mut entries = read_cache(&cache).unwrap_or_default();
        let original_len = entries.len();
        let mut seen = HashSet::new();
        entries.retain(|path| available(path) && seen.insert(path.clone()));
        let playlist = Self {
            entries,
            current: None,
            cache: Some(cache),
        };
        if playlist.entries.len() != original_len {
            playlist.save();
        }
        playlist
    }

    pub(crate) fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    pub(crate) fn current(&self) -> Option<usize> {
        self.current
    }

    /// 按加入顺序追加媒体，返回首个输入在列表中的位置。
    pub(crate) fn append(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Option<usize> {
        let original_len = self.entries.len();
        let mut paths = paths.into_iter();
        let first = self.index_or_append(paths.next()?);
        for path in paths {
            self.index_or_append(path);
        }
        if self.entries.len() != original_len {
            self.save();
        }
        Some(first)
    }

    /// 已在列表中的媒体保留原顺序，新媒体排在末尾。
    pub(crate) fn select_path(&mut self, path: PathBuf) -> PathBuf {
        let original_len = self.entries.len();
        let index = self.index_or_append(path);
        self.current = Some(index);
        if self.entries.len() != original_len {
            self.save();
        }
        self.entries[index].clone()
    }

    fn index_or_append(&mut self, path: PathBuf) -> usize {
        if let Some(index) = self.entries.iter().position(|entry| entry == &path) {
            return index;
        }
        let index = self.entries.len();
        self.entries.push(path);
        index
    }

    pub(crate) fn neighbor(&self, next: bool) -> Option<usize> {
        if next {
            let index = self.current.map_or(0, |current| current + 1);
            (index < self.entries.len()).then_some(index)
        } else {
            self.current?.checked_sub(1)
        }
    }

    /// 返回删除的条目是否为当前项。删除当前项后由调用方决定下一次播放。
    pub(crate) fn remove(&mut self, index: usize) -> Option<bool> {
        self.entries.try_remove(index)?;
        let removed_current = self.current == Some(index);
        if removed_current {
            self.clear_selection();
        } else if let Some(current) = self.current
            && current > index
        {
            self.current = Some(current - 1);
        }
        self.save();
        Some(removed_current)
    }

    /// 移动条目至最终索引，同时让当前选中项继续指向同一媒体。
    pub(crate) fn move_entry(&mut self, from: usize, to: usize) -> bool {
        if from == to || from >= self.entries.len() || to >= self.entries.len() {
            return false;
        }
        if from < to {
            self.entries[from..=to].rotate_left(1);
        } else {
            self.entries[to..=from].rotate_right(1);
        }
        self.current = self.current.map(|current| {
            if current == from {
                to
            } else if from < current && current <= to {
                current - 1
            } else if to <= current && current < from {
                current + 1
            } else {
                current
            }
        });
        self.save();
        true
    }

    /// 移除失效条目并保留仍可用的当前媒体。
    pub(crate) fn prune_missing(&mut self) -> bool {
        let original_len = self.entries.len();
        let mut old_index = 0;
        let mut new_index = 0;
        let mut current = None;
        self.entries.retain(|path| {
            let keep = available(path);
            if keep && self.current == Some(old_index) {
                current = Some(new_index);
            }
            old_index += 1;
            new_index += usize::from(keep);
            keep
        });
        self.current = current;
        let changed = self.entries.len() != original_len;
        if changed {
            self.save();
        }
        changed
    }

    pub(crate) fn clear_selection(&mut self) {
        self.current = None;
    }

    fn save(&self) {
        if let Some(cache) = &self.cache
            && let Err(error) = write_cache(cache, &self.entries)
        {
            eprintln!("无法保存播放列表缓存：{error}");
        }
    }
}

fn available(path: &Path) -> bool {
    path.is_absolute() && path.is_file()
}

fn read_cache(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_CACHE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CACHE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "播放列表缓存过大",
        ));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::from)
}

fn write_cache(path: &Path, entries: &[PathBuf]) -> io::Result<()> {
    // 非 UTF-8 路径仍可在当前会话中播放，其余路径正常写入 JSON。
    let paths: Vec<_> = entries.iter().filter_map(|path| path.to_str()).collect();
    let data = serde_json::to_vec(&paths)?;
    if data.len() > MAX_CACHE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "播放列表缓存过大",
        ));
    }
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "播放列表缓存缺少目录"))?;
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(&data)?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn create_files(directory: &Path, names: &[&str]) -> io::Result<Vec<PathBuf>> {
        names
            .iter()
            .map(|name| {
                let path = directory.join(name);
                File::create(&path)?;
                Ok(path)
            })
            .collect()
    }

    #[test]
    fn append_preserves_order_and_existing_selection() {
        let mut playlist = Playlist::default();
        assert_eq!(playlist.append([]), None, "空批次没有首项");
        assert_eq!(playlist.append(paths(&["a", "b", "a"])), Some(0));
        assert_eq!(playlist.select_path(PathBuf::from("b")), PathBuf::from("b"));
        assert_eq!(playlist.append(paths(&["b", "c", "d", "c"])), Some(1));
        assert_eq!(playlist.entries(), paths(&["a", "b", "c", "d"]));
        assert_eq!(playlist.current(), Some(1), "追加媒体不切换当前项");
        assert_eq!(playlist.select_path(PathBuf::from("e")), PathBuf::from("e"));
        assert_eq!(playlist.current(), Some(4));
    }

    #[test]
    fn move_tracks_the_current_media_across_every_index_direction() {
        let entries = paths(&["a", "b", "c", "d"]);
        for (index, active) in entries.iter().enumerate() {
            for from in 0..entries.len() {
                for to in 0..entries.len() {
                    let mut playlist = Playlist::default();
                    playlist.append(entries.clone());
                    playlist.select_path(active.clone());

                    assert_eq!(playlist.move_entry(from, to), from != to);
                    let mut expected = entries.clone();
                    let moved = expected.remove(from);
                    expected.insert(to, moved);
                    assert_eq!(
                        playlist.entries(),
                        expected,
                        "从 {from} 移到 {to} 后的完整顺序"
                    );
                    assert_eq!(
                        playlist
                            .current()
                            .map(|current| &playlist.entries()[current]),
                        Some(active),
                        "移动 {from} 到 {to} 时应继续选中 {index} 对应的媒体",
                    );
                }
            }
        }
    }

    #[test]
    fn remove_and_neighbor_keep_the_current_item_until_it_is_removed() {
        let mut playlist = Playlist::default();
        assert_eq!(playlist.neighbor(true), None);
        playlist.append(paths(&["a", "b", "c"]));
        assert_eq!(playlist.neighbor(true), Some(0));
        assert_eq!(playlist.neighbor(false), None);
        playlist.select_path(PathBuf::from("b"));
        assert_eq!(playlist.neighbor(false), Some(0));
        assert_eq!(playlist.neighbor(true), Some(2));

        assert!(!playlist.move_entry(0, 3), "超出列表的排序请求无效");
        assert!(!playlist.move_entry(usize::MAX, 0));
        assert_eq!(playlist.remove(3), None);
        assert_eq!(playlist.remove(usize::MAX), None);
        assert_eq!(playlist.current(), Some(1));
        assert_eq!(playlist.entries(), paths(&["a", "b", "c"]));
        assert_eq!(playlist.remove(0), Some(false));
        assert_eq!(playlist.current(), Some(0));
        assert_eq!(playlist.entries(), paths(&["b", "c"]));
        assert_eq!(playlist.remove(1), Some(false));
        assert_eq!(playlist.neighbor(true), None, "结束时不自动循环到开头");
        assert_eq!(playlist.remove(0), Some(true));
        assert_eq!(playlist.current(), None);
    }

    #[test]
    fn load_rewrites_stale_paths_and_persists_queue_edits() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let cache = directory.path().join("playlist.json");
        let entries = create_files(directory.path(), &["a.mp4", "b.mp4", "c.mp4"])?;
        write_cache(
            &cache,
            &[
                entries[1].clone(),
                directory.path().join("missing.mp4"),
                entries[0].clone(),
                entries[1].clone(),
                PathBuf::from("relative.mp4"),
                directory.path().to_owned(),
            ],
        )?;

        let mut playlist = Playlist::load_from(cache.clone());
        assert_eq!(
            playlist.entries(),
            &[entries[1].clone(), entries[0].clone()]
        );
        assert_eq!(read_cache(&cache)?, playlist.entries());
        playlist.select_path(entries[2].clone());
        assert!(playlist.move_entry(2, 0));
        assert_eq!(playlist.remove(1), Some(false));

        let reopened = Playlist::load_from(cache);
        assert_eq!(
            reopened.entries(),
            &[entries[2].clone(), entries[0].clone()]
        );
        assert_eq!(reopened.current(), None, "当前项仅属于当前会话");
        Ok(())
    }

    #[test]
    fn prune_missing_preserves_current_index_and_updates_cache() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let cache = directory.path().join("playlist.json");
        let entries = create_files(directory.path(), &["a.mp4", "b.mp4", "c.mp4"])?;
        let mut playlist = Playlist::load_from(cache.clone());
        playlist.append(entries.clone());
        playlist.select_path(entries[1].clone());

        fs::remove_file(&entries[0])?;
        assert!(playlist.prune_missing());
        assert_eq!(playlist.current(), Some(0));
        assert_eq!(read_cache(&cache)?, entries[1..]);

        fs::remove_file(&entries[1])?;
        assert!(playlist.prune_missing());
        assert_eq!(playlist.current(), None);
        assert_eq!(read_cache(&cache)?, entries[2..]);
        assert!(!playlist.prune_missing());
        Ok(())
    }

    #[test]
    fn corrupt_cache_recovers_and_failed_writes_keep_session_queue() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let cache = directory.path().join("playlist.json");
        let entries = create_files(directory.path(), &["a.mp4"])?;
        fs::write(&cache, b"{")?;
        let mut playlist = Playlist::load_from(cache.clone());
        assert!(playlist.entries().is_empty());
        playlist.append(entries.clone());
        assert_eq!(read_cache(&cache)?, entries);

        let unreachable_cache = cache.join("playlist.json");
        let mut playlist = Playlist::load_from(unreachable_cache);
        playlist.select_path(entries[0].clone());
        assert_eq!(playlist.entries(), entries);
        assert_eq!(playlist.current(), Some(0));
        Ok(())
    }
}
