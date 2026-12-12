//! `echo-cli`：L4 共享无头批处理引擎。
//!
//! 同时服务 `aoidos-echo sub ...`（桌面二进制内置无头模式）与独立零 GUI 二进制 `aoidos-echo-cli`。
//! 严禁在本 crate 引入 `slint`、`wgpu` 或任何窗口系统依赖。

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use echo_inference::{
    AsrSegment, AsrSession, AsrWorkerConfig, InferenceError as CliError, LlmSession,
    LlmWorkerConfig, SourceLanguage, TranslationRequest, WorkerConfig, WorkerFactory,
    load_glossary,
};

use echo_core::{SubtitleIndex, SubtitleSegment, resolve_non_overwriting_srt_path};
use echo_inference::cache::{CacheKey, CacheSnapshot, SubtitleCache};
use echo_ipc::{RetryPolicy, RetryWait, SidecarCancellation, WorkerKind};
use echo_media::AsrAudioReader;
use echo_models::{
    BatchTranslateConfig, ModelMirror, builtin_asr_presets, builtin_translation_presets,
    default_models_dir, download_model, find_model, parse_srt, publish_srt_without_replace,
    recommend_models, resume_segment_translations,
};

/// 解析后的无头 CLI 指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Version,
    Help,
    Models,
    ModelsDownload(ModelsDownloadSpec),
    Sub(Box<SubJobSpec>),
}

/// 模型下载命令参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelsDownloadSpec {
    pub model_id: String,
    pub mirror: ModelMirror,
    pub models_dir: Option<PathBuf>,
}

/// 离线字幕生成批处理任务参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubJobSpec {
    pub input_video: PathBuf,
    pub input_srt: Option<PathBuf>,
    pub glossary: Option<PathBuf>,
    pub output_srt: PathBuf,
    pub bilingual: bool,
    pub asr_worker: Option<PathBuf>,
    pub llm_worker: Option<PathBuf>,
    pub asr_model: Option<PathBuf>,
    pub vad_model: Option<PathBuf>,
    pub no_vad: bool,
    pub llm_model: Option<PathBuf>,
    pub source_language: String,
    pub source_language_explicit: bool,
    pub target_language: String,
    pub cpu: bool,
    pub gpu_layers: Option<u32>,
}

/// 桌面「整片翻译」使用的结构化批处理选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullTranslationOptions {
    pub input_video: PathBuf,
    pub source_language: String,
    pub target_language: String,
    pub asr_model: Option<PathBuf>,
    pub llm_model: Option<PathBuf>,
    pub glossary: Option<PathBuf>,
    pub vad_enabled: bool,
}

/// 整片翻译取消句柄；会立即终止当前正在握手或推理的 Sidecar。
#[derive(Default)]
pub struct FullTranslationCancellation {
    cancelled: AtomicBool,
    active_worker: Mutex<Option<(u64, SidecarCancellation)>>,
    next_worker_id: AtomicU64,
}

impl FullTranslationCancellation {
    /// 取消当前任务，并立即终止已注册的 Worker。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let worker = match self.active_worker.lock() {
            Ok(mut active) => active.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some((_, worker)) = worker {
            worker.cancel();
        }
    }

    /// 检查当前整片任务是否已取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn register_worker(&self, worker: &SidecarCancellation) -> Option<u64> {
        let mut active = match self.active_worker.lock() {
            Ok(active) => active,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.is_cancelled() || active.is_some() {
            drop(active);
            worker.cancel();
            return None;
        }
        let id = self.next_worker_id.fetch_add(1, Ordering::Relaxed);
        *active = Some((id, worker.clone()));
        Some(id)
    }

    fn clear_worker(&self, id: u64) {
        let mut active = match self.active_worker.lock() {
            Ok(active) => active,
            Err(poisoned) => poisoned.into_inner(),
        };
        if active
            .as_ref()
            .is_some_and(|(active_id, _)| *active_id == id)
        {
            active.take();
        }
    }
}

struct GuardedWorker<'a, S> {
    session: S,
    cancellation: Option<&'a FullTranslationCancellation>,
    registration: Option<u64>,
}

impl<S> Deref for GuardedWorker<'_, S> {
    type Target = S;

    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl<S> DerefMut for GuardedWorker<'_, S> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

impl<S> Drop for GuardedWorker<'_, S> {
    fn drop(&mut self) {
        if let (Some(cancellation), Some(registration)) = (self.cancellation, self.registration) {
            cancellation.clear_worker(registration);
        }
    }
}

