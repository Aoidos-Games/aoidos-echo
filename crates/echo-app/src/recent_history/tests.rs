//! 最近播放的跨实例合并、写入故障和退出回归。

use super::*;

fn hold_lock(file: &Path) -> io::Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(file.with_extension("lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    Ok(lock)
}

#[test]
fn burst_behind_a_busy_lock_keeps_the_newest_five_at_shutdown() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("recent-media.json");
    let lock = hold_lock(&file)?;
    let mut history = RecentHistory::new(Some(file.clone()), Vec::new());
    for index in 0..8_192 {
        history.remember(dir.path().join(format!("video-{index}.mkv")));
    }
    history.remember(dir.path().join("video-8189.mkv"));
    let newest = [8189, 8191, 8190, 8188, 8187].map(|i| dir.path().join(format!("video-{i}.mkv")));
    assert_eq!(history.paths(), newest);
    let pending = &history
        .writer
        .as_ref()
        .ok_or_else(|| io::Error::other("后台线程未启动"))?
        .pending;
    assert_eq!(pending.paths().as_slice(), newest);
    drop(lock);
    history.finish_writes();
    assert_eq!(read_paths(&file)?, newest);
    Ok(())
}

#[test]
fn stale_instance_does_not_revive_an_evicted_path() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("recent-media.json");
    let stale = dir.path().join("old.mkv");
    std::fs::write(&file, serde_json::to_vec(std::slice::from_ref(&stale))?)?;

    let originals: Vec<_> = (0..6)
        .map(|index| dir.path().join(format!("视频 {index}.mkv")))
        .collect();
    let mut first = RecentHistory::new(Some(file.clone()), read_paths(&file)?);
    // 第二个实例在第一个实例写入前启动，保存时必须看到对方的新记录。
    let mut second = RecentHistory::new(Some(file.clone()), read_paths(&file)?);
    for path in &originals {
        first.remember(path.clone());
    }
    drop(first);
    assert_eq!(second.paths(), std::slice::from_ref(&stale));
    assert!(!read_paths(&file)?.contains(&stale));
    second.remember(originals[1].clone());
    drop(second);

    let expected = [1, 5, 4, 3, 2].map(|index| originals[index].clone());
    assert_eq!(read_paths(&file)?, expected);
    Ok(())
}

#[test]
fn held_lock_is_retried_without_blocking_remember() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("recent-media.json");
    let lock = hold_lock(&file)?;
    let mut history = RecentHistory::new(Some(file.clone()), Vec::new());
    let first = dir.path().join("first.mkv");
    let second = dir.path().join("second.mkv");
    history.remember(first.clone());
    history.remember(second.clone());
    let writer = history
        .writer
        .as_ref()
        .ok_or_else(|| io::Error::other("后台线程未启动"))?;
    assert!(matches!(
        writer
            .done
            .recv_timeout(SHUTDOWN_WAIT + Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(
        writer.pending.paths().as_slice(),
        &[second.clone(), first.clone()]
    );
    assert!(!file.try_exists()?);
    drop(lock);
    // 退出也会主动唤醒。必须在实例仍存活时观察到文件更新，避免掩盖运行时漏唤醒。
    let expected = [second, first];
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let saved = read_paths(&file)?;
        if saved == expected {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "后台未及时写入，实际记录为 {saved:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    history.finish_writes();
    assert_eq!(read_paths(&file)?, expected);
    Ok(())
}

#[test]
fn failed_write_preserves_updates_that_arrived_during_io() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("recent-media.json");
    let pending = PendingHistory::default();
    let path = |i| dir.path().join(format!("{i}.mkv"));
    for i in 0..5 {
        promote(&mut pending.paths(), path(i));
    }
    let failed = pending.flush(|latest| {
        assert_eq!(latest, [4, 3, 2, 1, 0].map(path));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut newer = pending
                    .paths
                    .try_lock()
                    .unwrap_or_else(|_| panic!("写磁盘时不应持有路径锁"));
                promote(&mut newer, path(5));
                promote(&mut newer, path(3));
            });
        });
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    });
    assert!(matches!(failed, Err(error) if error.kind() == io::ErrorKind::PermissionDenied));
    let expected = [3, 5, 4, 2, 1].map(path);
    assert_eq!(pending.paths().as_slice(), expected);
    write_recent(&file, &pending)?;
    assert_eq!(read_paths(&file)?, expected);
    assert!(pending.paths().is_empty());
    Ok(())
}

