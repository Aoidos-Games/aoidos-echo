//! 在播放器线程之外运行两个独立的推理会话。

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;

use echo_core::{AudioMasterClock, SubtitleSegment};
use echo_inference::{
    AsrSegment, AsrSession, InferenceError, LlmSession, TranslationRequest, WorkerFactory,
    load_glossary,
};
use echo_ipc::SidecarCancellation;
use echo_media::{AsrAudioBatch, BackgroundAsrPrefetch};

const MIN_CPUS_FOR_OVERLAPPING_INFERENCE: usize = 8;

type Reply<T> = (u64, Result<T, InferenceError>);

struct Request<I> {
    generation: u64,
    input: I,
}

struct Control {
    generation: AtomicU64,
    active: Mutex<Option<SidecarCancellation>>,
}

struct Worker<I, O> {
    requests: SyncSender<Request<I>>,
    replies: Receiver<Reply<Option<O>>>,
    control: Arc<Control>,
    busy: bool,
}

impl<I: Send + 'static, O: Send + 'static> Worker<I, O> {
    fn start<S>(
        name: &str,
        spawn: impl Fn(&dyn Fn(&SidecarCancellation) -> bool) -> Result<S, InferenceError>
        + Send
        + 'static,
        handle: fn(&S) -> &SidecarCancellation,
        run: fn(&mut S, &I) -> Result<O, InferenceError>,
    ) -> std::io::Result<Self>
    where
        S: 'static,
    {
        let (requests, input) = mpsc::sync_channel::<Request<I>>(1);
        let (output, replies) = mpsc::channel();
        let control = Arc::new(Control {
            generation: AtomicU64::new(0),
            active: Mutex::new(None),
        });
        let state = Arc::clone(&control);
        thread::Builder::new().name(name.into()).spawn(move || {
            let mut session = None;
            for job in input {
                if state.generation.load(Ordering::Acquire) != job.generation {
                    if output.send((job.generation, Ok(None))).is_err() {
                        break;
                    }
                    continue;
                }
                let register = |handle: &SidecarCancellation| {
                    let Ok(mut active) = state.active.lock() else {
                        return false;
                    };
                    if state.generation.load(Ordering::Acquire) != job.generation {
                        return false;
                    }
                    *active = Some(handle.clone());
                    true
                };
                let mut run_once = || {
                    let instance = match session.as_mut() {
                        Some(instance) => instance,
                        None => session.insert(spawn(&register)?),
                    };
                    if !register(handle(instance)) {
                        return Ok(None);
                    }
                    run(instance, &job.input).map(Some)
                };
                let mut reply = run_once();
                if reply.is_err() {
                    // 同代任务重试一次，进程退出时保留当前识别或翻译窗口。
                    session = None;
                    if state.generation.load(Ordering::Acquire) == job.generation {
                        reply = spawn(&register).and_then(|mut instance| {
                            if !register(handle(&instance)) {
                                return Ok(None);
                            }
                            let response = run(&mut instance, &job.input);
                            if response.is_ok() {
                                session = Some(instance);
                            }
                            response.map(Some)
                        });
                    }
                }
                if let Ok(mut active) = state.active.lock() {
                    *active = None;
                }
                if output.send((job.generation, reply)).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            requests,
            replies,
            control,
            busy: false,
        })
    }

    fn submit(&mut self, generation: u64, input: I) -> bool {
        if self.busy
            || self
                .requests
                .try_send(Request { generation, input })
                .is_err()
        {
            return false;
        }
        self.busy = true;
        true
    }

    fn poll(&mut self) -> Option<Reply<Option<O>>> {
        let reply = self.replies.try_recv().ok()?;
        self.busy = false;
        Some(reply)
    }
}

impl<I, O> Worker<I, O> {
    fn seek(&self, generation: u64) {
        self.control.generation.store(generation, Ordering::Release);
        let handle = self
            .control
            .active
            .lock()
            .ok()
            .and_then(|handle| handle.clone());
        if let Some(handle) = handle {
            handle.cancel();
        }
    }
}

impl<I, O> Drop for Worker<I, O> {
    fn drop(&mut self) {
        self.seek(u64::MAX);
    }
}

struct Translation {
    request: TranslationRequest,
    segments: Vec<SubtitleSegment>,
}

type TranslateWorker = Worker<Translation, Vec<SubtitleSegment>>;

pub(crate) struct LiveInference {
    asr: Worker<AsrAudioBatch, Vec<AsrSegment>>,
    llm: Option<TranslateWorker>,
    prefetch: BackgroundAsrPrefetch,
    translations: VecDeque<SubtitleSegment>,
    context: VecDeque<String>,
    source_language: String,
    target_language: String,
    glossary: BTreeMap<String, String>,
    parallel_workers: bool,
    generation: u64,
    seek_ms: i64,
}

impl LiveInference {
    pub(crate) fn discover(path: PathBuf, generation: u64, seek_ms: i64) -> Option<Self> {
        let factory = WorkerFactory::discover().ok()?;
        if !factory.config().asr.model.is_file() {
            return None;
        }
        // 媒体探测期间可能已 Seek，让预读线程观察到首次异步定位的代际变化。
        let initial_generation = if seek_ms > 0 {
            generation.saturating_sub(1)
        } else {
            generation
        };
        let prefetch = BackgroundAsrPrefetch::start(path, initial_generation)
            .map_err(|err| eprintln!("启动 AI 音频预读失败：{err}"))
            .ok()?;
        let source_language = factory.config().asr.source_language.as_str().to_owned();
        let target_language =
            std::env::var("AOIDOS_TARGET_LANGUAGE").unwrap_or_else(|_| "zh".into());
        let asr_factory = factory.clone();
        let asr = Worker::start(
            "echo-asr",
            move |register| asr_factory.spawn_asr_controlled(register),
            AsrSession::cancellation_handle,
            |session, batch: &AsrAudioBatch| session.transcribe_at(batch.start_ms, &batch.samples),
        )
        .ok()?;
        let llm = if factory.config().llm.model.is_file() {
            Worker::start(
                "echo-translate",
                move |register| factory.spawn_llm_controlled(register),
                LlmSession::cancellation_handle,
                translate,
            )
            .ok()
        } else {
            None
        };
        let mut live = Self {
            asr,
            llm,
            prefetch,
            translations: VecDeque::new(),
            context: VecDeque::new(),
            source_language,
            target_language,
            glossary: std::env::var_os("AOIDOS_GLOSSARY")
                .and_then(|path| {
                    load_glossary(std::path::Path::new(&path))
                        .map_err(|err| eprintln!("{err}"))
                        .ok()
                })
                .unwrap_or_default(),
            // Worker 的默认 CPU 线程上限为 8。可用核心较少时，桌面串行提交推理，
            // 给播放和界面留出调度机会。无头入口继续独立控制其批处理流。
            parallel_workers: thread::available_parallelism()
                .is_ok_and(|cpus| cpus.get() >= MIN_CPUS_FOR_OVERLAPPING_INFERENCE),
            generation,
            seek_ms: 0,
        };
        live.seek(generation, seek_ms);
        Some(live)
    }

