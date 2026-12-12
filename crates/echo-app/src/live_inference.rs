//! 在播放器线程之外运行两个独立的推理会话。

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;

use echo_core::SubtitleSegment;
use echo_inference::cache::{CacheKey, CacheSnapshot, SubtitleCache};
use echo_inference::{
    AsrSegment, AsrSession, InferenceError, LlmSession, SourceLanguage, TranslationRequest,
    WorkerFactory, load_glossary,
};
use echo_ipc::{RetryPolicy, RetryWait, SidecarCancellation};
use echo_media::{AsrAudioBatch, BackgroundAsrPrefetch};

const MIN_CPUS_FOR_OVERLAPPING_INFERENCE: usize = 8;

type Reply<T> = (u64, Result<T, InferenceError>);

type Status = Arc<Mutex<BTreeMap<&'static str, String>>>;

fn set_status(status: &Status, component: &'static str, message: Option<String>) {
    if let Ok(mut statuses) = status.lock() {
        if let Some(message) = message {
            statuses.insert(component, message);
        } else {
            statuses.remove(component);
        }
    }
}

enum CacheCommand {
    SaveWindow(i64, i64, Vec<SubtitleSegment>),
    SaveTranslations(Vec<SubtitleSegment>),
    CompleteAndPublish(Vec<SubtitleSegment>, PathBuf),
}

struct SavedWindow {
    range: (i64, i64),
    committed: bool,
}

struct CacheBootstrap {
    key: CacheKey,
    snapshot: CacheSnapshot,
}

pub(crate) struct CacheBridge {
    ready: Receiver<Result<CacheBootstrap, InferenceError>>,
    commands: SyncSender<CacheCommand>,
    saved_windows: Receiver<SavedWindow>,
    failed: Arc<std::sync::atomic::AtomicBool>,
    done: Receiver<()>,
}

pub(crate) struct CacheFlushHandle {
    done: Receiver<()>,
}

struct CompletionSender(Sender<()>);