/// 复用共享批处理、缓存和批译上下文生成整片双语字幕，不发布 SRT 文件。
/// 成功但无字幕时返回空向量；取消和推理失败通过错误返回。
pub fn translate_full_video(
    options: FullTranslationOptions,
    cancelled: &FullTranslationCancellation,
) -> Result<Vec<SubtitleSegment>, String> {
    let output_srt = resolve_non_overwriting_srt_path(&options.input_video, |_| false);
    let spec = SubJobSpec {
        input_video: options.input_video,
        input_srt: None,
        glossary: options.glossary,
        output_srt,
        bilingual: true,
        asr_worker: None,
        llm_worker: None,
        asr_model: options.asr_model,
        vad_model: None,
        no_vad: !options.vad_enabled,
        llm_model: options.llm_model,
        source_language: options.source_language,
        source_language_explicit: true,
        target_language: options.target_language,
        cpu: false,
        gpu_layers: None,
    };
    execute_sub_inner(spec, Some(cancelled), false, true).map(|(segments, _)| segments)
}

/// 解析命令行参数（不含 argv[0]），按真实文件系统检测 `.srt` 落盘冲突。
pub fn parse_args<I, S>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    parse_args_with(args, |p| p.exists())
}

/// 解析命令行参数并注入文件存在性判定函数（便于纯内存单测与 Miri 隔离测试）。
pub fn parse_args_with<I, S>(
    args: I,
    exists: impl FnMut(&std::path::Path) -> bool,
) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let tokens: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    match tokens.first().map(String::as_str) {
        None | Some("-h" | "--help") => Ok(CliCommand::Help),
        Some("-V" | "--version") => Ok(CliCommand::Version),
        Some("models") => parse_models_args(&tokens[1..]),
        Some("sub") => parse_sub_args(&tokens[1..], exists),
        Some(other) => Err(format!("未知子命令：{other}\n{}", usage())),
    }
}

