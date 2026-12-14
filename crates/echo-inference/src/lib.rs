//! 桌面与无头 CLI 共用的 Sidecar 推理会话与运行时配置。

pub mod cache;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use echo_ipc::{HEARTBEAT_INTERVAL, SidecarCancellation, SidecarClient, WorkerKind};
use serde::{Deserialize, Serialize};

/// 桌面与 CLI 推理统一使用的错误；第三方错误类型不越过 crate 边界。
#[derive(Debug)]
pub struct InferenceError {
    message: String,
    vad_unsupported: bool,
}

impl InferenceError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            vad_unsupported: false,
        }
    }

    fn vad_unsupported() -> Self {
        Self {
            message: "当前 ASR Worker 不支持关闭 VAD（握手未确认 vad_enabled=false）".into(),
            vad_unsupported: true,
        }
    }

    /// 判断错误是否表示 Worker 无法满足显式关闭 VAD 的请求。
    #[must_use]
    pub fn is_vad_unsupported(&self) -> bool {
        self.vad_unsupported
    }
}

impl fmt::Display for InferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for InferenceError {}

impl From<echo_ipc::IpcError> for InferenceError {
    fn from(err: echo_ipc::IpcError) -> Self {
        Self::new(err.to_string())
    }
}

/// 从 JSON 对象文件读取共享术语映射，供 CLI 与桌面推理设置复用。
pub fn load_glossary(path: &Path) -> Result<BTreeMap<String, String>, InferenceError> {
    let bytes = fs::read(path).map_err(|err| {
        InferenceError::new(format!("读取术语表失败（{}）：{err}", path.display()))
    })?;
    let glossary: BTreeMap<String, String> = serde_json::from_slice(&bytes).map_err(|err| {
        InferenceError::new(format!("解析术语表 JSON 失败（{}）：{err}", path.display()))
    })?;
    if glossary
        .iter()
        .any(|(source, target)| source.trim().is_empty() || target.trim().is_empty())
    {
        return Err(InferenceError::new("术语表不能包含空原文或空译文"));
    }
    Ok(glossary)
}

/// ASR 语言提示；`Auto` 让 Whisper 自动检测语言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceLanguage {
    Auto,
    Code(String),
}

impl SourceLanguage {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::Code(code) => code,
        }
    }
}

/// ASR Sidecar 启动选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrWorkerConfig {
    pub binary: Option<PathBuf>,
    pub model: PathBuf,
    pub vad_model: Option<PathBuf>,
    pub vad_enabled: bool,
    pub source_language: SourceLanguage,
    pub cpu: bool,
}

/// LLM Sidecar 启动选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmWorkerConfig {
    pub binary: Option<PathBuf>,
    pub model: PathBuf,
    pub gpu_layers: Option<u32>,
}

/// 一组可重用的 ASR 与翻译工作进程配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    pub asr: AsrWorkerConfig,
    pub llm: LlmWorkerConfig,
}

/// Sidecar 工厂：集中解析可执行文件和模型路径，避免桌面及 CLI 重复拼接规则。
#[derive(Debug, Clone)]
pub struct WorkerFactory {
    config: WorkerConfig,
}

impl WorkerFactory {
    /// 使用已解析的配置创建工厂。
    #[must_use]
    pub const fn new(config: WorkerConfig) -> Self {
        Self { config }
    }