impl Drop for CompletionSender {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

impl CacheBridge {
    fn start(
        path: PathBuf,
        config: echo_inference::WorkerConfig,
        target_language: Option<String>,
        glossary: BTreeMap<String, String>,
        generation: u64,
        status: Status,
    ) -> Option<Self> {
        let (ready_tx, ready) = mpsc::channel();
        let (commands, command_rx) = mpsc::sync_channel::<CacheCommand>(64);
        let (done_tx, done) = mpsc::channel();
        let (saved_tx, saved_windows) = mpsc::channel();
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_failed = Arc::clone(&failed);
        let thread_status = Arc::clone(&status);
        let spawned = thread::Builder::new()
            .name("echo-subtitle-cache".into())
            .spawn(move || {
                let _completion = CompletionSender(done_tx);
                let startup = (|| {
                    let key = CacheKey::for_job(
                        &path,
                        &config,
                        target_language.as_deref(),
                        &glossary,
                        None,
                    )?;
                    let cache = SubtitleCache::open_default()?;
                    let snapshot = cache.load(&key, generation)?;
                    Ok((cache, CacheBootstrap { key, snapshot }))
                })();
                let (mut cache, bootstrap) = match startup {
                    Ok(started) => started,
                    Err(error) => {
                        set_status(
                            &thread_status,
                            "缓存",
                            Some(format!("字幕缓存不可用：{error}")),
                        );
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                set_status(&thread_status, "缓存", None);
                let cache_key = bootstrap.key.clone();
                if ready_tx.send(Ok(bootstrap)).is_err() {
                    return;
                }
                while let Ok(command) = command_rx.recv() {
                    let result = match command {
                        CacheCommand::SaveWindow(start, end, segments) => {
                            let result = cache.save_window(&cache_key, start, end, &segments);
                            let _ = saved_tx.send(SavedWindow {
                                range: (start, end),
                                committed: result.is_ok(),
                            });
                            result
                        }
                        CacheCommand::SaveTranslations(segments) => {
                            cache.save_translations(&cache_key, &segments)
                        }
                        CacheCommand::CompleteAndPublish(segments, output_base) => {
                            if thread_failed.load(Ordering::Acquire) {
                                Err(InferenceError::new(
                                    "字幕缓存先前写入失败，跳过完成标记与 SRT 导出",
                                ))
                            } else {
                                cache.mark_complete(&cache_key).and_then(|()| {
                                    if segments.is_empty() {
                                        return Ok(());
                                    }
                                    let mut index = echo_core::SubtitleIndex::new();
                                    for segment in segments {
                                        index.insert(segment);
                                    }
                                    let content = index.export_srt(true);
                                    echo_models::publish_srt_without_replace(&output_base, &content)
                                        .map(|_| ())
                                        .or_else(|error| {
                                            if matches!(
                                                error.kind(),
                                                std::io::ErrorKind::PermissionDenied
                                                    | std::io::ErrorKind::ReadOnlyFilesystem
                                            ) {
                                                Ok(())
                                            } else {
                                                Err(InferenceError::new(format!(
                                                    "SRT 自动落盘失败：{error}"
                                                )))
                                            }
                                        })
                                })
                            }
                        }
                    };
                    if let Err(error) = result {
                        thread_failed.store(true, Ordering::Release);
                        set_status(
                            &thread_status,
                            "缓存",
                            Some(format!("字幕缓存写入失败：{error}")),
                        );
                    }
                }
            });
        if let Err(error) = spawned {
            set_status(
                &status,
                "缓存",
                Some(format!("字幕缓存线程启动失败：{error}")),
            );
            return None;
        }
        Some(Self {
            ready,
            commands,
            saved_windows,
            failed,
            done,
        })
    }

    fn save_window(&self, start_ms: i64, end_ms: i64, segments: Vec<SubtitleSegment>) -> bool {
        self.send(CacheCommand::SaveWindow(start_ms, end_ms, segments))
    }

    fn save_translations(&self, segments: Vec<SubtitleSegment>) -> bool {
        self.send(CacheCommand::SaveTranslations(segments))
    }

    fn complete_and_publish(&self, segments: Vec<SubtitleSegment>, output_base: PathBuf) -> bool {
        self.send(CacheCommand::CompleteAndPublish(segments, output_base))
    }

    fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    fn send(&self, command: CacheCommand) -> bool {
        match self.commands.try_send(command) {
            Ok(()) => true,
            Err(TrySendError::Disconnected(_)) | Err(TrySendError::Full(_)) => {
                self.failed.store(true, Ordering::Release);
                false
            }
        }
    }

    pub(crate) fn retire(self) -> CacheFlushHandle {
        let Self {
            ready,
            commands,
            saved_windows: _,
            failed: _,
            done,
        } = self;
        drop(ready);
        drop(commands);
        CacheFlushHandle { done }
    }
}

impl CacheFlushHandle {
    pub(crate) fn wait_until(self, deadline: std::time::Instant) -> bool {
        let Self { done } = self;
        loop {
            match done.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => return true,
                Err(TryRecvError::Empty) if std::time::Instant::now() >= deadline => {
                    return false;
                }
                Err(TryRecvError::Empty) => thread::sleep(
                    std::time::Duration::from_millis(5)
                        .min(deadline.saturating_duration_since(std::time::Instant::now())),
                ),
            }
        }
    }
}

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
    disabled: bool,
    backend: Arc<Mutex<Option<String>>>,
}

impl<I: Send + 'static, O: Send + 'static> Worker<I, O> {
    #[cfg(all(test, unix, not(miri)))]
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
        Self::start_inner(name, spawn, handle, run, None, |_| None)
    }

    fn start_reported<S>(
        name: &str,
        component: &'static str,
        status: Status,
        spawn: impl Fn(&dyn Fn(&SidecarCancellation) -> bool) -> Result<S, InferenceError>
        + Send
        + 'static,
        handle: fn(&S) -> &SidecarCancellation,
        run: fn(&mut S, &I) -> Result<O, InferenceError>,
        backend_of: fn(&S) -> Option<&str>,
    ) -> std::io::Result<Self>
    where
        S: 'static,
    {
        Self::start_inner(
            name,
            spawn,
            handle,
            run,
            Some((component, status)),
            backend_of,
        )
    }