#[test]
fn corrupt_history_and_io_failures_are_distinct() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("recent-media.json");
    assert!(read_paths(&file)?.is_empty());
    std::fs::write(&file, "invalid")?;
    assert!(read_paths(&file)?.is_empty());
    let media = dir.path().join("absolute.mkv");
    let mut history = RecentHistory::new(Some(file.clone()), read_paths(&file)?);
    history.remember(media.clone());
    history.finish_writes();
    assert_eq!(read_paths(&file)?, std::slice::from_ref(&media));
    let mut encoded = serde_json::to_vec(&[media.clone(), PathBuf::from("relative.mkv")])?;
    encoded.resize(MAX_HISTORY_BYTES as usize, b' ');
    std::fs::write(&file, &encoded)?;
    assert_eq!(read_paths(&file)?, [media]);
    encoded.push(b' ');
    std::fs::write(&file, &encoded)?;
    assert!(read_paths(&file)?.is_empty());
    let blocked = dir.path().join("blocked.json");
    std::fs::create_dir(&blocked)?;
    std::fs::write(blocked.join("other"), "keep")?;
    let pending = PendingHistory::default();
    let next = dir.path().join("video.mkv");
    pending.paths().push(next.clone());
    let Err(error) = write_recent(&blocked, &pending) else {
        panic!("不可把目录当成空的记录文件");
    };
    assert_ne!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(std::fs::read(blocked.join("other"))?, b"keep");
    assert_eq!(pending.paths().as_slice(), std::slice::from_ref(&next));
    std::fs::rename(&blocked, dir.path().join("preserved"))?;
    write_recent(&blocked, &pending)?;
    assert_eq!(read_paths(&blocked)?, [next]);
    Ok(())
}

#[test]
fn expired_shutdown_deadline_stops_lock_retry() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("recent-media.json");
    let _lock = hold_lock(&file)?;
    let pending = PendingHistory::default();
    pending.paths().push(dir.path().join("video.mkv"));
    let _ = pending.shutdown_deadline.set(Instant::now());
    let error = write_recent(&file, &pending).err();
    assert_eq!(
        error.map(|error| error.kind()),
        Some(io::ErrorKind::TimedOut)
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn denied_read_or_replace_keeps_previous_file_and_retries() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir()?;
    let file = dir.path().join("recent-media.json");
    let old = dir.path().join("old.mkv");
    let next = dir.path().join("next.mkv");
    let original = serde_json::to_vec(std::slice::from_ref(&old))?;
    std::fs::write(&file, &original)?;
    let pending = PendingHistory::default();
    pending.paths().push(next.clone());
    // 首次独占禁止读取，第二次只允许 FILE_SHARE_READ，临时文件可写但不可替换目标。
    for mode in [0, 1] {
        let occupied = OpenOptions::new().read(true).share_mode(mode).open(&file)?;
        if mode == 1 {
            assert_eq!(read_paths(&file)?, std::slice::from_ref(&old));
        }
        let Err(error) = write_recent(&file, &pending) else {
            panic!("共享模式 {mode} 应拒绝本次写入");
        };
        assert!(
            matches!(error.raw_os_error(), Some(5 | 32)),
            "共享模式 {mode}：{error}"
        );
        drop(occupied);
        assert_eq!(std::fs::read(&file)?, original);
        assert_eq!(pending.paths().as_slice(), std::slice::from_ref(&next));
        assert_eq!(
            std::fs::read_dir(dir.path())?.count(),
            2,
            "不应遗留临时文件"
        );
    }
    write_recent(&file, &pending)?;
    assert_eq!(read_paths(&file)?, [next, old]);
    Ok(())
}