    /// 根据环境变量、PATH 与本地模型缓存解析开发和桌面默认项。
    pub fn discover() -> Result<Self, InferenceError> {
        let models_dir = models_dir()
            .ok_or_else(|| InferenceError::new("无法确定默认模型目录，请显式配置模型路径"))?;
        static HARDWARE_PROFILE: std::sync::OnceLock<echo_models::HardwareProfile> =
            std::sync::OnceLock::new();
        let profile = HARDWARE_PROFILE.get_or_init(echo_models::detect_hardware_profile);
        let recommendation = echo_models::recommend_models(profile);
        let lightweight_asr = echo_models::find_model("whisper-small-q5_1")
            .ok_or_else(|| InferenceError::new("内置清单缺少轻量 ASR 模型"))?;
        let lightweight_llm = echo_models::find_model("hy-mt2-1.8b-q4_k_m")
            .ok_or_else(|| InferenceError::new("内置清单缺少轻量翻译模型"))?;
        let asr_default = preferred_cached_path(
            &recommendation.asr,
            &lightweight_asr,
            &echo_models::builtin_asr_presets(),
            &models_dir,
        );
        let llm_default = preferred_cached_path(
            &recommendation.llm,
            &lightweight_llm,
            &echo_models::builtin_translation_presets(),
            &models_dir,
        );
        let asr_name = WorkerKind::Asr.binary_filename();
        let llm_name = WorkerKind::Llm.binary_filename();
        let sdk_dir = std::env::var_os("AOIDOS_SDK_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|root| root.join(".toolchain/sdk").join(sdk_target_name()))
            });
        let binary = |name: &str| resolve_binary(sdk_dir.as_deref(), name);
        let env_path = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let env_string = |name: &str| std::env::var(name).ok();
        let source_language = env_string("AOIDOS_ASR_SOURCE_LANGUAGE")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "auto".to_owned());
        let vad_enabled = match env_string("AOIDOS_ASR_VAD_MODE").as_deref() {
            None | Some("on") => true,
            Some("off") => false,
            Some(value) => {
                return Err(InferenceError::new(format!(
                    "AOIDOS_ASR_VAD_MODE 值无效：{value}（仅支持 on 或 off）"
                )));
            }
        };
        let gpu_layers = env_string("AOIDOS_LLM_GPU_LAYERS")
            .and_then(|value| value.parse::<u32>().ok())
            .or_else(|| {
                (recommendation.tier != echo_models::ModelTier::Lightweight).then_some(999)
            });
        Ok(Self::new(WorkerConfig {
            asr: AsrWorkerConfig {
                binary: env_path("AOIDOS_ASR_WORKER").or_else(|| binary(&asr_name)),
                model: env_path("AOIDOS_ASR_MODEL").unwrap_or(asr_default),
                vad_model: env_path("AOIDOS_VAD_MODEL"),
                vad_enabled,
                source_language: if source_language == "auto" {
                    SourceLanguage::Auto
                } else {
                    SourceLanguage::Code(source_language)
                },
                cpu: env_string("AOIDOS_ASR_CPU")
                    .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes")),
            },
            llm: LlmWorkerConfig {
                binary: env_path("AOIDOS_LLM_WORKER").or_else(|| binary(&llm_name)),
                model: env_path("AOIDOS_LLM_MODEL").unwrap_or(llm_default),
                gpu_layers,
            },
        }))
    }

    #[must_use]
    pub const fn config(&self) -> &WorkerConfig {
        &self.config
    }

    /// 启动 ASR Worker 并验证 JSON 握手声明 `inference: true`。
    pub fn spawn_asr(&self) -> Result<AsrSession, InferenceError> {
        self.spawn_asr_controlled(|_| true)
    }

    /// 在握手前登记进程句柄，允许宿主取消启动中的推理会话。
    pub fn spawn_asr_controlled(
        &self,
        register: impl FnOnce(&SidecarCancellation) -> bool,
    ) -> Result<AsrSession, InferenceError> {
        let config = &self.config.asr;
        require_model(&config.model, "ASR")?;
        if config.vad_enabled
            && let Some(path) = config.vad_model.as_deref()
        {
            require_model(path, "VAD")?;
        }
        let binary = config
            .binary
            .clone()
            .unwrap_or_else(|| PathBuf::from(WorkerKind::Asr.binary_filename()));
        let mut args = vec![
            OsString::from("--model"),
            config.model.as_os_str().to_owned(),
        ];
        if config.vad_enabled
            && let Some(path) = config.vad_model.as_deref()
        {
            args.push(OsString::from("--vad-model"));
            args.push(path.as_os_str().to_owned());
        }
        args.push(OsString::from("--source-language"));
        args.push(OsString::from(config.source_language.as_str()));
        if config.cpu {
            args.push(OsString::from("--cpu"));
        }
        let envs = [(
            OsString::from("AOIDOS_ASR_VAD_MODE"),
            OsString::from(if config.vad_enabled { "on" } else { "off" }),
        )];
        let mut client = SidecarClient::spawn_with_args_and_env(WorkerKind::Asr, &binary, &args, &envs)
            .map_err(|err| {
                InferenceError::new(format!(
                    "启动 ASR Worker 失败（{}）：{err}。请运行 `cargo xtask fetch-sdk --package asr-worker` 安装当前平台的 Worker，或通过 AOIDOS_ASR_WORKER 指定可执行文件。",
                    binary.display()
                ))
            })?;
        let cancel = client.cancellation_handle();
        if !register(&cancel) {
            return Err(InferenceError::new("ASR Sidecar 启动已取消"));
        }
        let backend = check_inference_hello(&mut client, "ASR", Some(config.vad_enabled))?;
        Ok(AsrSession {
            client,
            cancel,
            backend,
            last_reply: Instant::now(),
        })
    }

    /// 启动翻译 Worker 并验证 JSON 握手声明 `inference: true`。
    pub fn spawn_llm(&self) -> Result<LlmSession, InferenceError> {
        self.spawn_llm_controlled(|_| true)
    }

    /// 在握手前登记进程句柄，允许宿主取消启动中的推理会话。
    pub fn spawn_llm_controlled(
        &self,
        register: impl FnOnce(&SidecarCancellation) -> bool,
    ) -> Result<LlmSession, InferenceError> {
        let config = &self.config.llm;
        require_model(&config.model, "翻译")?;
        let binary = config
            .binary
            .clone()
            .unwrap_or_else(|| PathBuf::from(WorkerKind::Llm.binary_filename()));
        let mut args = vec![
            OsString::from("--model"),
            config.model.as_os_str().to_owned(),
        ];
        if let Some(layers) = config.gpu_layers {
            args.push(OsString::from("--gpu-layers"));
            args.push(OsString::from(layers.to_string()));
        }
        let plugin_env = echo_models::cuda_plugin_dir()
            .map(|directory| {
                vec![(
                    OsString::from("AOIDOS_GGML_PLUGIN_DIR"),
                    directory.into_os_string(),
                )]
            })
            .unwrap_or_default();
        let mut client =
            SidecarClient::spawn_with_args_and_env(WorkerKind::Llm, &binary, &args, &plugin_env)
                .map_err(|err| {
                    InferenceError::new(format!(
                        "启动翻译 Worker 失败（{}）：{err}。请运行 `cargo xtask fetch-sdk --package llm-worker` 安装当前平台的 Worker，或通过 AOIDOS_LLM_WORKER 指定可执行文件。",
                        binary.display()
                    ))
                })?;
        let cancel = client.cancellation_handle();
        if !register(&cancel) {
            return Err(InferenceError::new("LLM Sidecar 启动已取消"));
        }
        let backend = check_inference_hello(&mut client, "LLM", None)?;
        Ok(LlmSession {
            client,
            cancel,
            backend,
            last_reply: Instant::now(),
        })
    }
}