    fn start_inner<S>(
        name: &str,
        spawn: impl Fn(&dyn Fn(&SidecarCancellation) -> bool) -> Result<S, InferenceError>
        + Send
        + 'static,
        handle: fn(&S) -> &SidecarCancellation,
        run: fn(&mut S, &I) -> Result<O, InferenceError>,
        observed_status: Option<(&'static str, Status)>,
        backend_of: fn(&S) -> Option<&str>,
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
        let backend = Arc::new(Mutex::new(None));
        let reported_backend = Arc::clone(&backend);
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
                let retry_policy = RetryPolicy::default();
                let mut retry_number = 1;
                let reply = loop {
                    let attempt = (|| {
                        let instance = match session.as_mut() {
                            Some(instance) => instance,
                            None => {
                                let instance = session.insert(spawn(&register)?);
                                if let Ok(mut label) = reported_backend.lock() {
                                    *label = backend_of(instance).map(str::to_owned);
                                }
                                instance
                            }
                        };
                        if !register(handle(instance)) {
                            return Ok(None);
                        }
                        run(instance, &job.input).map(Some)
                    })();
                    match attempt {
                        Ok(value) => {
                            if let Some((component, status)) = &observed_status {
                                set_status(status, component, None);
                            }
                            break Ok(value);
                        }
                        Err(error) => {
                            session = None;
                            if let Ok(mut label) = reported_backend.lock() {
                                *label = None;
                            }
                            if state.generation.load(Ordering::Acquire) != job.generation {
                                break Ok(None);
                            }
                            if let Some((component, status)) = &observed_status {
                                set_status(
                                    status,
                                    component,
                                    Some(format!(
                                        "Sidecar 重启中（第 {retry_number} 次重试）：{error}"
                                    )),
                                );
                            }
                            match retry_policy.wait_before_retry(retry_number, || {
                                state.generation.load(Ordering::Acquire) != job.generation
                            }) {
                                RetryWait::Ready => retry_number += 1,
                                RetryWait::Cancelled => {
                                    if let Some((component, status)) = &observed_status {
                                        set_status(status, component, None);
                                    }
                                    break Ok(None);
                                }
                                RetryWait::Exhausted => {
                                    if let Some((component, status)) = &observed_status {
                                        set_status(
                                            status,
                                            component,
                                            Some(format!(
                                                "Sidecar 重启失败，窗口已放弃（共重试 {} 次）：{error}",
                                                retry_number - 1
                                            )),
                                        );
                                    }
                                    break Err(error);
                                }
                            }
                        }
                    }
                };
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
            disabled: false,
            backend,
        })
    }

    fn submit(&mut self, generation: u64, input: I) -> bool {
        if self.disabled
            || self.busy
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
    cache: Option<CacheBridge>,
    cache_loaded: bool,
    cached_completed: Vec<(i64, i64)>,
    cache_pending: Vec<(i64, i64)>,
    cached_segments: Vec<SubtitleSegment>,
    restored: VecDeque<SubtitleSegment>,
    asr_window: Option<(u64, i64, i64)>,
    llm_window: Option<(u64, i64, i64)>,
    cache_finished_at_load: bool,
    sequential_from_zero: bool,
    export_queued: bool,
    export_base: PathBuf,
    status: Status,
}

