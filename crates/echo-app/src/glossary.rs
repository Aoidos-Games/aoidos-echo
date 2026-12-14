//! 桌面术语表读写。文件内容与命令行及 Sidecar 的 JSON 词条格式一致。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aoidos_platform::FileLock;

const MAX_GLOSSARY_BYTES: usize = 64 * 1024;
type Terms = BTreeMap<String, String>;

pub(crate) struct GlossaryStore {
    path: Option<PathBuf>,
    terms: Terms,
    load_error: Option<String>,
}

impl GlossaryStore {
    pub(crate) fn load_at(path: Option<PathBuf>) -> Self {
        let mut store = Self {
            path,
            terms: Terms::new(),
            load_error: None,
        };
        let _ = store.reload();
        store
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub(crate) fn terms(&self) -> &Terms {
        &self.terms
    }

    pub(crate) fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub(crate) fn reload(&mut self) -> Result<(), String> {
        let result = self
            .store_path()
            .and_then(|path| read_store(path).map_err(|error| error.to_string()));
        match result {
            Ok(terms) => {
                self.terms = terms;
                self.load_error = None;
                Ok(())
            }
            Err(error) => {
                self.load_error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// 新增词条或编辑指定原文。改名与现有词条冲突时保留两条记录。
    pub(crate) fn save_term(
        &mut self,
        original_source: Option<&str>,
        source: &str,
        target: &str,
    ) -> Result<(), String> {
        validate_term(source, target).map_err(|error| error.to_string())?;
        self.update(|terms| {
            if original_source != Some(source) && terms.contains_key(source) {
                return Err("已存在相同的原文".into());
            }
            if let Some(original_source) = original_source
                && terms.remove(original_source).is_none()
            {
                return Err("要编辑的词条已不存在".into());
            }
            terms.insert(source.to_owned(), target.to_owned());
            Ok(())
        })
    }

    pub(crate) fn remove_term(&mut self, source: &str) -> Result<(), String> {
        self.update(|terms| {
            if terms.remove(source).is_none() {
                return Err("要删除的词条已不存在".into());
            }
            Ok(())
        })
    }

    /// 导入词条按原文覆盖，保留其余词条。
    pub(crate) fn import(&mut self, path: &Path) -> Result<(), String> {
        if same_destination(path, self.store_path()?) {
            return self.reload();
        }
        let incoming = read_terms(path).map_err(|error| error.to_string())?;
        self.update(|terms| {
            terms.extend(incoming);
            Ok(())
        })
    }

    pub(crate) fn export(&self, path: &Path) -> Result<(), String> {
        let store_path = self.store_path()?;
        let lock_path = store_path.with_extension("lock");
        if [store_path, lock_path.as_path()]
            .into_iter()
            .any(|internal| same_destination(path, internal))
        {
            return Err("请选择术语表配置文件之外的导出位置".into());
        }
        let terms = read_store(store_path).map_err(|error| error.to_string())?;
        write_terms(path, &terms).map_err(|error| error.to_string())
    }

    fn store_path(&self) -> Result<&Path, String> {
        self.path().ok_or_else(|| "无法确定术语表配置目录".into())
    }

    fn update(
        &mut self,
        change: impl FnOnce(&mut Terms) -> Result<(), String>,
    ) -> Result<(), String> {
        let path = self.store_path()?;
        fs::create_dir_all(parent_directory(path)).map_err(|error| error.to_string())?;
        let _lock =
            FileLock::acquire(&path.with_extension("lock"), Duration::ZERO).map_err(|error| {
                match error.kind() {
                    std::io::ErrorKind::TimedOut if error.raw_os_error().is_none() => {
                        "其他实例正在保存术语表，请稍后重试".to_owned()
                    }
                    _ => error.to_string(),
                }
            })?;
        // 锁内读取最新快照，避免其他实例已保存的不相关词条被覆盖。
        let mut terms = read_store(path).map_err(|error| error.to_string())?;
        change(&mut terms)?;
        write_terms(path, &terms).map_err(|error| error.to_string())?;
        self.terms = terms;
        self.load_error = None;
        Ok(())
    }
}

pub(crate) fn paths(media: Option<&Path>) -> [Option<PathBuf>; 3] {
    let global =
        aoidos_platform::dirs::config_dir("aoidos-echo").map(|dir| dir.join("glossary.json"));
    let series = media
        .and_then(Path::parent)
        .map(|dir| dir.join("glossary.json"));
    let video = media.map(|path| path.with_extension("glossary.json"));
    [global, series, video]
}

pub(crate) fn playback_path(media: &Path) -> Option<PathBuf> {
    paths(Some(media))
        .into_iter()
        .rev()
        .flatten()
        .find(|path| path.is_file())
}

fn read_store(path: &Path) -> io::Result<Terms> {
    match read_terms(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Terms::new()),
        result => result,
    }
}

fn read_terms(path: &Path) -> io::Result<Terms> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "术语表须为普通文件",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_GLOSSARY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    check_size(bytes.len())?;
    let terms: Terms = serde_json::from_slice(&bytes)?;
    for (source, target) in &terms {
        validate_term(source, target)?;
    }
    Ok(terms)
}

fn validate_term(source: &str, target: &str) -> io::Result<()> {
    if source.trim().is_empty() || target.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "术语表不能包含空原文或空译文",
        ));
    }
    Ok(())
}