fn models_dir() -> Option<PathBuf> {
    std::env::var_os("AOIDOS_MODELS_DIR")
        .map(PathBuf::from)
        .or_else(echo_models::default_models_dir)
}

fn preferred_cached_path(
    preferred: &echo_models::ModelSpec,
    lightweight: &echo_models::ModelSpec,
    candidates: &[echo_models::ModelSpec],
    models_dir: &Path,
) -> PathBuf {
    let preferred_path = preferred.local_path(models_dir);
    if valid_cached_model(preferred, models_dir) {
        preferred_path
    } else {
        let lightweight_path = lightweight.local_path(models_dir);
        if valid_cached_model(lightweight, models_dir) {
            return lightweight_path;
        }
        candidates
            .iter()
            .find(|candidate| valid_cached_model(candidate, models_dir))
            .map(|candidate| candidate.local_path(models_dir))
            .unwrap_or(preferred_path)
    }
}

fn valid_cached_model(model: &echo_models::ModelSpec, models_dir: &Path) -> bool {
    std::fs::metadata(model.local_path(models_dir))
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == model.size_bytes)
}

fn resolve_binary(sdk_dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    if let Some(root) = sdk_dir {
        let worker_prefix = if name.contains("asr") {
            "aoidos-sdk-asr-worker-"
        } else {
            "aoidos-sdk-llm-worker-"
        };
        let target_dir = format!("{worker_prefix}{}", sdk_target_name());
        let target_candidate = root.join(target_dir).join("bin").join(name);
        if target_candidate.is_file() {
            return Some(target_candidate);
        }
        for candidate in [root.join("bin").join(name), root.join(name)] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // 只保存 PATH 名称，由 `Command` 在启动时按系统 PATH 解析。
    Some(PathBuf::from(name))
}

fn sdk_target_name() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return "linux-x64";
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return "macos-arm64";
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        return "win-x64";
    }
    #[allow(unreachable_code)]
    "unsupported"
}