impl LiveInference {
    pub(crate) fn discover(
        path: PathBuf,
        generation: u64,
        seek_ms: i64,
        asr_model_override: Option<PathBuf>,
        llm_model_override: Option<PathBuf>,
        subtitle_languages: Option<(&str, &str)>,
        glossary_path: Option<&Path>,
    ) -> Result<Self, String> {
        let discovered = WorkerFactory::discover().map_err(|error| error.to_string())?;
        let mut config = discovered.config().clone();
        // 显式环境变量仍优先于用户设置；未指定环境路径时才采用保存的本地模型。
        if std::env::var_os("AOIDOS_ASR_MODEL").is_none()
            && let Some(path) = asr_model_override
        {
            config.asr.model = path;
        }
        if std::env::var_os("AOIDOS_LLM_MODEL").is_none()
            && let Some(path) = llm_model_override
        {
            config.llm.model = path;
        }
        let (source, target) = subtitle_languages.unwrap_or(("auto", "zh"));
        if std::env::var_os("AOIDOS_ASR_SOURCE_LANGUAGE").is_none() {
            config.asr.source_language = if source == "auto" {
                SourceLanguage::Auto
            } else {
                SourceLanguage::Code(source.to_owned())
            };
        }
        let factory = WorkerFactory::new(config);
        if !factory.config().asr.model.is_file() {
            return Err("ASR 模型不可用，继续普通视频播放".into());
        }
        // 媒体探测期间可能已 Seek，让预读线程观察到首次异步定位的代际变化。
        let initial_generation = if seek_ms > 0 {
            generation.saturating_sub(1)
        } else {
            generation
        };
        let prefetch = BackgroundAsrPrefetch::start(path.clone(), initial_generation)
            .map_err(|error| format!("启动 AI 音频预读失败：{error}"))?;
        let config = factory.config().clone();
        let source_language = config.asr.source_language.as_str().to_owned();
        let target_language =
            std::env::var("AOIDOS_TARGET_LANGUAGE").unwrap_or_else(|_| target.to_owned());
        let glossary_override = std::env::var_os("AOIDOS_GLOSSARY");
        let glossary = glossary_override
            .as_deref()
            .map(Path::new)
            .or_else(|| glossary_path.filter(|path| path.is_file()))
            .and_then(|path| load_glossary(path).map_err(|err| eprintln!("{err}")).ok())
            .unwrap_or_default();
        let status = Arc::new(Mutex::new(BTreeMap::new()));
        let export_path = path.clone();
        let asr_factory = factory.clone();
        let asr = Worker::start_reported(
            "echo-asr",
            "ASR",
            Arc::clone(&status),
            move |register| asr_factory.spawn_asr_controlled(register),
            AsrSession::cancellation_handle,
            |session, batch: &AsrAudioBatch| session.transcribe_at(batch.start_ms, &batch.samples),
            AsrSession::backend,
        )
        .map_err(|error| format!("启动 ASR 工作线程失败：{error}"))?;
        let llm = if factory.config().llm.model.is_file() {
            match Worker::start_reported(
                "echo-translate",
                "LLM",
                Arc::clone(&status),
                move |register| factory.spawn_llm_controlled(register),
                LlmSession::cancellation_handle,
                translate,
                LlmSession::backend,
            ) {
                Ok(worker) => Some(worker),
                Err(error) => {
                    set_status(
                        &status,
                        "LLM",
                        Some(format!("启动翻译工作线程失败：{error}")),
                    );
                    None
                }
            }
        } else {
            set_status(
                &status,
                "LLM",
                Some("未选择已安装的翻译模型，继续生成原文字幕".into()),
            );
            None
        };
        let cache = CacheBridge::start(
            path,
            config,
            llm.as_ref().map(|_| target_language.clone()),
            glossary.clone(),
            generation,
            Arc::clone(&status),
        );
        let export_language = llm
            .as_ref()
            .map_or(source_language.as_str(), |_| target_language.as_str());
        let export_language = if export_language == "auto" || export_language.is_empty() {
            "und"
        } else {
            export_language
        };
        let language_suffix: String = export_language
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || character == '-' {
                    character
                } else {
                    '-'
                }
            })
            .collect();
        let language_suffix = if language_suffix.is_empty() {
            "und"
        } else {
            &language_suffix
        };
        let export_base = export_path.with_extension(format!("{language_suffix}.subtitle"));
        let mut live = Self {
            asr,
            llm,
            prefetch,
            translations: VecDeque::new(),
            context: VecDeque::new(),
            source_language,
            target_language,
            glossary,
            // Worker 的默认 CPU 线程上限为 8。可用核心较少时，桌面串行提交推理，
            // 给播放和界面留出调度机会。无头入口继续独立控制其批处理流。
            parallel_workers: thread::available_parallelism()
                .is_ok_and(|cpus| cpus.get() >= MIN_CPUS_FOR_OVERLAPPING_INFERENCE),
            generation,
            seek_ms: 0,
            cache,
            cache_loaded: false,
            cached_completed: Vec::new(),
            cache_pending: Vec::new(),
            cached_segments: Vec::new(),
            restored: VecDeque::new(),
            asr_window: None,
            llm_window: None,
            cache_finished_at_load: false,
            sequential_from_zero: seek_ms == 0,
            export_queued: false,
            export_base,
            status,
        };
        live.seek(generation, seek_ms);
        Ok(live)
    }

    pub(crate) fn seek(&mut self, generation: u64, seek_ms: i64) {
        self.generation = generation;
        self.seek_ms = seek_ms;
        if seek_ms != 0 {
            self.sequential_from_zero = false;
        }
        self.asr.seek(generation);
        self.prefetch.seek(generation, seek_ms);
        if let Some(llm) = &self.llm {
            llm.seek(generation);
        }
        self.translations.clear();
        self.context.clear();
        self.asr_window = None;
        self.llm_window = None;
        self.restored.clear();
        if self.cache_loaded {
            self.restore_cached_for_generation(generation, seek_ms);
        }
    }

    fn poll_cache_ready(&mut self) {
        if self.cache_loaded {
            return;
        }
        let Some(cache) = &self.cache else {
            self.cache_loaded = true;
            return;
        };
        match cache.ready.try_recv() {
            Ok(Ok(bootstrap)) => {
                self.cached_completed = bootstrap.snapshot.completed;
                normalize_ranges(&mut self.cached_completed);
                self.cached_segments = bootstrap.snapshot.segments;
                self.cache_finished_at_load = bootstrap.snapshot.finished;
                self.cache_loaded = true;
                self.restore_cached_for_generation(self.generation, self.seek_ms);
            }
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => self.cache_loaded = true,
            Err(TryRecvError::Empty) => {}
        }
    }

    fn restore_cached_for_generation(&mut self, generation: u64, seek_ms: i64) {
        self.restored.clear();
        self.translations.clear();
        for cached in &self.cached_segments {
            let mut segment = cached.clone();
            segment.generation = generation;
            if segment.translated_text.is_none() && segment.end_ms > seek_ms {
                self.translations.push_back(segment.clone());
            }
            self.restored.push_back(segment);
        }
    }

    pub(crate) fn backends(&self) -> [Option<String>; 2] {
        [
            self.asr.backend.lock().ok().and_then(|label| label.clone()),
            self.llm
                .as_ref()
                .and_then(|worker| worker.backend.lock().ok()?.clone()),
        ]
    }

    pub(crate) fn status(&self) -> Option<String> {
        self.status.lock().ok().and_then(|statuses| {
            (!statuses.is_empty()).then(|| {
                statuses
                    .iter()
                    .map(|(component, detail)| format!("{component}：{detail}"))
                    .collect::<Vec<_>>()
                    .join("；")
            })
        })
    }

    /// 返回已加载或已确认写入 SQLite 的识别窗口范围。
    pub(crate) fn timeline_ranges(&self) -> &[(i64, i64)] {
        &self.cached_completed
    }

    /// 返回当前会话实际运行中的 ASR 与翻译窗口。
    pub(crate) fn timeline_work(&self) -> [Option<(i64, i64)>; 2] {
        let active = |window: Option<(u64, i64, i64)>| {
            window
                .filter(|(generation, _, _)| *generation == self.generation)
                .map(|(_, start, end)| (start, end))
        };
        [active(self.asr_window), active(self.llm_window)]
    }

    pub(crate) fn take_cache_bridge(&mut self) -> Option<CacheBridge> {
        self.cache.take()
    }

    pub(crate) fn step(
        &mut self,
        subtitle_pts_ms: i64,
        prefetch_target_ms: i64,
    ) -> (Vec<SubtitleSegment>, Vec<SubtitleSegment>, Vec<(i64, i64)>) {
        self.poll_cache_ready();
        if let Some(cache) = &self.cache {
            let mut changed = false;
            for saved in cache.saved_windows.try_iter() {
                self.cache_pending.retain(|range| *range != saved.range);
                if saved.committed {
                    self.cached_completed.push(saved.range);
                    changed = true;
                }
            }
            if changed {
                normalize_ranges(&mut self.cached_completed);
            }
        }
        let mut original = Vec::new();
        let mut replaced_windows = Vec::new();
        original.extend(self.restored.drain(..));
        let asr_reply = current_reply(&mut self.asr, self.generation);
        if !self.asr.busy && asr_reply.is_none() {
            self.asr_window = None;
        }
        if let Some(segments) = asr_reply {
            let completed_window = self
                .asr_window
                .take()
                .filter(|(generation, _, _)| *generation == self.generation);
            let identified: Vec<_> = segments
                .into_iter()
                .filter(|segment| segment.end_ms > self.seek_ms)
                .map(|segment| SubtitleSegment {
                    start_ms: segment.start_ms.max(self.seek_ms),
                    end_ms: segment.end_ms,
                    source_text: segment.text,
                    translated_text: None,
                    generation: self.generation,
                })
                .collect();
            let mut newly_identified = Vec::new();
            if let Some((_, start_ms, end_ms)) = completed_window {
                self.translations
                    .retain(|segment| !(start_ms..=end_ms).contains(&segment.start_ms));
                let identified =
                    replace_cached_window(&mut self.cached_segments, &identified, start_ms, end_ms);
                newly_identified.clone_from(&identified);
                original.extend(identified.iter().cloned());
                replaced_windows.push((start_ms, end_ms));
                if let Some(cache) = &self.cache {
                    let cached_window = identified
                        .iter()
                        .filter(|segment| segment.end_ms > start_ms && segment.start_ms <= end_ms)
                        .cloned()
                        .map(|mut segment| {
                            segment.start_ms = segment.start_ms.max(start_ms);
                            segment.end_ms = segment.end_ms.min(end_ms.saturating_add(1));
                            segment
                        })
                        .collect();
                    if cache.save_window(start_ms, end_ms, cached_window) {
                        self.cache_pending.push((start_ms, end_ms));
                    } else {
                        set_status(
                            &self.status,
                            "缓存",
                            Some("字幕缓存队列已满，继续实时播放".into()),
                        );
                    }
                }
            } else {
                merge_cached_segments(&mut self.cached_segments, &identified);
                newly_identified.clone_from(&identified);
                original.extend(identified.iter().cloned());
            }
            if self.llm.is_some() {
                self.translations.extend(
                    newly_identified
                        .into_iter()
                        .filter(|segment| segment.translated_text.is_none()),
                );
                self.translations
                    .retain(|segment| segment.end_ms > subtitle_pts_ms);
                // 优先翻译当前及最近即将出现的字幕，识别独立继续。
                self.translations.truncate(64);
            }
        }
        let mut translated = Vec::new();
        if let Some(llm) = &mut self.llm {
            let translation_reply = current_reply(llm, self.generation);
            if !llm.busy {
                self.llm_window = None;
            }
            translated = translation_reply
                .unwrap_or_default()
                .into_iter()
                .filter(|translation| {
                    self.cached_segments.iter().any(|segment| {
                        segment.start_ms == translation.start_ms
                            && segment.end_ms == translation.end_ms
                            && segment.source_text == translation.source_text
                    })
                })
                .collect();
            if !translated.is_empty()
                && let Some(cache) = &self.cache
            {
                if !cache.save_translations(translated.clone()) {
                    set_status(
                        &self.status,
                        "缓存",
                        Some("字幕缓存队列已满，继续实时播放".into()),
                    );
                }
                merge_cached_segments(&mut self.cached_segments, &translated);
            }
            if !llm.busy
                && (self.parallel_workers || !self.asr.busy)
                && let Some(segments) =
                    take_current_translation_batch(&mut self.translations, subtitle_pts_ms)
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
                let start_ms = segments.iter().map(|segment| segment.start_ms).min();
                let end_ms = segments.iter().map(|segment| segment.end_ms).max();
                if llm.submit(self.generation, Translation { request, segments })
                    && let (Some(start_ms), Some(end_ms)) = (start_ms, end_ms)
                {
                    self.llm_window = Some((self.generation, start_ms, end_ms));
                }
            }
        }
        let translation_busy = self.llm.as_ref().is_some_and(|llm| llm.busy);
        if self.cache_loaded
            && !self.asr.busy
            && (self.parallel_workers || !translation_busy)
            && let Some(result) = self.prefetch.poll(prefetch_target_ms)
        {
            match result {
                Ok(batch) => {
                    let start_ms = batch.start_ms;
                    let end_ms = batch.end_ms();
                    let is_cached = ranges_cover(
                        self.cached_completed.iter().chain(&self.cache_pending),
                        start_ms,
                        end_ms,
                    );
                    if !self.cache_finished_at_load
                        && !is_cached
                        && self.asr.submit(self.generation, batch)
                    {
                        self.asr_window = Some((self.generation, start_ms, end_ms));
                    }
                }
                Err(err) => {
                    self.sequential_from_zero = false;
                    eprintln!("AI 音频预读失败：{err}");
                }
            }
        }
        if self.cache_loaded
            && !self.cache_finished_at_load
            && !self.export_queued
            && self.sequential_from_zero
            && self.prefetch.reached_eof()
            && !self.asr.busy
            && !self.asr.disabled
            && self.translations.is_empty()
            && !self
                .llm
                .as_ref()
                .is_some_and(|worker| worker.busy || worker.disabled)
            && !self.cache.as_ref().is_some_and(CacheBridge::has_failed)
        {
            let complete_translations = self.llm.is_none()
                || self
                    .cached_segments
                    .iter()
                    .all(|segment| segment.translated_text.is_some());
            if complete_translations
                && let Some(cache) = &self.cache
                && cache
                    .complete_and_publish(self.cached_segments.clone(), self.export_base.clone())
            {
                self.export_queued = true;
            }
        }
        (original, translated, replaced_windows)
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

