//! 在独立线程中解复用、重采样并聚合 ASR PCM。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use aoidos_media::{
    AudioPcmChunk, DemuxRole, FfmpegDecoder, HwAccelPolicy, MediaDecoder, MediaError, Pts,
};

use crate::{AsrAudioBatch, AsrAudioBatcher, PendingAsrAudioBatch, prepare_asr_audio};

struct ControlState {
    generation: u64,
    seek_ms: i64,
    target_ms: i64,
    reply: Option<Result<AsrAudioBatch, MediaError>>,
    eof: bool,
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
            state.eof = false;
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

    /// 当前代际已读到音轨尾部，且最后一个窗口已被消费。
    #[must_use]
    pub fn reached_eof(&self) -> bool {
        self.control
            .state
            .lock()
            .is_ok_and(|state| state.eof && state.reply.is_none())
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
            eof: false,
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
    let mut generation_start_ms = 0;

    loop {
        let (next_generation, seek_ms, target_ms) = match control.state.lock() {
            Ok(state) if !state.stopped => (state.generation, state.seek_ms, state.target_ms),
            _ => return,
        };
        if next_generation != generation {
            generation = next_generation;
            generation_start_ms = seek_ms.max(0);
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
                    if let Ok(mut state) = control.state.lock()
                        && state.generation == generation
                    {
                        state.eof = true;
                    }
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
            // 空包仍要挡住预读，但不能凭时间戳提交当前窗口。仅预览无需裁剪的非空包，格式校验仍由 Kit 完成。
            if !chunk.samples.is_empty()
                && PendingAsrAudioBatch::prefix_us(chunk.pts, generation_start_ms) == 0
                && let Some(batch) = batcher.finish_before_discontinuity(chunk.pts)
                && !publish(&control, generation, Ok(batch))
            {
                return;
            }
            pending_chunk = Some(chunk);
            wait_for_target_advance(&control, generation, target_ms);
            continue;
        }
        match prepare_asr_audio(chunk) {
            Ok(chunk) => {
                if let Some(chunk) = PendingAsrAudioBatch::from_chunk(chunk, generation_start_ms)
                    && let Some(batch) = batcher.push_prepared(chunk)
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
    use std::time::{Duration, Instant};

    use super::*;
    use aoidos_media::{MediaInfo, VideoFrame};

    struct DecodeGate {
        state: SyncMutex<GateState>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct GateState {
        started: bool,
        released: bool,
    }

    struct GatedDecoder {
        gate: Arc<DecodeGate>,
        block_first_read: bool,
        next_pts_ms: Option<i64>,
    }

    struct SparseDecoder {
        reads: std::sync::mpsc::Sender<Option<i64>>,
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
            let chunk = self.chunks.pop_front();
            let _ = self
                .reads
                .send(chunk.as_ref().map(|chunk| chunk.pts.as_millis()));
            Ok(chunk)
        }

        fn seek(&mut self, _target: Pts) -> Result<(), MediaError> {
            Ok(())
        }
    }

    impl MediaDecoder for GatedDecoder {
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
            if self.block_first_read {
                self.block_first_read = false;
                let Ok(mut state) = self.gate.state.lock() else {
                    return Err(MediaError::DecodeFailed("测试解码门锁异常".into()));
                };
                state.started = true;
                self.gate.changed.notify_one();
                let (_state, result) = self
                    .gate
                    .changed
                    .wait_timeout_while(state, Duration::from_secs(5), |state| !state.released)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if result.timed_out() {
                    return Err(MediaError::DecodeFailed("测试解码门未及时释放".into()));
                }
            }
            Ok(self.next_pts_ms.take().map(|next_pts_ms| AudioPcmChunk {
                pts: Pts::from_millis(next_pts_ms),
                sample_rate: 16_000,
                channels: 1,
                samples: vec![0.0; 160_000],
            }))
        }

        fn seek(&mut self, target: Pts) -> Result<(), MediaError> {
            self.next_pts_ms = Some(target.as_millis());
            Ok(())
        }
    }

    fn test_worker() -> (BackgroundAsrPrefetch, Arc<DecodeGate>) {
        let gate = Arc::new(DecodeGate {
            state: SyncMutex::new(GateState::default()),
            changed: Condvar::new(),
        });
        let factory_gate = Arc::clone(&gate);
        let prefetch = spawn(PathBuf::from("mock"), 1, move |_| {
            Ok(Box::new(GatedDecoder {
                gate: Arc::clone(&factory_gate),
                block_first_read: true,
                next_pts_ms: Some(0),
            }) as Box<dyn MediaDecoder + Send>)
        })
        .unwrap_or_else(|error| panic!("测试解码线程应启动：{error}"));
        (prefetch, gate)
    }

    fn wait_for_decode_to_start(gate: &DecodeGate) {
        let Ok(state) = gate.state.lock() else {
            panic!("测试解码门锁异常");
        };
        let (_state, result) = gate
            .changed
            .wait_timeout_while(state, Duration::from_secs(5), |state| !state.started)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!result.timed_out(), "后台解码应进入可控阻塞点");
    }

    fn release_decode(gate: &DecodeGate) {
        if let Ok(mut state) = gate.state.lock() {
            state.released = true;
            gate.changed.notify_one();
        }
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
    fn trims_seek_fallback_pcm_at_the_requested_sample() {
        let chunk = AudioPcmChunk {
            pts: Pts::from_millis(4_990),
            sample_rate: 16_000,
            channels: 1,
            samples: (0..320).map(|sample| sample as f32).collect(),
        };

        let Some(trimmed) = PendingAsrAudioBatch::from_chunk(chunk, 5_000) else {
            panic!("目标后仍有采样");
        };

        assert_eq!(trimmed.start_us, 5_000_000);
        assert_eq!(
            trimmed.samples,
            (160..320).map(|sample| sample as f32).collect::<Vec<_>>()
        );
    }

    #[test]
    fn poll_and_seek_do_not_wait_for_slow_decoder_and_seek_discards_old_generation() {
        let (mut prefetch, gate) = test_worker();
        wait_for_decode_to_start(&gate);

        let started = Instant::now();
        assert!(prefetch.poll(30_000).is_none());
        prefetch.seek(2, 15_000);
        prefetch.seek(3, 18_000);
        let elapsed = started.elapsed();
        release_decode(&gate);
        assert!(elapsed < Duration::from_secs(1), "预读控制等待了解码完成");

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
        assert_eq!(batch.start_ms, 18_000);
    }

    #[test]
    fn drop_does_not_wait_for_a_decode_in_progress() {
        let (prefetch, gate) = test_worker();
        wait_for_decode_to_start(&gate);
        let mut prefetch = prefetch;
        let seek_started = Instant::now();
        prefetch.seek(2, 5_000);
        let seek_elapsed = seek_started.elapsed();
        let started = Instant::now();
        drop(prefetch);
        let drop_elapsed = started.elapsed();
        release_decode(&gate);
        assert!(seek_elapsed < Duration::from_secs(1), "Seek 等待了解码完成");
        assert!(drop_elapsed < Duration::from_secs(1), "释放等待了解码完成");
    }

    #[test]
    fn sparse_pts_flush_partial_window_and_eof_is_reported_once() {
        use std::sync::mpsc::{self, RecvTimeoutError};
        let (reads, observed) = mpsc::channel();
        let empty = |ms| AudioPcmChunk {
            samples: Vec::new(),
            ..sparse_chunk(ms, 0.0)
        };
        let chunks = Arc::new(SyncMutex::new(VecDeque::from([
            sparse_chunk(0, 1.0),
            AudioPcmChunk {
                samples: vec![1.0; 1_936 + 320],
                ..sparse_chunk(-121, 1.0)
            },
            empty(30_000),
            empty(40_000),
            sparse_chunk(60_000, 2.0),
        ])));
        let factory_chunks = Arc::clone(&chunks);
        let mut prefetch = spawn(PathBuf::from("sparse"), 1, move |_| {
            let chunks = factory_chunks
                .lock()
                .map(|mut chunks| std::mem::take(&mut *chunks))
                .unwrap_or_default();
            Ok(Box::new(SparseDecoder {
                chunks,
                reads: reads.clone(),
            }) as Box<dyn MediaDecoder + Send>)
        })
        .unwrap_or_else(|error| panic!("稀疏时间轴解码器应启动：{error}"));

        assert!(prefetch.poll(20_000).is_none());
        for pts in [0, -121, 30_000] {
            assert_eq!(observed.recv_timeout(Duration::from_secs(2)), Ok(Some(pts)));
        }
        for target in [20_000, 35_000] {
            assert!(prefetch.poll(target).is_none(), "空包不能触发交付");
            if target == 35_000 {
                assert_eq!(
                    observed.recv_timeout(Duration::from_secs(2)),
                    Ok(Some(40_000))
                );
            }
            assert_eq!(
                observed.recv_timeout(Duration::from_millis(100)),
                Err(RecvTimeoutError::Timeout),
                "不可越过截止后的空包继续解码"
            );
            assert!(
                prefetch.poll(target).is_none(),
                "目标 {target} ms 仍应等待有效包"
            );
            assert!(!prefetch.reached_eof());
        }

        let deadline = Instant::now() + Duration::from_secs(1);
        let first = loop {
            if let Some(result) = prefetch.poll(50_000) {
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
        assert_eq!(first.samples, vec![1.0; 320]);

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
