//! 在独立线程中解复用、重采样并聚合 ASR PCM。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use aoidos_media::{
    AudioPcmChunk, DemuxRole, FfmpegDecoder, HwAccelPolicy, MediaDecoder, MediaError, Pts,
};

use crate::{AsrAudioBatch, AsrAudioBatcher, prepare_asr_audio};

struct ControlState {
    generation: u64,
    seek_ms: i64,
    target_ms: i64,
    reply: Option<Result<AsrAudioBatch, MediaError>>,
    stopped: bool,
}

struct Control {
    state: Mutex<ControlState>,
    changed: Condvar,
}

/// 有界的后台 AI 音频预读器。
///
/// 解码、重采样与窗口聚合都在所属线程执行。界面线程通过 [`Self::seek`] 更新代际和时间，
/// 并通过 [`Self::poll`] 拉取一条已完成的音频窗口。
pub struct BackgroundAsrPrefetch {
    control: Arc<Control>,
}

impl BackgroundAsrPrefetch {
    /// 启动仅解码 AI 音轨的后台预读线程。
    pub fn start(path: PathBuf, generation: u64) -> std::io::Result<Self> {
        spawn(path, generation, |path: &Path| {
            FfmpegDecoder::open(path, DemuxRole::AiPrefetch, HwAccelPolicy::software_only())
                .map_err(|error| std::io::Error::other(error.to_string()))
                .map(|decoder| Box::new(decoder) as Box<dyn MediaDecoder + Send>)
        })
    }

    /// 更新播放代际与 Seek 位置，清除待消费的旧批次。
    pub fn seek(&mut self, generation: u64, seek_ms: i64) {
        if let Ok(mut state) = self.control.state.lock() {
            state.generation = generation;
            state.seek_ms = seek_ms.max(0);
            state.target_ms = state.seek_ms;
            state.reply = None;
        }
        self.control.changed.notify_one();
    }

    /// 非阻塞地取回下一条已完成窗口，并丢弃过时代际的结果。
    pub fn poll(&mut self, target_ms: i64) -> Option<Result<AsrAudioBatch, MediaError>> {
        let mut state = self.control.state.lock().ok()?;
        state.target_ms = target_ms.max(0);
        let reply = state.reply.take();
        drop(state);
        self.control.changed.notify_one();
        reply
    }
}

impl Drop for BackgroundAsrPrefetch {
    fn drop(&mut self) {
        if let Ok(mut state) = self.control.state.lock() {
            state.stopped = true;
        }
        self.control.changed.notify_one();
        // 解码器归工作线程所有。释放 UI 侧句柄不会等待正在进行的媒体读取。
    }
}

fn spawn(
    path: PathBuf,
    generation: u64,
    open: impl Fn(&Path) -> std::io::Result<Box<dyn MediaDecoder + Send>> + Send + 'static,
) -> std::io::Result<BackgroundAsrPrefetch> {
    let control = Arc::new(Control {
        state: Mutex::new(ControlState {
            generation,
            seek_ms: 0,
            target_ms: 0,
            reply: None,
            stopped: false,
        }),
        changed: Condvar::new(),
    });
    let worker_control = Arc::clone(&control);
    thread::Builder::new()
        .name("echo-asr-prefetch".into())
        .spawn(move || run_worker(&path, generation, open, worker_control))?;
    Ok(BackgroundAsrPrefetch { control })
}