fn merge_cached_segments(target: &mut Vec<SubtitleSegment>, incoming: &[SubtitleSegment]) {
    for segment in incoming {
        if let Some(existing) = target.iter_mut().find(|existing| {
            existing.start_ms == segment.start_ms
                && existing.end_ms == segment.end_ms
                && existing.source_text == segment.source_text
        }) {
            if segment.translated_text.is_some() {
                existing
                    .translated_text
                    .clone_from(&segment.translated_text);
            }
            existing.generation = segment.generation;
        } else {
            target.push(segment.clone());
        }
    }
}

fn normalize_ranges(ranges: &mut Vec<(i64, i64)>) {
    ranges.retain(|(start, end)| *start >= 0 && *end >= *start);
    ranges.sort_unstable();
    let mut merged = 0;
    for index in 0..ranges.len() {
        let (start, end) = ranges[index];
        if merged > 0 && start <= ranges[merged - 1].1.saturating_add(1) {
            ranges[merged - 1].1 = ranges[merged - 1].1.max(end);
        } else {
            ranges[merged] = (start, end);
            merged += 1;
        }
    }
    ranges.truncate(merged);
}

fn ranges_cover<'a>(
    ranges: impl Iterator<Item = &'a (i64, i64)>,
    start_ms: i64,
    end_ms: i64,
) -> bool {
    if start_ms < 0 || end_ms < start_ms {
        return false;
    }
    let mut ranges: Vec<_> = ranges.copied().collect();
    ranges.sort_unstable();
    let mut next = start_ms;
    for (start, end) in ranges {
        if end < next {
            continue;
        }
        if start > next {
            return false;
        }
        if end >= end_ms {
            return true;
        }
        next = end.saturating_add(1);
    }
    false
}