    pub(crate) fn seek(&mut self, generation: u64, seek_ms: i64) {
        self.generation = generation;
        self.seek_ms = seek_ms;
        self.asr.seek(generation);
        self.prefetch.seek(generation, seek_ms);
        if let Some(llm) = &self.llm {
            llm.seek(generation);
        }
        self.translations.clear();
        self.context.clear();
    }

    pub(crate) fn step(
        &mut self,
        clock: &AudioMasterClock,
        prefetch_target_ms: i64,
    ) -> (Vec<SubtitleSegment>, Vec<SubtitleSegment>) {
        let mut original = Vec::new();
        if let Some(segments) = current_reply(&mut self.asr, self.generation) {
            original.extend(
                segments
                    .into_iter()
                    .filter(|segment| segment.end_ms > self.seek_ms)
                    .map(|segment| SubtitleSegment {
                        start_ms: segment.start_ms.max(self.seek_ms),
                        end_ms: segment.end_ms,
                        source_text: segment.text,
                        translated_text: None,
                        generation: self.generation,
                    }),
            );
            if self.llm.is_some() {
                self.translations.extend(original.iter().cloned());
                self.translations
                    .retain(|segment| segment.end_ms > clock.pts_ms());
                // 优先翻译当前及最近即将出现的字幕，识别独立继续。
                self.translations.truncate(64);
            }
        }
        let mut translated = Vec::new();
        if let Some(llm) = &mut self.llm {
            translated = current_reply(llm, self.generation).unwrap_or_default();
            if !llm.busy
                && (self.parallel_workers || !self.asr.busy)
                && let Some(segments) =
                    take_current_translation_batch(&mut self.translations, clock.pts_ms())
            {
                let lines: Vec<_> = segments.iter().map(|seg| seg.source_text.clone()).collect();
                let mut request = TranslationRequest::new(
                    self.source_language.clone(),
                    self.target_language.clone(),
                    lines,
                );
                request.context = self.context.iter().cloned().collect();
                request.glossary.clone_from(&self.glossary);
                self.context.extend(request.lines.iter().cloned());
                while self.context.len() > 3 {
                    self.context.pop_front();
                }
                llm.submit(self.generation, Translation { request, segments });
            }
        }
        let translation_busy = self.llm.as_ref().is_some_and(|llm| llm.busy);
        if !self.asr.busy
            && (self.parallel_workers || !translation_busy)
            && let Some(result) = self.prefetch.poll(prefetch_target_ms)
        {
            match result {
                Ok(batch) => {
                    self.asr.submit(self.generation, batch);
                }
                Err(err) => eprintln!("AI 音频预读失败：{err}"),
            }
        }
        (original, translated)
    }
}

fn take_current_translation_batch(
    translations: &mut VecDeque<SubtitleSegment>,
    pts_ms: i64,
) -> Option<Vec<SubtitleSegment>> {
    translations.retain(|segment| segment.end_ms > pts_ms);
    if translations.is_empty() {
        return None;
    }
    let count = translations.len().min(4);
    Some(translations.drain(..count).collect())
}

fn current_reply<I: Send + 'static, O: Send + 'static>(
    worker: &mut Worker<I, O>,
    generation: u64,
) -> Option<O> {
    let (produced, reply) = worker.poll()?;
    if produced != generation {
        return None;
    }
    match reply {
        Ok(value) => value,
        Err(err) => {
            eprintln!("字幕推理失败：{err}");
            None
        }
    }
}

fn translate(
    session: &mut LlmSession,
    job: &Translation,
) -> Result<Vec<SubtitleSegment>, InferenceError> {
    let lines = session.translate_window(job.request.clone())?;
    Ok(job
        .segments
        .iter()
        .cloned()
        .zip(lines)
        .map(|(mut segment, line)| {
            segment.translated_text = Some(line);
            segment
        })
        .collect())
}

#[cfg(all(test, unix, not(miri)))]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    use echo_ipc::{SidecarClient, WorkerKind};