fn run_worker(
    path: &Path,
    initial_generation: u64,
    open: impl Fn(&Path) -> std::io::Result<Box<dyn MediaDecoder + Send>>,
    control: Arc<Control>,
) {
    let mut generation = initial_generation;
    let mut decoder: Option<Box<dyn MediaDecoder + Send>> = None;
    let mut batcher = AsrAudioBatcher::default();
    let mut eof = false;
    let mut pending_chunk: Option<AudioPcmChunk> = None;

    loop {
        let (next_generation, seek_ms, target_ms) = match control.state.lock() {
            Ok(state) if !state.stopped => (state.generation, state.seek_ms, state.target_ms),
            _ => return,
        };
        if next_generation != generation {
            generation = next_generation;
            batcher = AsrAudioBatcher::default();
            pending_chunk = None;
            eof = false;
            if let Some(active) = decoder.as_mut()
                && let Err(error) = active.seek(Pts::from_millis(seek_ms))
            {
                decoder = None;
                if !publish(&control, generation, Err(error)) {
                    return;
                }
                wait_for_change(&control, generation);
                continue;
            }
        }
        if decoder.is_none() {
            match open(path) {
                Ok(mut opened) => {
                    if seek_ms > 0
                        && let Err(error) = opened.seek(Pts::from_millis(seek_ms))
                    {
                        if !publish(&control, generation, Err(error)) {
                            return;
                        }
                        wait_for_change(&control, generation);
                        continue;
                    }
                    decoder = Some(opened);
                }
                Err(error) => {
                    if !publish(&control, generation, Err(MediaError::Io(error))) {
                        return;
                    }
                    wait_for_change(&control, generation);
                    continue;
                }
            }
        }

        if eof {
            match batcher.finish() {
                Some(batch) => {
                    if !publish(&control, generation, Ok(batch)) {
                        return;
                    }
                    continue;
                }
                None => {
                    wait_for_change(&control, generation);
                    continue;
                }
            }
        }

        let chunk = match pending_chunk.take() {
            Some(chunk) => Some(chunk),
            None => match decoder.as_mut() {
                Some(decoder) => match decoder.next_audio_chunk() {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        if !publish(&control, generation, Err(error)) {
                            return;
                        }
                        wait_for_change(&control, generation);
                        continue;
                    }
                },
                None => {
                    wait_for_change(&control, generation);
                    continue;
                }
            },
        };

        let Some(chunk) = chunk else {
            eof = true;
            continue;
        };
        if chunk.pts.as_millis() >= target_ms {
            if let Some(batch) = batcher.finish_before_discontinuity(chunk.pts)
                && !publish(&control, generation, Ok(batch))
            {
                return;
            }
            pending_chunk = Some(chunk);
            wait_for_target_advance(&control, generation, target_ms);
            continue;
        }
        match prepare_asr_audio(&chunk) {
            Ok(chunk) => {
                if let Some(batch) = batcher.push(chunk)
                    && !publish(&control, generation, Ok(batch))
                {
                    return;
                }
            }
            Err(error) => {
                if !publish(&control, generation, Err(error)) {
                    return;
                }
            }
        }
    }
}

fn publish(control: &Control, generation: u64, result: Result<AsrAudioBatch, MediaError>) -> bool {
    let Ok(state) = control.state.lock() else {
        return false;
    };
    let Ok(mut state) = control.changed.wait_while(state, |state| {
        !state.stopped && state.generation == generation && state.reply.is_some()
    }) else {
        return false;
    };
    if state.stopped {
        return false;
    }
    if state.generation == generation {
        state.reply = Some(result);
    }
    true
}