fn replace_cached_window(
    target: &mut Vec<SubtitleSegment>,
    incoming: &[SubtitleSegment],
    start_ms: i64,
    end_ms: i64,
) -> Vec<SubtitleSegment> {
    let previous: Vec<_> = target
        .iter()
        .filter(|segment| (start_ms..=end_ms).contains(&segment.start_ms))
        .cloned()
        .collect();
    let mut replacements = incoming.to_vec();
    for segment in &mut replacements {
        if segment.translated_text.is_none()
            && let Some(existing) = previous.iter().find(|existing| {
                existing.start_ms == segment.start_ms
                    && existing.end_ms == segment.end_ms
                    && existing.source_text == segment.source_text
            })
        {
            segment
                .translated_text
                .clone_from(&existing.translated_text);
        }
    }
    target.retain(|segment| !(start_ms..=end_ms).contains(&segment.start_ms));
    target.extend(replacements.iter().cloned());
    replacements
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
            worker.disabled = true;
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

    #[test]
    fn cached_timeline_merges_adjacent_closed_windows_and_keeps_gaps() {
        let mut ranges = vec![(110, 220), (40, 100), (10, 39), (20, 35), (5, 2)];
        normalize_ranges(&mut ranges);
        assert_eq!(ranges, [(10, 100), (110, 220)]);
        assert!(!ranges_cover(ranges.iter(), 20, 120));
        assert!(ranges_cover(ranges.iter().chain(&[(101, 109)]), 20, 120));
    }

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

    #[test]
    fn delayed_subtitle_time_keeps_pre_seek_cue_eligible_for_translation() {
        let mut translations = VecDeque::from([SubtitleSegment {
            start_ms: 100,
            end_ms: 300,
            source_text: "延后显示的字幕".into(),
            translated_text: None,
            generation: 1,
        }]);

        // 播放时钟已到 550 ms，但 +300 ms 延迟下字幕时间仍为 250 ms。
        let Some(batch) = take_current_translation_batch(&mut translations, 250) else {
            panic!("延后字幕尚未过期，仍应进入翻译");
        };
        assert_eq!(batch[0].source_text, "延后显示的字幕");
    }
}