fn parse_models_args(args: &[String]) -> Result<CliCommand, String> {
    match args.first().map(String::as_str) {
        None => return Ok(CliCommand::Models),
        Some("-h" | "--help") => return Ok(CliCommand::Help),
        Some("download") => {}
        Some(other) => {
            return Err(format!("models 子命令不支持参数：{other}\n{}", usage()));
        }
    }
    if matches!(args.get(1).map(String::as_str), Some("-h" | "--help")) {
        return Ok(CliCommand::Help);
    }

    let model_id = args
        .get(1)
        .filter(|id| !id.is_empty() && !id.starts_with('-'))
        .ok_or_else(|| format!("models download 缺少模型 ID\n{}", usage()))?
        .clone();
    let mut mirror = ModelMirror::HuggingFace;
    let mut models_dir = None;
    let mut idx = 2;
    while idx < args.len() {
        match args[idx].as_str() {
            "--mirror" => {
                let value = args
                    .get(idx + 1)
                    .ok_or_else(|| "--mirror 需要指定镜像别名或 URL".to_owned())?;
                mirror = parse_model_mirror(value)?;
                idx += 2;
            }
            "--dir" => {
                let value = args
                    .get(idx + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or_else(|| "--dir 需要指定模型目录路径".to_owned())?;
                models_dir = Some(PathBuf::from(value));
                idx += 2;
            }
            "-h" | "--help" => return Ok(CliCommand::Help),
            flag => return Err(format!("models download 不支持参数：{flag}\n{}", usage())),
        }
    }

    Ok(CliCommand::ModelsDownload(ModelsDownloadSpec {
        model_id,
        mirror,
        models_dir,
    }))
}

fn parse_model_mirror(value: &str) -> Result<ModelMirror, String> {
    match value {
        "hf" => Ok(ModelMirror::HuggingFace),
        "hf-mirror" => Ok(ModelMirror::HfMirror),
        "modelscope" => Ok(ModelMirror::ModelScope),
        custom if custom.starts_with("https://") || custom.starts_with("http://") => {
            if custom.contains('{') || custom.contains('}') {
                ModelMirror::validate_custom_url_template(custom)
                    .map_err(|err| format!("无效的 --mirror URL 模板：{err}"))?;
                Ok(ModelMirror::CustomUrlTemplate(custom.to_owned()))
            } else {
                ModelMirror::validate_custom_base_url(custom)?;
                Ok(ModelMirror::CustomBaseUrl(custom.to_owned()))
            }
        }
        _ => Err(format!(
            "无效的 --mirror 值：{value}（使用 hf、hf-mirror、modelscope 或 http(s) URL）"
        )),
    }
}

fn parse_sub_args(
    args: &[String],
    exists: impl FnMut(&std::path::Path) -> bool,
) -> Result<CliCommand, String> {
    let mut input: Option<PathBuf> = None;
    let mut bilingual = true;
    let mut asr_worker: Option<PathBuf> = None;
    let mut llm_worker: Option<PathBuf> = None;
    let mut input_srt = None;
    let mut glossary = None;
    let mut asr_model = None;
    let mut vad_model = None;
    let mut no_vad = false;
    let mut llm_model = None;
    let mut source_language = "auto".to_owned();
    let mut source_language_explicit = false;
    let mut target_language = "zh".to_owned();
    let mut cpu = false;
    let mut gpu_layers = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--bilingual" => {
                bilingual = true;
                idx += 1;
            }
            "--mono" => {
                bilingual = false;
                idx += 1;
            }
            "--asr-worker" => {
                let path = args
                    .get(idx + 1)
                    .ok_or_else(|| "--asr-worker 需要指定可执行文件路径".to_owned())?;
                asr_worker = Some(PathBuf::from(path));
                idx += 2;
            }
            "--llm-worker" => {
                let path = args
                    .get(idx + 1)
                    .ok_or_else(|| "--llm-worker 需要指定可执行文件路径".to_owned())?;
                llm_worker = Some(PathBuf::from(path));
                idx += 2;
            }
            "--asr-model" | "--vad-model" | "--llm-model" | "--srt" | "--glossary"
            | "--source-language" | "--target-language" | "--gpu-layers" => {
                let flag = args[idx].as_str();
                let value = args
                    .get(idx + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or_else(|| format!("{flag} 需要指定值"))?;
                match flag {
                    "--asr-model" => asr_model = Some(PathBuf::from(value)),
                    "--vad-model" => vad_model = Some(PathBuf::from(value)),
                    "--llm-model" => llm_model = Some(PathBuf::from(value)),
                    "--srt" => input_srt = Some(PathBuf::from(value)),
                    "--glossary" => glossary = Some(PathBuf::from(value)),
                    "--source-language" => source_language.clone_from(value),
                    "--target-language" => target_language.clone_from(value),
                    "--gpu-layers" => {
                        gpu_layers = Some(
                            value
                                .parse::<u32>()
                                .map_err(|_| "--gpu-layers 必须是非负整数".to_owned())?,
                        );
                    }
                    _ => return Err(format!("内部参数解析错误：{flag}")),
                }
                if flag == "--source-language" {
                    source_language_explicit = true;
                }
                idx += 2;
            }
            "--no-vad" => {
                no_vad = true;
                idx += 1;
            }
            "--cpu" => {
                cpu = true;
                idx += 1;
            }
            "-h" | "--help" => return Ok(CliCommand::Help),
            flag if flag.starts_with('-') => {
                return Err(format!("sub 子命令不支持参数：{flag}\n{}", usage()));
            }
            path => {
                if input.is_some() {
                    return Err(format!("重复的输入视频路径：{path}"));
                }
                input = Some(PathBuf::from(path));
                idx += 1;
            }
        }
    }

    let input_video = input.ok_or_else(|| format!("sub 子命令缺少输入视频路径\n{}", usage()))?;
    let output_srt = resolve_non_overwriting_srt_path(&input_video, exists);
    Ok(CliCommand::Sub(Box::new(SubJobSpec {
        input_video,
        input_srt,
        glossary,
        output_srt,
        bilingual,
        asr_worker,
        llm_worker,
        asr_model,
        vad_model,
        no_vad,
        llm_model,
        source_language,
        source_language_explicit,
        target_language,
        cpu,
        gpu_layers,
    })))
}