fn wait_for_change(control: &Control, generation: u64) {
    if let Ok(state) = control.state.lock() {
        drop(
            control
                .changed
                .wait_while(state, |state| {
                    !state.stopped && state.generation == generation
                })
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

fn wait_for_target_advance(control: &Control, generation: u64, target_ms: i64) {
    if let Ok(state) = control.state.lock() {
        drop(
            control
                .changed
                .wait_while(state, |state| {
                    !state.stopped && state.generation == generation && state.target_ms <= target_ms
                })
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex as SyncMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::SyntheticMediaDecoder;
    use aoidos_media::{MediaInfo, VideoFrame};

    struct SlowDecoder {
        inner: SyntheticMediaDecoder,
        calls: Arc<AtomicUsize>,
        delay: Duration,
    }

    struct SparseDecoder {
        chunks: VecDeque<AudioPcmChunk>,
    }

    impl MediaDecoder for SparseDecoder {
        fn info(&self) -> &MediaInfo {
            static INFO: MediaInfo = MediaInfo {
                duration: None,
                video_streams: Vec::new(),
                audio_streams: Vec::new(),
                subtitle_streams: Vec::new(),
            };
            &INFO
        }

        fn role(&self) -> DemuxRole {
            DemuxRole::AiPrefetch
        }

        fn next_video_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
            Ok(None)
        }

        fn next_audio_chunk(&mut self) -> Result<Option<AudioPcmChunk>, MediaError> {
            Ok(self.chunks.pop_front())
        }

        fn seek(&mut self, _target: Pts) -> Result<(), MediaError> {
            Ok(())
        }
    }

    impl MediaDecoder for SlowDecoder {
        fn info(&self) -> &MediaInfo {
            self.inner.info()
        }

        fn role(&self) -> DemuxRole {
            self.inner.role()
        }

        fn next_video_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
            self.inner.next_video_frame()
        }

        fn next_audio_chunk(&mut self) -> Result<Option<AudioPcmChunk>, MediaError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            thread::sleep(self.delay);
            self.inner.next_audio_chunk()
        }

        fn seek(&mut self, target: Pts) -> Result<(), MediaError> {
            self.inner.seek(target)
        }
    }

    fn test_worker(delay: Duration) -> (BackgroundAsrPrefetch, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let factory_calls = Arc::clone(&calls);
        let prefetch = spawn(PathBuf::from("mock"), 1, move |_| {
            Ok(Box::new(SlowDecoder {
                inner: SyntheticMediaDecoder::new(DemuxRole::AiPrefetch, 8, 8, 30_000),
                calls: Arc::clone(&factory_calls),
                delay,
            }) as Box<dyn MediaDecoder + Send>)
        })
        .unwrap_or_else(|error| panic!("测试解码线程应启动：{error}"));
        (prefetch, calls)
    }

    fn sparse_chunk(start_ms: i64, value: f32) -> AudioPcmChunk {
        AudioPcmChunk {
            pts: Pts::from_millis(start_ms),
            sample_rate: 16_000,
            channels: 1,
            samples: vec![value; 160],
        }
    }

    #[test]
    fn poll_and_seek_do_not_wait_for_slow_decoder_and_seek_discards_old_generation() {
        let (mut prefetch, calls) = test_worker(Duration::from_millis(2));
        prefetch.seek(2, 15_000);
        let started = Instant::now();
        assert!(prefetch.poll(30_000).is_none());
        prefetch.seek(3, 18_000);
        assert!(started.elapsed() < Duration::from_millis(30));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut received = None;
        while Instant::now() < deadline {
            if let Some(result) = prefetch.poll(30_000) {
                received = Some(result);
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let Some(Ok(batch)) = received else {
            panic!("新代际应当收到有效 ASR 窗口");
        };
        assert!(batch.start_ms >= 18_000);
        assert!(calls.load(Ordering::SeqCst) > 0);
    }

    #[test]
    fn drop_does_not_wait_for_a_decode_in_progress() {
        let (prefetch, _) = test_worker(Duration::from_millis(250));
        thread::sleep(Duration::from_millis(10));
        let mut prefetch = prefetch;
        let seek_started = Instant::now();
        prefetch.seek(2, 5_000);
        assert!(seek_started.elapsed() < Duration::from_millis(30));
        let started = Instant::now();
        drop(prefetch);
        assert!(started.elapsed() < Duration::from_millis(30));
    }

    #[test]
    fn sparse_pts_flush_partial_window_and_eof_is_reported_once() {
        let chunks = Arc::new(SyncMutex::new(VecDeque::from([
            sparse_chunk(0, 1.0),
            sparse_chunk(60_000, 2.0),
        ])));
        let factory_chunks = Arc::clone(&chunks);
        let mut prefetch = spawn(PathBuf::from("sparse"), 1, move |_| {
            let chunks = factory_chunks
                .lock()
                .map(|mut chunks| std::mem::take(&mut *chunks))
                .unwrap_or_default();
            Ok(Box::new(SparseDecoder { chunks }) as Box<dyn MediaDecoder + Send>)
        })
        .unwrap_or_else(|error| panic!("稀疏时间轴解码器应启动：{error}"));

        let deadline = Instant::now() + Duration::from_secs(1);
        let first = loop {
            if let Some(result) = prefetch.poll(20_000) {
                break result;
            }
            assert!(Instant::now() < deadline, "固定 horizon 内应发出首个短窗口");
            thread::sleep(Duration::from_millis(2));
        };
        let first = match first {
            Ok(batch) => batch,
            Err(error) => panic!("首个稀疏窗口应成功：{error}"),
        };
        assert_eq!(first.start_ms, 0);
        assert_eq!(first.samples, vec![1.0; 160]);

        let deadline = Instant::now() + Duration::from_secs(1);
        let last = loop {
            if let Some(result) = prefetch.poll(70_000) {
                break result;
            }
            assert!(Instant::now() < deadline, "播放推进后应提交 EOF 尾窗");
            thread::sleep(Duration::from_millis(2));
        };
        let last = match last {
            Ok(batch) => batch,
            Err(error) => panic!("EOF 尾窗应成功：{error}"),
        };
        assert_eq!(last.start_ms, 60_000);
        assert_eq!(last.samples, vec![2.0; 160]);

        thread::sleep(Duration::from_millis(10));
        assert!(prefetch.poll(70_000).is_none(), "EOF 尾窗只应发布一次");
    }
}
