//! 欢迎页的最近播放列表。只在成功呈现首帧后记录媒体路径。

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const MAX_RECENT: usize = 5;
const MAX_HISTORY_BYTES: u64 = 1024 * 1024;
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(20);

enum WriteRequest {
    Remember(PathBuf),
    #[cfg(test)]
    Barrier(Sender<()>),
}

pub(crate) struct RecentHistory {
    paths: Vec<PathBuf>,
    writer: Option<HistoryWriter>,
}

struct HistoryWriter {
    sender: Sender<WriteRequest>,
    done: Receiver<()>,
    shutdown_deadline: Arc<OnceLock<Instant>>,
}

impl RecentHistory {
    pub(crate) fn load() -> Self {
        let file = aoidos_platform::dirs::data_dir("aoidos-echo")
            .map(|directory| directory.join("recent-media.json"));
        let paths = file.as_deref().map_or_else(Vec::new, read_paths);
        Self::new(file, paths)
    }

    fn new(file: Option<PathBuf>, paths: Vec<PathBuf>) -> Self {
        let writer = if let Some(file) = file {
            let (sender, receiver) = mpsc::channel();
            let (done_sender, done_receiver) = mpsc::channel();
            let shutdown_deadline = Arc::new(OnceLock::new());
            let worker_deadline = Arc::clone(&shutdown_deadline);
            match std::thread::Builder::new()
                .name("recent-history".into())
                .spawn(move || {
                    for request in receiver {
                        match request {
                            WriteRequest::Remember(path) => {
                                if let Err(error) = write_recent(&file, &path, &worker_deadline) {
                                    eprintln!("无法保存最近播放记录：{error}");
                                }
                            }
                            #[cfg(test)]
                            WriteRequest::Barrier(done) => {
                                let _ = done.send(());
                            }
                        }
                    }
                    let _ = done_sender.send(());
                }) {
                Ok(_) => Some(HistoryWriter {
                    sender,
                    done: done_receiver,
                    shutdown_deadline,
                }),
                Err(error) => {
                    eprintln!("无法启动最近播放记录后台线程：{error}");
                    None
                }
            }
        } else {
            None
        };
        Self { paths, writer }
    }

    pub(crate) fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub(crate) fn remember(&mut self, path: PathBuf) {
        promote(&mut self.paths, &path);
        if path.to_str().is_some()
            && let Some(writer) = &self.writer
            && let Err(error) = writer.sender.send(WriteRequest::Remember(path))
        {
            eprintln!("无法保存最近播放记录：{error}");
        }
    }

    pub(crate) fn finish_writes(&mut self) {
        if let Some(writer) = self.writer.take() {
            let _ = writer.shutdown_deadline.set(Instant::now() + SHUTDOWN_WAIT);
            drop(writer.sender);
            if writer
                .done
                .recv_timeout(SHUTDOWN_WAIT + Duration::from_millis(500))
                .is_err()
            {
                eprintln!("等待最近播放记录保存超时");
            }
        }
    }
}

impl Drop for RecentHistory {
    fn drop(&mut self) {
        self.finish_writes();
    }
}

fn promote(paths: &mut Vec<PathBuf>, path: &Path) {
    paths.retain(|previous| previous != path);
    paths.insert(0, path.to_owned());
    paths.truncate(MAX_RECENT);
}

fn read_paths(file: &Path) -> Vec<PathBuf> {
    let Ok(input) = File::open(file) else {
        return Vec::new();
    };
    let Ok(paths) = serde_json::from_reader::<_, Vec<PathBuf>>(input.take(MAX_HISTORY_BYTES))
    else {
        return Vec::new();
    };
    paths
        .into_iter()
        .filter(|path| path.is_absolute())
        .take(MAX_RECENT)
        .collect()
}

fn write_recent(file: &Path, path: &Path, shutdown_deadline: &OnceLock<Instant>) -> io::Result<()> {
    let Some(directory) = file.parent() else {
        return Err(io::Error::other("最近播放记录缺少父目录"));
    };
    std::fs::create_dir_all(directory)?;

    // 独立锁文件覆盖读取、合并与替换，另一个实例仍可读取替换前的完整列表。
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(file.with_extension("lock"))?;
    loop {
        if shutdown_deadline
            .get()
            .is_some_and(|deadline| Instant::now() >= *deadline)
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "等待最近播放记录锁超时",
            ));
        }
        match lock.try_lock().map_err(io::Error::from) {
            Ok(()) => break,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(LOCK_RETRY);
            }
            Err(error) => return Err(error),
        }
    }

    let mut paths = read_paths(file);
    promote(&mut paths, path);
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut temporary, &paths)?;
    temporary.flush()?;
    temporary.persist(file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_instances_and_recovers_from_a_damaged_history() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("recent-media.json");
        std::fs::write(&file, "partial JSON")?;

        let originals: Vec<_> = (0..6)
            .map(|index| dir.path().join(format!("视频 {index}.mkv")))
            .collect();
        let mut first = RecentHistory::new(Some(file.clone()), read_paths(&file));
        for path in &originals {
            first.remember(path.clone());
        }
        drop(first);
        let mut second = RecentHistory::new(Some(file.clone()), read_paths(&file));
        second.remember(originals[1].clone());
        drop(second);

        let expected = [1, 5, 4, 3, 2].map(|index| originals[index].clone());
        assert_eq!(read_paths(&file), expected);
        Ok(())
    }

    #[test]
    fn held_lock_is_retried_without_blocking_remember() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("recent-media.json");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(file.with_extension("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let mut history = RecentHistory::new(Some(file.clone()), Vec::new());
        let first = dir.path().join("first.mkv");
        let second = dir.path().join("second.mkv");
        history.remember(first.clone());
        history.remember(second.clone());
        let (sender, receiver) = mpsc::channel();
        history
            .writer
            .as_ref()
            .ok_or_else(|| io::Error::other("后台线程未启动"))?
            .sender
            .send(WriteRequest::Barrier(sender))
            .map_err(io::Error::other)?;
        assert!(receiver.recv_timeout(Duration::from_millis(2100)).is_err());
        drop(lock);
        receiver
            .recv_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        assert_eq!(read_paths(&file), vec![second, first]);
        Ok(())
    }

    #[test]
    fn expired_shutdown_deadline_stops_lock_retry() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("recent-media.json");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(file.with_extension("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let deadline = OnceLock::new();
        let _ = deadline.set(Instant::now());
        let error = write_recent(&file, &dir.path().join("video.mkv"), &deadline).err();
        assert_eq!(
            error.map(|error| error.kind()),
            Some(io::ErrorKind::TimedOut)
        );
        Ok(())
    }
}