/// 执行无头 CLI 指令并返回标准输出文本。
pub fn execute(cmd: CliCommand) -> Result<String, String> {
    match cmd {
        CliCommand::Version => Ok(format!(
            "aoidos-echo-cli {} (asr={}, llm={})",
            env!("CARGO_PKG_VERSION"),
            WorkerKind::Asr.binary_filename(),
            WorkerKind::Llm.binary_filename()
        )),
        CliCommand::Help => Ok(usage().to_owned()),
        CliCommand::Models => {
            let profile = echo_models::detect_hardware_profile();
            let rec = recommend_models(&profile);
            let mut out = format!(
                "推荐档位：{:?}\n  ASR: {} ({})\n  翻译: {} ({})\n    说明：{}",
                rec.tier,
                rec.asr.id,
                rec.asr.download_url(&ModelMirror::HuggingFace),
                rec.llm.id,
                rec.llm.download_url(&ModelMirror::HuggingFace),
                rec.llm.license_note,
            );
            for (title, presets) in [
                ("ASR 模型", builtin_asr_presets()),
                ("翻译模型", builtin_translation_presets()),
            ] {
                out.push_str(&format!("\n\n{title}"));
                for preset in presets {
                    out.push_str(&format!("\n  - {} | {}", preset.id, preset.license_note));
                }
            }
            Ok(out)
        }
        CliCommand::ModelsDownload(spec) => {
            let model = find_model(&spec.model_id)
                .ok_or_else(|| format!("未知模型 ID：{}", spec.model_id))?;
            let models_dir = match spec.models_dir {
                Some(path) => path,
                None => std::env::var_os("AOIDOS_MODELS_DIR")
                    .map(PathBuf::from)
                    .or_else(default_models_dir)
                    .ok_or_else(|| "无法确定默认模型目录，请使用 --dir 指定路径".to_owned())?,
            };
            let path = download_model(&model, &spec.mirror, &models_dir)
                .map_err(|err| format!("模型下载失败：{err}"))?;
            Ok(format!("模型已下载并校验：{}", path.display()))
        }
        CliCommand::Sub(spec) => execute_sub(*spec),
    }
}

fn execute_sub(spec: SubJobSpec) -> Result<String, String> {
    execute_sub_inner(spec, None, true, false).map(|(_, message)| message)
}

