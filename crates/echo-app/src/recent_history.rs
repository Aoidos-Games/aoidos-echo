//! 欢迎页的最近播放列表。只在成功呈现首帧后记录媒体路径。

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const MAX_RECENT: usize = 5;
const MAX_HISTORY_BYTES: u64 = 1024 * 1024;
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(20);

// 后台只需知道哪些路径在本轮被提升。独立实例写入的旧项在取得文件锁后再合并。
#[derive(Default)]
struct PendingHistory {
    paths: Mutex<Vec<PathBuf>>,
    shutdown_deadline: OnceLock<Instant>,
}

impl PendingHistory {
    fn paths(&self) -> MutexGuard<'_, Vec<PathBuf>> {
        self.paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn flush(&self, save: impl FnOnce(&[PathBuf]) -> io::Result<()>) -> io::Result<()> {
        let mut latest = std::mem::take(&mut *self.paths());
        if let Err(error) = save(&latest) {
            // 写入失败时保留这一批。期间新收到的记录优先，下次唤醒或退出时再试。
            let mut pending = self.paths();
            for path in pending.drain(..).rev() {
                promote(&mut latest, path);
            }
            *pending = latest;
            return Err(error);
        }
        Ok(())
    }
}

pub(crate) struct RecentHistory {
    paths: Vec<PathBuf>,
    writer: Option<HistoryWriter>,
}

struct HistoryWriter {
    wake: SyncSender<()>,
    pending: Arc<PendingHistory>,
    done: Receiver<()>,
}

impl RecentHistory {
    pub(crate) fn load() -> Self {
        let file = aoidos_platform::dirs::data_dir("aoidos-echo")
            .map(|directory| directory.join("recent-media.json"));
        let paths = file
            .as_deref()
            .and_then(|file| read_paths(file).ok())
            .unwrap_or_default();
        Self::new(file, paths)
    }

    fn new(file: Option<PathBuf>, paths: Vec<PathBuf>) -> Self {
        let writer = if let Some(file) = file {
            let (wake, receiver) = mpsc::sync_channel(1);
            let (done_sender, done) = mpsc::channel();
            let pending = Arc::new(PendingHistory::default());
            let worker = Arc::clone(&pending);
            match std::thread::Builder::new()
                .name("recent-history".into())
                .spawn(move || {
                    for () in receiver {
                        if let Err(error) = write_recent(&file, &worker) {
                            eprintln!("无法保存最近播放记录：{error}");
                        }
                    }
                    let _ = done_sender.send(());
                }) {
                Ok(_) => Some(HistoryWriter {
                    wake,
                    pending,
                    done,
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
        if path.to_str().is_some()
            && let Some(writer) = &self.writer
        {
            promote(&mut writer.pending.paths(), path.clone());
            // 满槽代表已有一次唤醒，无需等待磁盘或再排一个写入任务。
            if let Err(TrySendError::Disconnected(())) = writer.wake.try_send(()) {
                eprintln!("最近播放记录后台线程已退出");
            }
        }
        promote(&mut self.paths, path);
    }

    pub(crate) fn finish_writes(&mut self) {
        if let Some(writer) = self.writer.take() {
            let _ = writer
                .pending
                .shutdown_deadline
                .set(Instant::now() + SHUTDOWN_WAIT);
            let _ = writer.wake.try_send(());
            drop(writer.wake);
            match writer
                .done
                .recv_timeout(SHUTDOWN_WAIT + Duration::from_millis(500))
            {
                Ok(()) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => eprintln!("等待最近播放记录保存超时"),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    eprintln!("最近播放记录后台线程异常退出")
                }
            }
        }
    }
}

impl Drop for RecentHistory {
    fn drop(&mut self) {
        self.finish_writes();
    }
}

fn promote(paths: &mut Vec<PathBuf>, path: PathBuf) {
    paths.retain(|previous| previous != &path);
    paths.insert(0, path);
    paths.truncate(MAX_RECENT);
}

fn read_paths(file: &Path) -> io::Result<Vec<PathBuf>> {
    let input = match File::open(file) {
        Ok(input) => input,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    input.take(MAX_HISTORY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_HISTORY_BYTES {
        return Ok(Vec::new());
    }
    let paths = serde_json::from_slice::<Vec<PathBuf>>(&bytes).unwrap_or_default();
    Ok(paths
        .into_iter()
        .filter(|path| path.is_absolute())
        .take(MAX_RECENT)
        .collect())
}

fn write_recent(file: &Path, pending: &PendingHistory) -> io::Result<()> {
    if pending.paths().is_empty() {
        return Ok(());
    }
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
        if pending
            .shutdown_deadline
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

    // 等文件锁时保留合并能力，读写磁盘期间不持有与界面共享的互斥锁。
    let mut paths = read_paths(file)?;
    pending.flush(|latest| {
        for path in latest.iter().rev() {
            promote(&mut paths, path.clone());
        }
        let bytes = serde_json::to_vec(&paths)?;
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        temporary.write_all(&bytes)?;
        temporary.persist(file)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests;