/// 检查模型文件是否可用；受管目录中的内置模型还必须匹配清单大小。
/// 外部自定义路径保留原有行为，只要求它是普通文件。
#[must_use]
pub fn is_model_available(path: &Path) -> bool {
    let Some(models_dir) = std::env::var_os("AOIDOS_MODELS_DIR")
        .map(PathBuf::from)
        .or_else(echo_models::default_models_dir)
    else {
        return path.is_file();
    };
    is_model_available_in(path, Some(&models_dir))
}

fn is_model_available_in(path: &Path, models_dir: Option<&Path>) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let Some(models_dir) = models_dir else {
        return true;
    };
    let Ok(managed_dir) = models_dir.canonicalize() else {
        return true;
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let Ok(canonical_parent) = parent.canonicalize() else {
        return false;
    };
    if canonical_parent != managed_dir {
        return true;
    }
    let Some(file_name) = path.file_name().and_then(std::ffi::OsStr::to_str) else {
        return true;
    };
    let model = echo_models::builtin_asr_presets()
        .into_iter()
        .chain(echo_models::builtin_translation_presets())
        .find(|model| model.filename == file_name);
    model.is_none_or(|model| metadata.len() == model.size_bytes)
}

fn require_model(path: &Path, role: &str) -> Result<(), InferenceError> {
    if is_model_available(path) {
        Ok(())
    } else {
        Err(InferenceError::new(format!(
            "缺少或不完整的{role}模型文件：{}（请先运行 models download 或指定模型路径）",
            path.display()
        )))
    }
}

fn check_inference_hello(
    client: &mut SidecarClient,
    role: &str,
    expected_vad: Option<bool>,
) -> Result<Option<String>, InferenceError> {
    let response = client
        .hello()
        .map_err(|err| InferenceError::new(format!("{role} Sidecar 握手失败：{err}")))?;
    let value: serde_json::Value = serde_json::from_str(&response)
        .map_err(|err| InferenceError::new(format!("{role} Sidecar 握手 JSON 无效：{err}")))?;
    if value.get("abi_major").and_then(serde_json::Value::as_u64)
        != Some(u64::from(echo_ipc::IPC_ABI_MAJOR))
    {
        return Err(InferenceError::new(format!(
            "{role} Sidecar IPC ABI 不兼容"
        )));
    }
    if value.get("inference").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(InferenceError::new(format!(
            "{role} Sidecar 未声明 inference=true：{response}"
        )));
    }
    if let Some(expected) = expected_vad {
        let actual = match value.get("vad_enabled") {
            None => true,
            Some(value) => value.as_bool().ok_or_else(|| {
                InferenceError::new("ASR Sidecar 握手字段 vad_enabled 必须是布尔值")
            })?,
        };
        if actual != expected {
            return Err(if !expected {
                InferenceError::vad_unsupported()
            } else {
                InferenceError::new("ASR Worker 的 vad_enabled 与请求配置冲突")
            });
        }
    }
    check_heartbeat(client, role)?;
    Ok(value
        .get("backend")
        .and_then(serde_json::Value::as_str)
        .filter(|label| !label.is_empty())
        .map(str::to_owned))
}

fn check_heartbeat(client: &mut SidecarClient, role: &str) -> Result<(), InferenceError> {
    client
        .ping(b"aoidos-echo")
        .map(|_| ())
        .map_err(|err| InferenceError::new(format!("{role} Sidecar 心跳失败：{err}")))
}

/// Whisper 返回的单段时间轴，时间相对当前 PCM 块起点。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AsrSegment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

#[derive(Deserialize)]
struct AsrResponse {
    segments: Vec<AsrSegment>,
}

fn decode_asr_response(
    response: &str,
    sample_count: usize,
) -> Result<Vec<AsrSegment>, InferenceError> {
    let mut parsed: AsrResponse = serde_json::from_str(response)
        .map_err(|err| InferenceError::new(format!("ASR 响应 JSON 无效：{err}")))?;
    let original_count = parsed.segments.len();
    let duration_ms = (sample_count / 16) as i64;
    parsed.segments.retain_mut(|segment| {
        segment.start_ms = segment.start_ms.max(0);
        segment.end_ms = segment.end_ms.min(duration_ms);
        segment.end_ms > segment.start_ms && !segment.text.trim().is_empty()
    });
    if original_count > 0 && parsed.segments.is_empty() {
        return Err(InferenceError::new(
            "ASR 响应包含字幕段，但所有时间轴或文本均无效",
        ));
    }
    Ok(parsed.segments)
}