fn execute_sub_inner(
    spec: SubJobSpec,
    cancelled: Option<&FullTranslationCancellation>,
    publish: bool,
    env_priority: bool,
) -> Result<(Vec<SubtitleSegment>, String), String> {
    check_cancelled(cancelled)?;
    let mut factory = WorkerFactory::discover().map_err(|err| err.to_string())?;
    let mut config = factory.config().clone();
    if let Some(path) = spec.asr_worker {
        config.asr.binary = Some(path);
    }
    if let Some(path) = spec.llm_worker {
        config.llm.binary = Some(path);
    }
    if let Some(path) = spec.asr_model
        && (!env_priority || std::env::var_os("AOIDOS_ASR_MODEL").is_none())
    {
        config.asr.model = path;
    }
    if let Some(path) = spec.vad_model {
        config.asr.vad_model = Some(path);
    }
    if spec.no_vad && (!env_priority || std::env::var_os("AOIDOS_ASR_VAD_MODE").is_none()) {
        config.asr.vad_enabled = false;
    }
    if let Some(path) = spec.llm_model
        && (!env_priority || std::env::var_os("AOIDOS_LLM_MODEL").is_none())
    {
        config.llm.model = path;
    }
    if spec.source_language_explicit
        && (!env_priority || std::env::var_os("AOIDOS_ASR_SOURCE_LANGUAGE").is_none())
    {
        config.asr.source_language = if spec.source_language == "auto" {
            SourceLanguage::Auto
        } else {
            SourceLanguage::Code(spec.source_language.clone())
        };
    }
    config.asr.cpu |= spec.cpu;
    if spec.gpu_layers.is_some() {
        config.llm.gpu_layers = spec.gpu_layers;
    }
    let effective_source_language = config.asr.source_language.as_str().to_owned();
    let target_language = if env_priority {
        std::env::var("AOIDOS_TARGET_LANGUAGE").unwrap_or_else(|_| spec.target_language.clone())
    } else {
        spec.target_language.clone()
    };
    factory = WorkerFactory::new(config);

    let glossary_path = if env_priority {
        std::env::var_os("AOIDOS_GLOSSARY")
            .map(PathBuf::from)
            .or(spec.glossary)
    } else {
        spec.glossary
    };
    let glossary = match glossary_path.as_deref() {
        Some(path) => load_glossary(path).map_err(|err| err.to_string())?,
        None => Default::default(),
    };

    let translate = spec.bilingual || spec.input_srt.is_some();
    let target = translate.then_some(target_language.as_str());
    let (mut cache, mut snapshot) = match (|| {
        let mut key = CacheKey::for_job(
            &spec.input_video,
            factory.config(),
            target,
            &glossary,
            spec.input_srt.as_deref(),
        )?;
        // 桌面全片任务的译文依赖顺序上下文，实时片段使用独立的缓存身份。
        if !publish {
            key.profile.insert_str(0, "full-video-order-v1:");
        }
        let database = SubtitleCache::open_default()?;
        let snapshot = database.load(&key, 1)?;
        Ok::<_, CliError>(((database, key), snapshot))
    })() {
        Ok((job, snapshot)) => (Some(job), snapshot),
        Err(error) => {
            eprintln!("{error}");
            (None, CacheSnapshot::default())
        }
    };

    let mut segments = if snapshot.finished && !snapshot.completed.is_empty() {
        snapshot.segments
    } else if let Some(srt_path) = spec.input_srt.as_deref() {
        let input = std::fs::read_to_string(srt_path)
            .map_err(|err| format!("读取外挂 SRT 失败（{}）：{err}", srt_path.display()))?;
        let segments = parse_srt(&input).map_err(|err| format!("解析外挂 SRT 失败：{err}"))?;
        let end = segments
            .iter()
            .map(|segment| segment.end_ms)
            .max()
            .unwrap_or(0);
        checkpoint(&mut cache, |database, key| {
            database.save_window(key, 0, end, &segments)?;
            database.mark_complete(key)
        });
        segments
    } else {
        let mut reader = AsrAudioReader::open(&spec.input_video)
            .map_err(|err| format!("打开媒体音轨失败：{err}"))?;
        let mut asr = None;
        let mut combined = std::mem::take(&mut snapshot.segments);
        let mut had_pcm = false;
        while let Some(batch) = reader
            .next_batch()
            .map_err(|err| format!("解码音频失败：{err}"))?
        {
            check_cancelled(cancelled)?;
            if batch.samples.is_empty() {
                continue;
            }
            had_pcm = true;
            let start = batch.start_ms;
            let end = batch.end_ms();
            if snapshot.covers(start, end) {
                continue;
            }
            let recognized = supervise(
                &mut asr,
                || spawn_asr_guarded(&factory, cancelled),
                |session| session.transcribe_at(start, &batch.samples),
                cancelled,
            )?;
            let mut window: Vec<_> = recognized
                .into_iter()
                .filter_map(|item| {
                    let start_ms = item.start_ms.max(start);
                    let end_ms = item.end_ms.min(end.saturating_add(1));
                    (start_ms < end_ms && !item.text.trim().is_empty()).then_some(SubtitleSegment {
                        start_ms,
                        end_ms,
                        source_text: item.text,
                        translated_text: None,
                        generation: 1,
                    })
                })
                .collect();
            replace_window(&mut combined, start, end, &mut window);
            checkpoint(&mut cache, |database, key| {
                database.save_window(key, start, end, &window)
            });
            combined.extend(window);
        }
        if !had_pcm {
            return Err("媒体没有可用的 PCM 音频数据或音轨；未保存完成状态，也未生成空字幕".into());
        }
        if let Some(mut worker) = asr.take() {
            let _ = worker.shutdown();
        }
        check_cancelled(cancelled)?;
        checkpoint(&mut cache, SubtitleCache::mark_complete);
        checkpoint(&mut cache, |database, key| {
            // 另一个进程可能先完成任务，使用数据库中的最终字幕版本。
            combined = database.load(key, 1)?.segments;
            Ok(())
        });
        combined
    };

    segments.sort_by(|a, b| {
        (a.start_ms, a.end_ms, &a.source_text).cmp(&(b.start_ms, b.end_ms, &b.source_text))
    });
    // 缓存行先于本轮识别的相同片段，保留其既有译文。
    segments.dedup_by(|a, b| {
        a.start_ms == b.start_ms && a.end_ms == b.end_ms && a.source_text == b.source_text
    });
    if translate {
        let mut llm = None;
        let report = resume_segment_translations(
            &segments,
            &BatchTranslateConfig::default(),
            |lines, context, _glossary| {
                check_cancelled(cancelled)?;
                let request = TranslationRequest {
                    source_language: effective_source_language.clone(),
                    target_language: target_language.clone(),
                    lines: lines.iter().map(|line| (*line).to_owned()).collect(),
                    context: context.iter().map(|line| (*line).to_owned()).collect(),
                    glossary: glossary.clone(),
                };
                supervise(
                    &mut llm,
                    || spawn_llm_guarded(&factory, cancelled),
                    |session| session.translate_lines(request.clone()),
                    cancelled,
                )
            },
            |batch| {
                checkpoint(&mut cache, |database, key| {
                    database.save_translations(key, batch)
                });
            },
        )
        .map_err(|err| format!("字幕批译失败：{err}"))?;
        if let Some(mut worker) = llm.take() {
            let _ = worker.shutdown();
        }
        check_cancelled(cancelled)?;
        segments = report.segments;
    }

    if segments.is_empty() {
        return Ok((
            segments,
            "音频已处理完成，但未检测到可生成字幕的语音；没有导出空 SRT".into(),
        ));
    }
    if !publish {
        return Ok((segments, String::new()));
    }

    let mut index = SubtitleIndex::new();
    for segment in &segments {
        let _ = index.insert(segment.clone());
    }
    let subtitle = index.export_srt(spec.bilingual);
    match publish_srt_without_replace(&spec.input_video, &subtitle) {
        Ok(path) => Ok((segments, format!("字幕已生成：{}", path.display()))),
        Err(err)
            if cache.is_some()
                && matches!(
                    err.kind(),
                    std::io::ErrorKind::ReadOnlyFilesystem | std::io::ErrorKind::PermissionDenied
                ) =>
        {
            Ok((segments, "字幕已保存在本地缓存".into()))
        }
        Err(err) => Err(format!("发布 SRT 失败：{err}")),
    }
}