fn check_size(size: usize) -> io::Result<()> {
    if size > MAX_GLOSSARY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "术语表超过 64 KiB",
        ));
    }
    Ok(())
}

fn write_terms(path: &Path, terms: &Terms) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(terms)?;
    check_size(bytes.len())?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent_directory(path))?;
    temporary.write_all(&bytes)?;
    temporary.flush()?;
    temporary.persist(path)?;
    Ok(())
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn same_destination(left: &Path, right: &Path) -> bool {
    fn canonical_destination(path: &Path) -> Option<PathBuf> {
        path.canonicalize().ok().or_else(|| {
            let name = path.file_name()?;
            let parent = parent_directory(path).canonicalize().ok()?;
            Some(parent.join(name))
        })
    }
    left == right
        || matches!(
            (canonical_destination(left), canonical_destination(right)),
            (Some(left), Some(right)) if left == right
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_file(directory: &Path) -> PathBuf {
        directory.join("echo").join("glossary.json")
    }

    #[test]
    fn video_glossary_takes_precedence_over_the_folder_glossary() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let media = directory.path().join("episode.mkv");
        let folder_scope = directory.path().join("glossary.json");
        let video_scope = media.with_extension("glossary.json");
        fs::write(&folder_scope, r#"{"A":"甲"}"#)?;
        assert_eq!(playback_path(&media), Some(folder_scope.clone()));
        fs::write(&video_scope, r#"{"A":"乙"}"#)?;
        assert_eq!(playback_path(&media), Some(video_scope.clone()));
        fs::remove_file(&video_scope)?;
        assert_eq!(playback_path(&media), Some(folder_scope));
        Ok(())
    }

    #[test]
    fn edits_and_export_round_trip_with_cli() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let config = settings_file(directory.path());
        let mut store = GlossaryStore::load_at(Some(config.clone()));
        assert_eq!(store.path(), Some(config.as_path()));
        assert_eq!(store.load_error(), None);
        store.save_term(None, "Night City", "夜之城")?;
        store.save_term(Some("Night City"), "Night City", "夜城")?;
        store.save_term(Some("Night City"), "NC", "夜之城")?;
        store.save_term(None, "Johnny", "强尼")?;
        store.remove_term("Johnny")?;

        let reopened = GlossaryStore::load_at(Some(config));
        let expected = Terms::from([("NC".into(), "夜之城".into())]);
        assert_eq!(reopened.terms(), &expected);
        let exported = directory.path().join("export.json");
        reopened.export(&exported)?;
        let read = echo_inference::load_glossary(&exported).map_err(|error| error.to_string())?;
        assert_eq!(read, expected);
        Ok(())
    }

    #[test]
    fn conflicts_and_missing_terms_do_not_modify_current_snapshot() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let mut store = GlossaryStore::load_at(Some(settings_file(directory.path())));
        store.save_term(None, "Alice", "爱丽丝")?;
        store.save_term(None, "Bob", "鲍勃")?;
        let before = store.terms().clone();
        assert_eq!(
            store.save_term(None, "Alice", "艾丽丝"),
            Err("已存在相同的原文".into()),
        );
        assert_eq!(
            store.save_term(Some("Bob"), "Alice", "艾丽丝"),
            Err("已存在相同的原文".into()),
        );
        assert_eq!(
            store.save_term(Some("Missing"), "Mallory", "马洛里"),
            Err("要编辑的词条已不存在".into()),
        );
        assert_eq!(
            store.remove_term("Missing"),
            Err("要删除的词条已不存在".into())
        );
        assert_eq!(store.terms(), &before);
        store.reload()?;
        assert_eq!(store.terms(), &before);
        Ok(())
    }

    #[test]
    fn import_overwrites_matching_terms_and_rejects_invalid_input() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let mut store = GlossaryStore::load_at(Some(settings_file(directory.path())));
        store.save_term(None, "A", "甲")?;
        store.save_term(None, "B", "乙")?;
        let path = directory.path().join("import.json");
        fs::write(&path, r#"{"A":"壹","C":"丙"}"#).map_err(|error| error.to_string())?;
        store.import(&path)?;
        assert_eq!(
            store.terms(),
            &Terms::from([
                ("A".into(), "壹".into()),
                ("B".into(), "乙".into()),
                ("C".into(), "丙".into()),
            ]),
        );

        let expected = store.terms().clone();
        for invalid in [r#"{"A":42}"#, r#"{"A":" "}"#, r#"["A"]"#] {
            fs::write(&path, invalid).map_err(|error| error.to_string())?;
            assert!(
                store.import(&path).is_err(),
                "非术语映射不能导入：{invalid}"
            );
        }
        fs::write(&path, vec![b' '; MAX_GLOSSARY_BYTES + 1]).map_err(|error| error.to_string())?;
        assert_eq!(store.import(&path), Err("术语表超过 64 KiB".into()));
        assert_eq!(store.terms(), &expected);
        store.reload()?;
        assert_eq!(store.terms(), &expected);
        Ok(())
    }

    #[test]
    fn independent_instances_merge_field_edits_under_lock() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = settings_file(directory.path());
        let mut first = GlossaryStore::load_at(Some(path.clone()));
        let mut second = GlossaryStore::load_at(Some(path.clone()));
        first.save_term(None, "A", "甲")?;
        let lock = FileLock::acquire(&path.with_extension("lock"), Duration::ZERO)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            second.save_term(None, "B", "乙"),
            Err("其他实例正在保存术语表，请稍后重试".to_owned())
        );
        assert!(second.terms().is_empty(), "保存失败时保留当前实例的快照");
        assert_eq!(
            read_store(&path).map_err(|error| error.to_string())?,
            *first.terms()
        );
        drop(lock);
        second.save_term(None, "B", "乙")?;
        first.save_term(Some("A"), "A", "壹")?;
        second.reload()?;
        assert_eq!(
            first.terms(),
            &Terms::from([("A".into(), "壹".into()), ("B".into(), "乙".into())]),
        );
        assert_eq!(second.terms(), first.terms());
        Ok(())
    }

    #[test]
    fn broken_config_is_preserved_until_repaired() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path().join("glossary.json");
        fs::write(&path, b"{").map_err(|error| error.to_string())?;
        let mut store = GlossaryStore::load_at(Some(path.clone()));
        assert!(store.load_error().is_some(), "损坏配置应向界面报告");
        assert!(
            store.save_term(None, "A", "甲").is_err(),
            "修改前读取损坏文件应失败"
        );
        assert_eq!(fs::read(&path).map_err(|error| error.to_string())?, b"{");
        fs::write(&path, b"{}").map_err(|error| error.to_string())?;
        store.reload()?;
        assert_eq!(store.load_error(), None);
        store.save_term(None, "A", "甲")?;
        for internal in [&path, &path.with_extension("lock")] {
            assert_eq!(
                store.export(internal),
                Err("请选择术语表配置文件之外的导出位置".into()),
            );
        }
        Ok(())
    }
}