    use super::*;

    struct Session(SidecarClient, SidecarCancellation);

    fn spawn_script(
        script: &str,
        register: &dyn Fn(&SidecarCancellation) -> bool,
    ) -> Result<Session, InferenceError> {
        let mut client = SidecarClient::spawn_with_args(
            WorkerKind::Asr,
            Path::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from(script)],
        )?;
        let handle = client.cancellation_handle();
        if register(&handle) {
            client.hello()?;
        }
        Ok(Session(client, handle))
    }

    fn wait_for_reply(worker: &mut Worker<(), ()>) -> (u64, Result<Option<()>, InferenceError>) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(response) = worker.poll() {
                return response;
            }
            assert!(Instant::now() < deadline, "推理任务未在 3 秒内收尾");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn seek_cancels_a_worker_blocked_during_handshake() -> Result<(), Box<dyn std::error::Error>> {
        let spawned = AtomicUsize::new(0);
        let (started, launching) = mpsc::channel();
        let mut worker = Worker::start(
            "seek-test",
            move |register| {
                let script = if spawned.fetch_add(1, Ordering::Relaxed) == 0 {
                    "exec sleep 60"
                } else {
                    "exec cat"
                };
                spawn_script(script, &|handle| {
                    let accepted = register(handle);
                    let _ = started.send(());
                    accepted
                })
            },
            |session| &session.1,
            |session, _| session.0.hello().map(drop).map_err(InferenceError::from),
        )?;
        assert!(worker.submit(0, ()), "启动旧代任务");
        launching.recv_timeout(Duration::from_secs(3))?;
        worker.seek(1);
        worker.seek(2);

        let (generation, _) = wait_for_reply(&mut worker);
        assert_eq!(generation, 0, "迟到的结果必须标为原任务代际");
        assert!(worker.submit(2, ()), "接受最新 Seek 后的新代任务");
        let (generation, result) = wait_for_reply(&mut worker);
        assert_eq!(generation, 2, "新 Worker 为最新代际返回结果");
        assert_eq!(result?, Some(()));
        Ok(())
    }

    #[test]
    fn crashed_worker_retries_the_same_job() -> Result<(), Box<dyn std::error::Error>> {
        for name in ["asr-crash", "llm-crash"] {
            let spawned = AtomicUsize::new(0);
            let mut worker = Worker::start(
                name,
                move |register| {
                    let script = if spawned.fetch_add(1, Ordering::Relaxed) == 0 {
                        // 回送一帧五字节的握手后立刻退出，模拟推理时子进程崩溃。
                        "dd bs=1 count=5 2>/dev/null; exit 42"
                    } else {
                        "exec cat"
                    };
                    spawn_script(script, register)
                },
                |session| &session.1,
                |session, _| session.0.hello().map(drop).map_err(InferenceError::from),
            )?;
            assert!(worker.submit(0, ()), "提交待推理窗口");
            let (generation, result) = wait_for_reply(&mut worker);
            assert_eq!(generation, 0, "崩溃后保留原任务代际");
            assert_eq!(result?, Some(()), "新进程完成原任务");
        }
        Ok(())
    }

    #[test]
    fn drops_translation_windows_that_expire_while_llm_is_busy() {
        let mut translations = VecDeque::from([
            SubtitleSegment {
                start_ms: 100,
                end_ms: 300,
                source_text: "过期字幕一".into(),
                translated_text: None,
                generation: 1,
            },
            SubtitleSegment {
                start_ms: 300,
                end_ms: 500,
                source_text: "过期字幕二".into(),
                translated_text: None,
                generation: 1,
            },
            SubtitleSegment {
                start_ms: 600,
                end_ms: 900,
                source_text: "当前字幕".into(),
                translated_text: None,
                generation: 1,
            },
        ]);

        // LLM 忙碌期间，播放器越过前两条字幕，随后没有新的 ASR 结果可触发清理。
        let Some(batch) = take_current_translation_batch(&mut translations, 550) else {
            panic!("应提交仍有效的当前字幕");
        };
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].source_text, "当前字幕");
        assert!(translations.is_empty());
    }
}