/// 可移动到桌面阻塞任务线程中的 ASR 会话。
pub struct AsrSession {
    client: SidecarClient,
    cancel: SidecarCancellation,
    backend: Option<String>,
    last_reply: Instant,
}

impl AsrSession {
    /// 返回当前 Sidecar 在 IPC 握手中报告的后端名称。
    #[must_use]
    pub fn backend(&self) -> Option<&str> {
        self.backend.as_deref()
    }

    /// 发起一次识别，返回相对输入块起点的时间戳。
    pub fn transcribe_chunk(&mut self, samples: &[f32]) -> Result<Vec<AsrSegment>, InferenceError> {
        if self.last_reply.elapsed() >= HEARTBEAT_INTERVAL {
            check_heartbeat(&mut self.client, "ASR")?;
        }
        let response = self
            .client
            .send_audio_pcm_16k(samples)
            .map_err(|err| InferenceError::new(format!("ASR PCM 请求失败：{err}")))?;
        self.last_reply = Instant::now();
        decode_asr_response(&response, samples.len())
    }

    /// 发起带全片偏移的识别，返回媒体时间轴上的绝对毫秒时间。
    pub fn transcribe_at(
        &mut self,
        start_ms: i64,
        samples: &[f32],
    ) -> Result<Vec<AsrSegment>, InferenceError> {
        let mut segments = self.transcribe_chunk(samples)?;
        for segment in &mut segments {
            segment.start_ms = segment.start_ms.saturating_add(start_ms);
            segment.end_ms = segment.end_ms.saturating_add(start_ms);
        }
        Ok(segments)
    }

    #[must_use]
    pub fn cancellation_handle(&self) -> &SidecarCancellation {
        &self.cancel
    }

    pub fn cancel(&self) -> Result<(), InferenceError> {
        self.cancel.cancel();
        Ok(())
    }

    pub fn shutdown(&mut self) -> Result<(), InferenceError> {
        self.client
            .shutdown()
            .map_err(|err| InferenceError::new(format!("关闭 ASR Sidecar 失败：{err}")))
    }
}

/// 单次翻译请求；术语表映射源术语至目标术语。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslationRequest {
    pub source_language: String,
    pub target_language: String,
    pub lines: Vec<String>,
    pub context: Vec<String>,
    pub glossary: BTreeMap<String, String>,
}

impl TranslationRequest {
    #[must_use]
    pub fn new(
        source_language: impl Into<String>,
        target_language: impl Into<String>,
        lines: Vec<String>,
    ) -> Self {
        Self {
            source_language: source_language.into(),
            target_language: target_language.into(),
            lines,
            context: Vec::new(),
            glossary: BTreeMap::new(),
        }
    }
}

#[derive(Deserialize)]
struct TranslationResponse {
    lines: Vec<String>,
}

/// 可移动到桌面阻塞任务线程中的 LLM 会话。
pub struct LlmSession {
    client: SidecarClient,
    cancel: SidecarCancellation,
    backend: Option<String>,
    last_reply: Instant,
}

impl LlmSession {
    /// 返回当前 Sidecar 在 IPC 握手中报告的后端名称。
    #[must_use]
    pub fn backend(&self) -> Option<&str> {
        self.backend.as_deref()
    }

    /// 批量翻译并保证响应行数与请求逐行对应；调用方可在漂移时逐句重试。
    pub fn translate_lines(
        &mut self,
        request: TranslationRequest,
    ) -> Result<Vec<String>, InferenceError> {
        self.translate_window(request)
    }

    /// 翻译一个滑动窗口；只有结果 JSON/行数异常时逐句重试，IPC/进程错误直接返回。
    pub fn translate_window(
        &mut self,
        request: TranslationRequest,
    ) -> Result<Vec<String>, InferenceError> {
        if request.lines.is_empty() {
            return Ok(Vec::new());
        }
        match self.translate_once(&request)? {
            Some(lines) if lines.len() == request.lines.len() => Ok(lines),
            _ => {
                let mut recovered = Vec::with_capacity(request.lines.len());
                for line in &request.lines {
                    let single = TranslationRequest {
                        source_language: request.source_language.clone(),
                        target_language: request.target_language.clone(),
                        lines: vec![line.clone()],
                        context: request.context.clone(),
                        glossary: request.glossary.clone(),
                    };
                    let result = self.translate_once(&single)?.ok_or_else(|| {
                        InferenceError::new("逐句翻译返回格式错误，无法恢复字幕行映射")
                    })?;
                    if result.len() != 1 {
                        return Err(InferenceError::new(format!(
                            "逐句翻译返回 {} 行，无法保持字幕时间轴对应",
                            result.len()
                        )));
                    }
                    let translated = result
                        .into_iter()
                        .next()
                        .ok_or_else(|| InferenceError::new("逐句翻译结果意外为空"))?;
                    recovered.push(translated);
                }
                Ok(recovered)
            }
        }
    }