fn check_cancelled(cancelled: Option<&FullTranslationCancellation>) -> Result<(), String> {
    if cancelled.is_some_and(FullTranslationCancellation::is_cancelled) {
        Err("整片翻译已取消".into())
    } else {
        Ok(())
    }
}

fn replace_window(
    existing: &mut Vec<SubtitleSegment>,
    start_ms: i64,
    end_ms: i64,
    recognized: &mut [SubtitleSegment],
) {
    existing.retain(|old| {
        if !(start_ms..=end_ms).contains(&old.start_ms) {
            return true;
        }
        if let Some(updated) = recognized.iter_mut().find(|segment| {
            segment.start_ms == old.start_ms
                && segment.end_ms == old.end_ms
                && segment.source_text == old.source_text
        }) {
            updated.translated_text.clone_from(&old.translated_text);
        }
        false
    });
}

fn checkpoint(
    cache: &mut Option<(SubtitleCache, CacheKey)>,
    write: impl FnOnce(&mut SubtitleCache, &CacheKey) -> Result<(), CliError>,
) {
    if let Some((database, key)) = cache
        && let Err(error) = write(database, key)
    {
        eprintln!("{error}");
        *cache = None;
    }
}

fn spawn_asr_guarded<'a>(
    factory: &WorkerFactory,
    cancellation: Option<&'a FullTranslationCancellation>,
) -> Result<GuardedWorker<'a, AsrSession>, CliError> {
    if let Some(cancellation) = cancellation {
        let mut registration = None;
        let result = factory.spawn_asr_controlled(|worker| {
            registration = cancellation.register_worker(worker);
            registration.is_some()
        });
        match result {
            Ok(session) => Ok(GuardedWorker {
                session,
                cancellation: Some(cancellation),
                registration,
            }),
            Err(error) => {
                if let Some(registration) = registration {
                    cancellation.clear_worker(registration);
                }
                Err(error)
            }
        }
    } else {
        factory.spawn_asr().map(|session| GuardedWorker {
            session,
            cancellation: None,
            registration: None,
        })
    }
}

fn spawn_llm_guarded<'a>(
    factory: &WorkerFactory,
    cancellation: Option<&'a FullTranslationCancellation>,
) -> Result<GuardedWorker<'a, LlmSession>, CliError> {
    if let Some(cancellation) = cancellation {
        let mut registration = None;
        let result = factory.spawn_llm_controlled(|worker| {
            registration = cancellation.register_worker(worker);
            registration.is_some()
        });
        match result {
            Ok(session) => Ok(GuardedWorker {
                session,
                cancellation: Some(cancellation),
                registration,
            }),
            Err(error) => {
                if let Some(registration) = registration {
                    cancellation.clear_worker(registration);
                }
                Err(error)
            }
        }
    } else {
        factory.spawn_llm().map(|session| GuardedWorker {
            session,
            cancellation: None,
            registration: None,
        })
    }
}

