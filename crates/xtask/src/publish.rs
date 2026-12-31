//! SDK 和发行包共用的目录切换。调用方持有各自的锁并检查目标归属。

use std::fs;
use std::path::Path;

use aoidos_platform::exists_without_following;
use yuki_xtask::Result;

/// 候选树、目标和备份须位于同一文件系统。两次重命名之间目标可短暂缺失。
/// 恢复失败时将旧树留在暂存目录外，避免守卫析构时将它一并清理。
pub(super) fn replace_tree(candidate: &Path, target: &Path, backup: &Path) -> Result {
    if exists_without_following(backup)? {
        return Err(format!("保留已有备份，拒绝覆盖 {}", backup.display()).into());
    }
    let had_target = exists_without_following(target)?;
    if had_target {
        fs::rename(target, backup)
            .map_err(|error| format!("备份 {} 失败：{error}", target.display()))?;
    }
    if let Err(error) = fs::rename(candidate, target) {
        if had_target && let Err(rollback) = fs::rename(backup, target) {
            return Err(format!(
                "发布 {} 失败：{error}，恢复失败：{rollback}，原目录保留在 {}",
                target.display(),
                backup.display()
            )
            .into());
        }
        return Err(format!("发布 {} 失败：{error}", target.display()).into());
    }
    if had_target && let Err(error) = fs::remove_dir_all(backup) {
        eprintln!(
            "已发布 {}，旧目录 {} 清理失败：{error}",
            target.display(),
            backup.display()
        );
    }
    Ok(())
}

#[cfg(all(test, not(miri)))]
#[test]
fn a_preexisting_backup_is_never_replaced() -> Result {
    let temp = yuki_xtask::tools::Staging::create(&std::env::temp_dir(), "echo-backup")?;
    let backup = temp.path().join("backup");
    let target = temp.path().join("out");
    let next = temp.path().join("next");
    fs::create_dir(&next)?;
    fs::write(&backup, "keep")?;
    let Err(error) = replace_tree(&next, &target, &backup) else {
        return Err("已有备份时不得发布".into());
    };
    assert!(error.to_string().contains("拒绝覆盖"), "{error}");
    assert_eq!(fs::read(backup)?, b"keep");
    assert!(!target.try_exists()?);
    assert!(next.is_dir());
    Ok(())
}
