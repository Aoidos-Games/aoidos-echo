//! 持有发行锁时切换输出目录。恢复记录独立于常规发行包，避免把另一个合法包当成备份。

use std::fs;
use std::path::{Path, PathBuf};

use aoidos_platform::{FileLock, exists_without_following};
use yuki_xtask::Result;
use yuki_xtask::tools::Staging;

use super::{check_output, is_owned_package_directory};

const TARGET_MARKER: &str = ".aoidos-echo-restore-target";

struct Recovery<'a> {
    root: PathBuf,
    name: &'a [u8],
}

impl<'a> Recovery<'a> {
    fn for_output(output: &'a Path) -> Result<Self> {
        Ok(Self {
            root: output.with_added_extension("aoidos-echo-previous"),
            name: output
                .file_name()
                .ok_or("发行输出缺少目录名")?
                .as_encoded_bytes(),
        })
    }

    fn previous(&self) -> PathBuf {
        self.root.join("previous")
    }

    fn marker(&self) -> PathBuf {
        self.root.join(TARGET_MARKER)
    }

    fn scratch(&self) -> Result<Staging> {
        Ok(Staging::create(
            self.root.parent().ok_or("恢复记录缺少父目录")?,
            "echo-recovery",
        )?)
    }

    fn reserve(&self) -> Result {
        // 在锁内整目录切换，写入标记期间进程中断不会在固定路径留下半份记录。
        let scratch = self.scratch()?;
        let prepared = scratch.path().join("prepared");
        fs::create_dir(&prepared)?;
        fs::write(prepared.join(TARGET_MARKER), self.name)?;
        if exists_without_following(&self.root)? {
            return Err(format!("保留已占用的恢复路径 {}", self.root.display()).into());
        }
        fs::rename(prepared, &self.root)?;
        Ok(())
    }

    fn owned(&self) -> bool {
        fs::symlink_metadata(&self.root).is_ok_and(|m| m.is_dir())
            && fs::symlink_metadata(self.marker()).is_ok_and(|m| m.is_file())
            && fs::read(self.marker()).is_ok_and(|name| name == self.name)
            && fs::read_dir(&self.root).is_ok_and(|mut entries| {
                entries.all(|entry| {
                    entry.is_ok_and(|e| e.path() == self.marker() || e.path() == self.previous())
                })
            })
    }

    fn retire(&self) -> Result {
        // 同样先移出完整记录，再释放临时树。绝不把残留的旧包交给暂存守卫。
        if !self.owned() || exists_without_following(&self.previous())? {
            return Err(format!("恢复目录仍在使用 {}", self.root.display()).into());
        }
        let scratch = self.scratch()?;
        fs::rename(&self.root, scratch.path().join("retired"))?;
        Ok(())
    }
}

// 另一个检出可把恢复路径本身用作输出名。同一父目录中的发布和恢复必须共用一把锁。
pub(super) fn lock_output(output: &Path) -> Result<FileLock> {
    let parent = output.parent().ok_or("发行输出缺少父目录")?;
    fs::create_dir_all(parent)?;
    let lock = FileLock::acquire(
        &parent.join(".aoidos-echo-package.lock"),
        std::time::Duration::ZERO,
    )?;
    prepare_output(output)?;
    Ok(lock)
}

fn prepare_output(output: &Path) -> Result {
    check_output(output)?;
    let recovery = Recovery::for_output(output)?;
    if !exists_without_following(&recovery.root)? {
        return Ok(());
    }
    let previous = recovery.previous();
    if !recovery.owned() {
        return Err(format!("保留未知目录，请核对 {}", recovery.root.display()).into());
    }
    if exists_without_following(&previous)? {
        if exists_without_following(output)? || !is_owned_package_directory(&previous) {
            return Err(format!("保留已有备份，请核对 {}", previous.display()).into());
        }
        fs::rename(&previous, output).map_err(|error| {
            format!(
                "恢复发行目录失败：{error}，原目录保留在 {}",
                previous.display()
            )
        })?;
    }
    recovery.retire()
}