fn supervise<S, T>(
    session: &mut Option<S>,
    mut spawn: impl FnMut() -> Result<S, CliError>,
    mut run: impl FnMut(&mut S) -> Result<T, CliError>,
    cancellation: Option<&FullTranslationCancellation>,
) -> Result<T, String> {
    let policy = RetryPolicy::default();
    let mut retry = 1;
    loop {
        if cancellation.is_some_and(FullTranslationCancellation::is_cancelled) {
            return Err("整片翻译已取消".into());
        }
        let result = match session {
            Some(worker) => run(worker),
            None => spawn().and_then(|worker| run(session.insert(worker))),
        };
        match result {
            Ok(output) => return Ok(output),
            Err(error) => {
                *session = None;
                match policy.wait_before_retry(retry, || {
                    cancellation.is_some_and(FullTranslationCancellation::is_cancelled)
                }) {
                    RetryWait::Ready => {}
                    RetryWait::Cancelled => return Err("整片翻译已取消".into()),
                    RetryWait::Exhausted => return Err(error.to_string()),
                }
                retry += 1;
            }
        }
    }
}

#[must_use]
pub const fn usage() -> &'static str {
    "用法：aoidos-echo-cli <sub <video> [--srt <input.srt>] [--glossary <json>] [--bilingual|--mono] [--asr-worker <path>] [--llm-worker <path>] [--asr-model <path>] [--vad-model <path>] [--no-vad] [--llm-model <path>] [--source-language <code|auto>] [--target-language <code>] [--cpu] [--gpu-layers <integer>] | models [download <id> [--mirror hf|hf-mirror|modelscope|<http(s)-base-or-template>] [--dir <path>]] | --version | --help>"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_help_and_sub_commands() {
        assert_eq!(
            parse_args_with(["--version"], |_| false),
            Ok(CliCommand::Version)
        );
        assert_eq!(parse_args_with(["--help"], |_| false), Ok(CliCommand::Help));

        let cmd = match parse_args_with(["sub", "movie.mkv", "--mono"], |_| false) {
            Ok(CliCommand::Sub(spec)) => spec,
            other => panic!("预期解析为 Sub 任务，实际：{other:?}"),
        };
        assert_eq!(cmd.input_video, PathBuf::from("movie.mkv"));
        assert!(!cmd.bilingual);
        assert_eq!(cmd.source_language, "auto");
        assert_eq!(cmd.target_language, "zh");
    }

    #[test]
    fn parses_worker_model_language_and_srt_options() {
        let parsed = parse_args_with(
            [
                "sub",
                "movie.mkv",
                "--srt",
                "captions.srt",
                "--glossary",
                "terms.json",
                "--asr-model",
                "asr.bin",
                "--vad-model",
                "vad.bin",
                "--llm-model",
                "translate.gguf",
                "--source-language",
                "ja",
                "--target-language",
                "en",
                "--cpu",
                "--gpu-layers",
                "0",
            ],
            |_| false,
        );
        let spec = match parsed {
            Ok(CliCommand::Sub(spec)) => spec,
            other => panic!("预期解析为 Sub 任务，实际：{other:?}"),
        };
        assert_eq!(spec.input_srt, Some(PathBuf::from("captions.srt")));
        assert_eq!(spec.glossary, Some(PathBuf::from("terms.json")));
        assert_eq!(spec.asr_model, Some(PathBuf::from("asr.bin")));
        assert_eq!(spec.vad_model, Some(PathBuf::from("vad.bin")));
        assert_eq!(spec.llm_model, Some(PathBuf::from("translate.gguf")));
        assert_eq!(spec.source_language, "ja");
        assert_eq!(spec.target_language, "en");
        assert!(spec.cpu);
        assert_eq!(spec.gpu_layers, Some(0));
        assert!(parse_args(["sub", "movie.mkv", "--gpu-layers", "-1"]).is_err());
    }

    #[test]
    fn parses_no_vad_and_explicit_auto_language() {
        let parsed = parse_args_with(
            ["sub", "movie.mkv", "--no-vad", "--source-language", "auto"],
            |_| false,
        );
        let spec = match parsed {
            Ok(CliCommand::Sub(spec)) => spec,
            other => panic!("预期解析为 Sub 任务，实际：{other:?}"),
        };
        assert!(spec.no_vad);
        assert!(spec.source_language_explicit);
        assert_eq!(spec.source_language, "auto");
    }

    #[test]
    fn cancellation_is_reported_at_batch_boundaries() {
        let cancelled = FullTranslationCancellation::default();
        assert!(check_cancelled(Some(&cancelled)).is_ok());
        cancelled.cancel();
        assert!(cancelled.is_cancelled());
        assert_eq!(
            check_cancelled(Some(&cancelled)),
            Err("整片翻译已取消".to_owned())
        );
    }

    #[test]
    fn cancellation_prevents_worker_spawn_and_retry() {
        let cancelled = FullTranslationCancellation::default();
        cancelled.cancel();
        let spawn_calls = std::cell::Cell::new(0);
        let result = supervise(
            &mut None::<()>,
            || {
                spawn_calls.set(spawn_calls.get() + 1);
                Err(CliError::new("should not spawn"))
            },
            |_| Ok(()),
            Some(&cancelled),
        );
        assert_eq!(result, Err("整片翻译已取消".into()));
        assert_eq!(spawn_calls.get(), 0, "取消后不得创建或重试 Worker");
    }

    #[cfg(not(miri))]
    #[test]
    fn parses_real_external_srt_and_preserves_existing_output_path() {
        let dir = std::env::temp_dir().join(format!("aoidos-echo-cli-srt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let video = dir.join("clip.mkv");
        let source_srt = dir.join("clip.srt");
        let content = "1\n00:00:01,000 --> 00:00:02,500\nHello world\n";
        assert!(std::fs::write(&source_srt, content).is_ok());
        let parsed = match parse_srt(content) {
            Ok(segments) => segments,
            Err(err) => panic!("测试 SRT 内容解析失败：{err}"),
        };
        assert_eq!(
            parsed.first().map(|segment| segment.source_text.as_str()),
            Some("Hello world")
        );

        let args = [
            "sub".to_owned(),
            video.to_string_lossy().into_owned(),
            "--srt".to_owned(),
            source_srt.to_string_lossy().into_owned(),
        ];
        let spec = match parse_args_with(args, std::path::Path::exists) {
            Ok(CliCommand::Sub(spec)) => spec,
            other => panic!("预期解析为外挂 SRT 任务，实际：{other:?}"),
        };
        assert_eq!(spec.input_srt.as_deref(), Some(source_srt.as_path()));
        assert_eq!(spec.output_srt, dir.join("clip.aoidos.srt"));
        assert_eq!(
            std::fs::read_to_string(&source_srt).ok().as_deref(),
            Some(content)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_unknown_subcommand_or_missing_input() {
        assert!(parse_args(["unknown"]).is_err());
        assert!(parse_args(["sub"]).is_err());
    }

    #[test]
    fn parses_model_download_options_and_rejects_invalid_values() {
        assert_eq!(
            parse_args(["models", "download", "--help"]),
            Ok(CliCommand::Help)
        );
        let parsed = parse_args([
            "models",
            "download",
            "hy-mt2-1.8b-q4_k_m",
            "--mirror",
            "hf-mirror",
            "--dir",
            "/tmp/models",
        ]);
        let spec = match parsed {
            Ok(CliCommand::ModelsDownload(spec)) => spec,
            other => panic!("预期模型下载命令，实际：{other:?}"),
        };
        assert_eq!(spec.model_id, "hy-mt2-1.8b-q4_k_m");
        assert_eq!(spec.mirror, ModelMirror::HfMirror);
        assert_eq!(spec.models_dir, Some(PathBuf::from("/tmp/models")));

        let template = "https://models.example/{repo_path}/{filename}";
        assert_eq!(
            parse_args(["models", "download", "model", "--mirror", template]),
            Ok(CliCommand::ModelsDownload(ModelsDownloadSpec {
                model_id: "model".to_owned(),
                mirror: ModelMirror::CustomUrlTemplate(template.to_owned()),
                models_dir: None,
            }))
        );
        assert!(parse_args(["models", "download"]).is_err());
        assert!(parse_args(["models", "download", "missing", "--mirror", "ftp://host"]).is_err());
        assert!(
            parse_args([
                "models",
                "download",
                "model",
                "--mirror",
                "https://host/{repo_path}"
            ])
            .is_err()
        );
        assert!(parse_args(["models", "download", "model", "--dir"]).is_err());
    }
}