    fn translate_once(
        &mut self,
        request: &TranslationRequest,
    ) -> Result<Option<Vec<String>>, InferenceError> {
        if self.last_reply.elapsed() >= HEARTBEAT_INTERVAL {
            check_heartbeat(&mut self.client, "LLM")?;
        }
        let payload = serde_json::to_vec(request)
            .map_err(|err| InferenceError::new(format!("编码批译请求失败：{err}")))?;
        let response = self
            .client
            .send_translate_batch(&payload)
            .map_err(|err| InferenceError::new(format!("批译请求失败：{err}")))?;
        self.last_reply = Instant::now();
        Ok(serde_json::from_str::<TranslationResponse>(&response)
            .ok()
            .map(|parsed| parsed.lines))
    }

    #[must_use]
    pub fn cancellation_handle(&self) -> &SidecarCancellation {
        &self.cancel
    }

    pub fn cancel(&self) -> Result<(), InferenceError> {
        self.cancel.cancel();
        Ok(())
    }

    pub fn shutdown(&mut self) -> Result<(), InferenceError> {
        self.client
            .shutdown()
            .map_err(|err| InferenceError::new(format!("关闭 LLM Sidecar 失败：{err}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asr_window_preserves_valid_cues_when_a_boundary_cue_collapses() -> Result<(), InferenceError>
    {
        let response = r#"{"segments":[{"start_ms":100,"end_ms":500,"text":"hello"},{"start_ms":1000,"end_ms":1001,"text":"tail"}]}"#;
        assert_eq!(
            decode_asr_response(response, 16_000)?,
            vec![AsrSegment {
                start_ms: 100,
                end_ms: 500,
                text: "hello".into(),
            }],
            "越过窗口尾部的字幕不可影响同批合法字幕"
        );
        Ok(())
    }

    #[test]
    fn rejects_nonempty_asr_response_when_every_segment_is_invalid() {
        let result = decode_asr_response(
            r#"{"segments":[{"start_ms":10,"end_ms":10,"text":"invalid"}]}"#,
            16_000,
        );
        assert!(result.is_err(), "全非法 ASR 响应必须暴露错误");
    }

    #[test]
    fn empty_asr_response_is_valid_silence() -> Result<(), InferenceError> {
        assert!(decode_asr_response(r#"{"segments":[]}"#, 16_000)?.is_empty());
        Ok(())
    }

    #[test]
    #[cfg(not(miri))]
    fn rejects_truncated_managed_model_but_accepts_custom_file() -> Result<(), InferenceError> {
        let directory =
            tempfile::tempdir().map_err(|error| InferenceError::new(error.to_string()))?;
        let model = echo_models::find_model("whisper-small-q5_1")
            .ok_or_else(|| InferenceError::new("测试模型缺失"))?;
        let managed_path = model.local_path(directory.path());
        std::fs::write(&managed_path, b"truncated")
            .map_err(|error| InferenceError::new(error.to_string()))?;
        assert!(
            !is_model_available_in(&managed_path, Some(directory.path())),
            "受管模型截断时不能通过可用性检查"
        );

        let custom_dir = directory.path().join("custom");
        std::fs::create_dir(&custom_dir).map_err(|error| InferenceError::new(error.to_string()))?;
        let custom_path = custom_dir.join(&model.filename);
        std::fs::write(&custom_path, b"custom payload")
            .map_err(|error| InferenceError::new(error.to_string()))?;
        assert!(
            is_model_available_in(&custom_path, Some(directory.path())),
            "自定义模型路径维持普通文件判定"
        );
        #[cfg(unix)]
        {
            std::fs::remove_file(&managed_path)
                .and_then(|()| std::os::unix::fs::symlink(&custom_path, &managed_path))
                .map_err(|error| InferenceError::new(error.to_string()))?;
            assert!(
                !is_model_available_in(&managed_path, Some(directory.path())),
                "受管模型通过符号链接指向外部文件时仍须校验大小"
            );
        }
        Ok(())
    }
}