pub(super) fn publish_package(stage: &Path, output: &Path) -> Result {
    check_output(output)?;
    let recovery = Recovery::for_output(output)?;
    recovery.reserve()?;
    let previous = recovery.previous();
    let result = crate::publish::replace_tree(stage, output, &previous);
    if let Err(error) = recovery.retire() {
        eprintln!("恢复目录 {} 清理失败：{error}", recovery.root.display());
    }
    result
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::super::{MARKER_CONTENT, PACKAGE_MARKER};
    use super::*;

    fn write_package(path: &Path, value: &str) -> Result {
        fs::create_dir(path)?;
        fs::write(path.join(PACKAGE_MARKER), MARKER_CONTENT)?;
        fs::write(path.join("version"), value)?;
        Ok(())
    }

    #[test]
    fn interrupted_record_creation_and_retirement_do_not_block_the_next_build() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-recovery-record")?;
        let dest = temp.path().join("out");
        write_package(&dest, "keep")?;
        let recovery = Recovery::for_output(&dest)?;
        let scratch = recovery.scratch()?;
        let prepared = scratch.path().join("prepared");
        fs::create_dir(&prepared)?;
        fs::write(prepared.join(TARGET_MARKER), b"partial")?;
        prepare_output(&dest)?;
        recovery.reserve()?;
        // 首次移动旧包之前退出，下一次启动可清退完整记录。
        prepare_output(&dest)?;
        assert!(!recovery.root.try_exists()?);
        recovery.reserve()?;
        fs::rename(&recovery.root, scratch.path().join("retired"))?;
        prepare_output(&dest)?;
        assert_eq!(fs::read(dest.join("version"))?, b"keep");
        fs::create_dir(&recovery.root)?;
        let Err(error) = recovery.reserve() else {
            return Err("构建期间新出现的目录不得被接管".into());
        };
        assert!(error.to_string().contains("保留已占用"), "{error}");
        assert_eq!(fs::read_dir(&recovery.root)?.count(), 0);
        Ok(())
    }

    #[test]
    fn competing_publishers_cannot_recover_an_active_switch() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-publish-lock")?;
        let dest = temp.path().join("out");
        let lock = lock_output(&dest)?;
        let recovery = Recovery::for_output(&dest)?;
        recovery.reserve()?;
        write_package(&recovery.previous(), "old")?;
        for competing in [&dest, &recovery.root] {
            let Err(error) = lock_output(competing) else {
                return Err(format!("并行发布必须互斥：{}", competing.display()).into());
            };
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .map(std::io::Error::kind),
                Some(std::io::ErrorKind::TimedOut)
            );
        }
        assert!(!dest.try_exists()?);
        drop(lock);
        let _next = lock_output(&dest)?;
        assert_eq!(fs::read(dest.join("version"))?, b"old");
        Ok(())
    }

    #[test]
    fn normal_package_at_recovery_path_is_never_moved() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-collision")?;
        let dest = temp.path().join("players");
        let other = temp.path().join("players.aoidos-echo-previous");
        let candidate = temp.path().join("candidate");
        write_package(&candidate, "independent")?;
        publish_package(&candidate, &other)?;
        let Err(error) = prepare_output(&dest) else {
            return Err("不应把独立发行包当作备份".into());
        };
        assert!(error.to_string().contains("保留未知目录"), "{error}");
        assert!(!dest.try_exists()?);
        assert_eq!(fs::read(other.join("version"))?, b"independent");
        Ok(())
    }

    #[test]
    fn interrupted_publish_recovers_only_its_own_missing_output() -> Result {
        let temp = Staging::create(&std::env::temp_dir(), "echo-interrupted")?;
        let dest = temp.path().join("players.v1");
        let recovery = Recovery::for_output(&dest)?;
        recovery.reserve()?;
        write_package(&recovery.previous(), "old")?;
        fs::write(recovery.marker(), b"players.v2")?;
        let Err(error) = prepare_output(&dest) else {
            return Err("不得恢复其他目标的备份".into());
        };
        assert!(error.to_string().contains("保留未知目录"), "{error}");
        assert!(!dest.try_exists()?);
        fs::write(recovery.marker(), recovery.name)?;
        prepare_output(&dest)?;
        assert_eq!(fs::read(dest.join("version"))?, b"old");
        assert!(!recovery.root.try_exists()?);
        recovery.reserve()?;
        write_package(&recovery.previous(), "older")?;
        let Err(error) = prepare_output(&dest) else {
            return Err("两份发行目录共存时应保留两者".into());
        };
        assert!(error.to_string().contains("保留已有备份"), "{error}");
        assert_eq!(fs::read(recovery.previous().join("version"))?, b"older");
        assert_eq!(fs::read(dest.join("version"))?, b"old");
        Ok(())
    }
}
