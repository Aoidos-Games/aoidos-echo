//! 桌面设置的独立持久化与模型下载管理。

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aoidos_platform::FileLock;
use echo_core::Locale;
use echo_models::{
    DownloadControl, DownloadProgress, ModelMirror, ModelSpec, builtin_asr_presets,
    builtin_translation_presets, default_models_dir, detect_hardware_profile,
    download_model_with_progress, find_model, recommend_models,
};

const MAX_SETTINGS_BYTES: u64 = 64 * 1024;
const DEFAULT_SOURCE_LANGUAGE: &str = "auto";
const DEFAULT_TARGET_LANGUAGE: &str = "zh";

// 两种 Worker 均支持的语言短码，名称按各语言本身书写。
pub(crate) const SUBTITLE_LANGUAGES: &[(&str, &str)] = &[
    ("zh", "中文"),
    ("en", "English"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("fr", "Français"),
];
pub(crate) const TRADITIONAL_CHINESE: (&str, &str) = ("zh-Hant", "繁體中文");

/// 用户界面、内置模型和字幕语言设置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppSettings {
    pub locale: Locale,
    pub auto_hide: bool,
    pub asr_model: Option<String>,
    pub llm_model: Option<String>,
    pub source_language: &'static str,
    pub target_language: &'static str,
    pub vad_enabled: bool,
}

/// 会话使用的设置与最近一次成功写入的设置。
pub(crate) struct SettingsState {
    pub current: AppSettings,
    saved: AppSettings,
}

impl SettingsState {
    pub fn load() -> Self {
        let saved = AppSettings::load();
        Self {
            current: saved.clone(),
            saved,
        }
    }

    /// 保存失败时保留当前会话的修改，后续保存时一起重试。
    pub fn update(&mut self, next: AppSettings) -> Result<(), String> {
        self.current = next;
        self.saved = self.current.save(&self.saved)?;
        self.current.clone_from(&self.saved);
        Ok(())
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            locale: Locale::En,
            auto_hide: true,
            asr_model: None,
            llm_model: None,
            source_language: DEFAULT_SOURCE_LANGUAGE,
            target_language: DEFAULT_TARGET_LANGUAGE,
            vad_enabled: true,
        }
    }
}

impl AppSettings {
    /// 配置不存在、损坏或版本未知时使用默认设置。
    fn load() -> Self {
        settings_path()
            .as_deref()
            .map_or_else(Self::default, Self::load_from)
    }

    /// 合并当前操作改动的字段，保留其他实例先前保存的设置。
    fn save(&self, previous: &Self) -> Result<Self, String> {
        let path = settings_path().ok_or_else(|| "无法确定设置目录".to_owned())?;
        self.save_changes_to(previous, &path)
    }

    fn save_changes_to(&self, previous: &Self, path: &Path) -> Result<Self, String> {
        let directory = settings_directory(path)?;
        std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let _lock =
            FileLock::acquire(&path.with_extension("lock"), Duration::ZERO).map_err(|error| {
                match error.kind() {
                    std::io::ErrorKind::TimedOut if error.raw_os_error().is_none() => {
                        "其他实例正在保存设置，请稍后重试".to_owned()
                    }
                    _ => error.to_string(),
                }
            })?;

        let mut merged = Self::load_from(path);
        if self.locale != previous.locale {
            merged.locale = self.locale;
        }
        if self.auto_hide != previous.auto_hide {
            merged.auto_hide = self.auto_hide;
        }
        if self.asr_model != previous.asr_model {
            merged.asr_model.clone_from(&self.asr_model);
        }
        if self.llm_model != previous.llm_model {
            merged.llm_model.clone_from(&self.llm_model);
        }
        if self.source_language != previous.source_language {
            merged.source_language = self.source_language;
        }
        if self.target_language != previous.target_language {
            merged.target_language = self.target_language;
        }
        if self.vad_enabled != previous.vad_enabled {
            merged.vad_enabled = self.vad_enabled;
        }
        merged.save_to(path)?;
        Ok(merged)
    }

    fn load_from(path: &Path) -> Self {
        let Some(value) = File::open(path).ok().and_then(|file| {
            let mut bytes = Vec::new();
            file.take(MAX_SETTINGS_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() as u64 > MAX_SETTINGS_BYTES {
                return None;
            }
            serde_json::from_slice::<serde_json::Value>(&bytes).ok()
        }) else {
            return Self::default();
        };
        let Some(object) = value.as_object() else {
            return Self::default();
        };
        if object
            .get("version")
            .is_some_and(|version| version.as_u64() != Some(1))
        {
            return Self::default();
        }
        let locale = object
            .get("locale")
            .and_then(|value| value.as_str())
            .map(Locale::from_tag)
            .unwrap_or_default();
        let auto_hide = object
            .get("auto_hide")
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        let model = |name: &str, asr: bool| {
            object
                .get(name)
                .and_then(|value| value.as_str())
                .filter(|id| model_by_role(id, asr).is_some())
                .map(str::to_owned)
        };
        Self {
            locale,
            auto_hide,
            asr_model: model("asr_model", true),
            llm_model: model("llm_model", false),
            source_language: object
                .get("source_language")
                .and_then(|value| value.as_str())
                .and_then(source_language)
                .unwrap_or(DEFAULT_SOURCE_LANGUAGE),
            target_language: object
                .get("target_language")
                .and_then(|value| value.as_str())
                .and_then(target_language)
                .unwrap_or(DEFAULT_TARGET_LANGUAGE),
            vad_enabled: object
                .get("vad_enabled")
                .and_then(|value| value.as_bool())
                .unwrap_or(true),
        }
    }

    fn save_to(&self, path: &Path) -> Result<(), String> {
        for (id, asr) in [
            (self.asr_model.as_deref(), true),
            (self.llm_model.as_deref(), false),
        ] {
            if id.is_some_and(|id| model_by_role(id, asr).is_none()) {
                return Err("设置中包含无效的模型 ID".into());
            }
        }
        if source_language(self.source_language).is_none()
            || target_language(self.target_language).is_none()
        {
            return Err("设置中包含无效的字幕语言".into());
        }
        let mut temporary = tempfile::NamedTempFile::new_in(settings_directory(path)?)
            .map_err(|error| error.to_string())?;
        let value = serde_json::json!({
            "version": 1,
            "locale": self.locale.tag(),
            "auto_hide": self.auto_hide,
            "asr_model": self.asr_model,
            "llm_model": self.llm_model,
            "source_language": self.source_language,
            "target_language": self.target_language,
            "vad_enabled": self.vad_enabled,
        });
        serde_json::to_writer(&mut temporary, &value).map_err(|error| error.to_string())?;
        temporary.flush().map_err(|error| error.to_string())?;
        temporary.persist(path).map_err(|error| error.to_string())?;
        Ok(())
    }

    /// 返回当前有效模型路径；自动档使用推理工厂的推荐路径以跟踪模型安装变化。
    pub fn model_paths(&self, hardware_pending: bool) -> (Option<PathBuf>, Option<PathBuf>) {
        model_paths_with_fallback(
            self,
            models_dir().as_deref(),
            std::env::var_os("AOIDOS_ASR_MODEL").map(PathBuf::from),
            std::env::var_os("AOIDOS_LLM_MODEL").map(PathBuf::from),
            || {
                if hardware_pending {
                    return None;
                }
                let factory = echo_inference::WorkerFactory::discover().ok()?;
                Some((
                    factory.config().asr.model.clone(),
                    factory.config().llm.model.clone(),
                ))
            },
        )
    }
}

fn model_paths_with_fallback(
    settings: &AppSettings,
    directory: Option<&Path>,
    asr_environment: Option<PathBuf>,
    llm_environment: Option<PathBuf>,
    discover: impl FnOnce() -> Option<(PathBuf, PathBuf)>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let selected = |id: Option<&str>, asr: bool| {
        id.and_then(|id| model_by_role(id, asr)).and_then(|model| {
            let path = model.local_path(directory?);
            installed(&model, &path).then_some(path)
        })
    };
    let asr = asr_environment.or_else(|| selected(settings.asr_model.as_deref(), true));
    let llm = llm_environment.or_else(|| selected(settings.llm_model.as_deref(), false));
    if asr.is_some() && llm.is_some() {
        return (asr, llm);
    }
    let Some((recommended_asr, recommended_llm)) = discover() else {
        return (asr, llm);
    };
    (asr.or(Some(recommended_asr)), llm.or(Some(recommended_llm)))
}

fn shared_language(code: &str) -> Option<&'static str> {
    SUBTITLE_LANGUAGES
        .iter()
        .find_map(|&(language, _)| (language == code).then_some(language))
}

fn source_language(code: &str) -> Option<&'static str> {
    if code == DEFAULT_SOURCE_LANGUAGE {
        return Some(DEFAULT_SOURCE_LANGUAGE);
    }
    shared_language(code)
}

fn target_language(code: &str) -> Option<&'static str> {
    if code == TRADITIONAL_CHINESE.0 {
        return Some(TRADITIONAL_CHINESE.0);
    }
    shared_language(code)
}

fn settings_directory(path: &Path) -> Result<&Path, String> {
    path.parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .ok_or_else(|| "设置路径缺少目录".to_owned())
}

fn settings_path() -> Option<PathBuf> {
    aoidos_platform::dirs::config_dir("aoidos-echo").map(|dir| dir.join("settings.json"))
}

fn models_dir() -> Option<PathBuf> {
    std::env::var_os("AOIDOS_MODELS_DIR")
        .map(PathBuf::from)
        .or_else(default_models_dir)
}

fn model_by_role(id: &str, asr: bool) -> Option<ModelSpec> {
    find_model(id).filter(|model| model.id.starts_with("whisper-") == asr)
}

fn installed(model: &ModelSpec, path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && metadata.len() == model.size_bytes && model.has_download_metadata()
    })
}

/// 设置页所需的模型状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelEntry {
    pub id: String,
    pub title: String,
    pub details: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub selected: bool,
    pub downloading: bool,
    pub available: bool,
    pub asr: bool,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_second: u64,
    pub paused: bool,
}

/// 每次只启动一个可续传且完成后校验的后台下载。
pub(crate) struct ModelManager {
    directory: Option<PathBuf>,
    hardware: fn() -> echo_models::HardwareProfile,
    probe: Option<std::thread::JoinHandle<echo_models::HardwareProfile>>,
    active: Option<ActiveDownload>,
    mirror: Arc<Mutex<ModelMirror>>,
    mirror_index: i32,
    custom_mirror: String,
    cuda_active: Option<Receiver<Result<String, String>>>,
}

struct ActiveDownload {
    id: String,
    receiver: Receiver<Result<String, String>>,
    control: DownloadControl,
    progress: Arc<Mutex<TrackedProgress>>,
    paused: bool,
}

struct TrackedProgress {
    current: DownloadProgress,
    sample_bytes: u64,
    sample_time: Instant,
    speed_bytes_per_second: u64,
}

/// 真实窗口测试只检验控件与消息，不加载用户设置、不扫描模型目录或运行硬件探测。
#[cfg(all(test, feature = "gpu-rendering"))]
pub(crate) fn window_test_state() -> (SettingsState, ModelManager) {
    let settings = SettingsState {
        current: AppSettings::default(),
        saved: AppSettings::default(),
    };
    let models = ModelManager {
        directory: None,
        hardware: || echo_models::HardwareProfile {
            vram_mb: 0,
            system_ram_mb: 8192,
            has_vulkan: false,
            has_metal: false,
            has_cuda: false,
        },
        ..ModelManager::new()
    };
    (settings, models)
}

impl ModelManager {
    pub fn new() -> Self {
        Self {
            directory: models_dir(),
            hardware: detect_hardware_profile,
            probe: None,
            active: None,
            mirror: Arc::new(Mutex::new(ModelMirror::HuggingFace)),
            mirror_index: 0,
            custom_mirror: String::new(),
            cuda_active: None,
        }
    }

    pub fn start_probe(&mut self) {
        self.probe = echo_models::start_hardware_detection()
            .inspect_err(|error| eprintln!("无法启动硬件探测，保留轻量推荐：{error}"))
            .ok();
    }

    pub fn probe_pending(&self) -> bool {
        self.probe.is_some()
    }

    // 设置页可在探测完成前打开。仅在首次就绪时通知界面刷新。
    pub fn poll_probe(&mut self) -> bool {
        self.probe.take_if(|handle| handle.is_finished()).is_some()
    }

    pub fn rows(&self, settings: &AppSettings) -> Vec<ModelEntry> {
        builtin_asr_presets()
            .into_iter()
            .map(|spec| (spec, true))
            .chain(
                builtin_translation_presets()
                    .into_iter()
                    .map(|spec| (spec, false)),
            )
            .map(|(spec, asr)| {
                let selected = if asr {
                    settings.asr_model.as_deref()
                } else {
                    settings.llm_model.as_deref()
                } == Some(spec.id.as_str());
                let present = self
                    .directory
                    .as_deref()
                    .is_some_and(|directory| installed(&spec, &spec.local_path(directory)));
                ModelEntry {
                    title: spec.id.clone(),
                    details: spec.license_note.clone(),
                    size_bytes: spec.size_bytes,
                    installed: present,
                    selected,
                    downloading: self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.id == spec.id),
                    available: spec.has_download_metadata(),
                    asr,
                    id: spec.id.clone(),
                    received_bytes: self
                        .active
                        .as_ref()
                        .filter(|active| active.id == spec.id)
                        .and_then(|active| active.progress.lock().ok().map(|p| p.current.received))
                        .unwrap_or_default(),
                    total_bytes: spec.size_bytes,
                    speed_bytes_per_second: self
                        .active
                        .as_ref()
                        .filter(|active| active.id == spec.id)
                        .filter(|active| !active.paused)
                        .and_then(|active| {
                            active
                                .progress
                                .lock()
                                .ok()
                                .map(|p| p.speed_bytes_per_second)
                        })
                        .unwrap_or_default(),
                    paused: self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.id == spec.id && active.paused),
                }
            })
            .collect()
    }

    pub fn start_download(&mut self, id: &str) -> Result<(), String> {
        if self.active.is_some() {
            return Err("已有模型正在下载".into());
        }
        let spec = find_model(id).ok_or_else(|| "未知模型".to_owned())?;
        if !spec.has_download_metadata() {
            return Err("模型缺少可验证的下载信息".into());
        }
        let directory = self
            .directory
            .clone()
            .ok_or_else(|| "无法确定模型目录".to_owned())?;
        let id = spec.id.clone();
        let task_mirror = Arc::clone(&self.mirror);
        let control = DownloadControl::default();
        let task_control = control.clone();
        let progress = Arc::new(Mutex::new(TrackedProgress {
            current: DownloadProgress {
                received: 0,
                total: spec.size_bytes,
            },
            sample_bytes: 0,
            sample_time: Instant::now(),
            speed_bytes_per_second: 0,
        }));
        let task_progress = Arc::clone(&progress);
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("echo-model-download".into())
            .spawn(move || {
                let local_path = spec.local_path(&directory);
                let result = loop {
                    let mirror = match task_mirror.lock() {
                        Ok(mirror) => mirror.clone(),
                        Err(_) => break Err("模型镜像配置锁异常".into()),
                    };
                    let outcome = download_model_with_progress(
                        &spec,
                        &mirror,
                        &directory,
                        &task_control,
                        |next| {
                            if let Ok(mut state) = task_progress.lock() {
                                let elapsed = state.sample_time.elapsed();
                                if elapsed >= Duration::from_millis(400) {
                                    state.speed_bytes_per_second = next
                                        .received
                                        .saturating_sub(state.sample_bytes)
                                        .saturating_mul(1000)
                                        / elapsed.as_millis().max(1) as u64;
                                    state.sample_bytes = next.received;
                                    state.sample_time = Instant::now();
                                }
                                state.current = next;
                            }
                        },
                    );
                    match outcome {
                        Err(echo_models::DownloadError::Paused { .. }) => {
                            while task_control.is_paused() {
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        }
                        Ok(_) => break Ok(spec.id),
                        Err(error) => break Err(format!("{}: {error}", local_path.display())),
                    }
                };
                let _ = sender.send(result);
            })
            .map_err(|error| format!("无法启动模型下载：{error}"))?;
        self.active = Some(ActiveDownload {
            id,
            receiver,
            control,
            progress,
            paused: false,
        });
        Ok(())
    }

    pub fn set_mirror(&mut self, mirror: ModelMirror) {
        if let Ok(mut current) = self.mirror.lock() {
            *current = mirror;
        }
    }
    pub fn set_mirror_selection(&mut self, index: i32, custom: &str) -> Result<(), String> {
        let mirror = match index {
            0 => ModelMirror::HuggingFace,
            1 => ModelMirror::HfMirror,
            2 => ModelMirror::ModelScope,
            3 if custom.contains("{filename}") => {
                ModelMirror::validate_custom_url_template(custom)?;
                ModelMirror::CustomUrlTemplate(custom.to_owned())
            }
            3 => {
                ModelMirror::validate_custom_base_url(custom)?;
                ModelMirror::CustomBaseUrl(custom.to_owned())
            }
            _ => return Err("未知模型镜像源".into()),
        };
        self.set_mirror(mirror);
        self.mirror_index = index;
        if index == 3 {
            self.custom_mirror = custom.to_owned();
        }
        Ok(())
    }
    pub fn mirror_selection(&self) -> (i32, String) {
        (self.mirror_index, self.custom_mirror.clone())
    }
    pub fn mirror_configured(&self, index: i32, custom: &str) -> bool {
        self.mirror_index == index && (index != 3 || self.custom_mirror == custom)
    }

    pub fn download_active(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|download| !download.paused)
    }

    pub fn pause(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.paused = true;
            active.control.pause();
            if let Ok(mut progress) = active.progress.lock() {
                progress.sample_bytes = progress.current.received;
                progress.sample_time = Instant::now();
                progress.speed_bytes_per_second = 0;
            }
        }
    }
    pub fn resume(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.paused = false;
            active.control.resume();
            if let Ok(mut progress) = active.progress.lock() {
                progress.sample_bytes = progress.current.received;
                progress.sample_time = Instant::now();
                progress.speed_bytes_per_second = 0;
            }
        }
    }
    pub fn center_summary(
        &self,
        locale: Locale,
    ) -> Option<super::model_center::ModelCenterSummary> {
        if self.probe_pending() {
            return None;
        }
        let profile = (self.hardware)();
        let recommendation = recommend_models(&profile);
        Some(super::model_center::ModelCenterSummary::from_profile(
            profile,
            echo_models::detected_vulkan_device_name(),
            &recommendation,
            self.cache_bytes().unwrap_or_default(),
            self.directory
                .as_deref()
                .and_then(|directory| echo_models::partial_download_bytes(directory).ok())
                .unwrap_or_default(),
            locale,
        ))
    }
    pub fn cache_bytes(&self) -> Result<u64, String> {
        self.directory
            .as_deref()
            .map(echo_models::model_cache_bytes)
            .transpose()
            .map(|v| v.unwrap_or_default())
            .map_err(|e| e.to_string())
    }
    pub fn clean_partials(&self) -> Result<u64, String> {
        if self.active.is_some() {
            return Err("模型下载进行中，暂时无法清理缓存".into());
        }
        self.directory
            .as_deref()
            .map(echo_models::clean_partial_downloads)
            .transpose()
            .map(|v| v.unwrap_or_default())
            .map_err(|e| e.to_string())
    }

    pub fn start_cuda_install(&mut self) -> Result<(), String> {
        if self.cuda_active.is_some() {
            return Err("CUDA 插件安装已在进行".into());
        }
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("echo-cuda-plugin-install".into())
            .spawn(move || {
                let result =
                    echo_models::install_cuda_plugin().map(|path| path.display().to_string());
                let _ = sender.send(result);
            })
            .map_err(|error| format!("无法启动 CUDA 插件安装：{error}"))?;
        self.cuda_active = Some(receiver);
        Ok(())
    }

    pub fn poll(&mut self) -> Option<Result<String, String>> {
        if let Some(active) = self.active.as_ref() {
            match active.receiver.try_recv() {
                Ok(result) => {
                    self.active = None;
                    return Some(result);
                }
                Err(TryRecvError::Disconnected) => {
                    self.active = None;
                    return Some(Err("模型下载线程异常退出".into()));
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let receiver = self.cuda_active.as_ref()?;
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("CUDA 插件安装线程异常退出".into()),
        };
        self.cuda_active = None;
        Some(result)
    }

    pub fn select(&self, settings: &mut AppSettings, id: &str) -> Result<(), String> {
        let spec = find_model(id).ok_or_else(|| "未知模型".to_owned())?;
        let directory = self
            .directory
            .as_deref()
            .ok_or_else(|| "无法确定模型目录".to_owned())?;
        if !installed(&spec, &spec.local_path(directory)) {
            return Err("模型尚未安装或文件长度不匹配".into());
        }
        if spec.id.starts_with("whisper-") {
            settings.asr_model = Some(spec.id);
        } else {
            settings.llm_model = Some(spec.id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_paths_skip_discovery_when_environment_resolves_both_roles() {
        let settings = AppSettings::default();
        let asr_environment_path = PathBuf::from("custom/asr.gguf");
        let llm_environment_path = PathBuf::from("custom/llm.gguf");
        let mut discoveries = 0;
        let paths = model_paths_with_fallback(
            &settings,
            None,
            Some(asr_environment_path.clone()),
            Some(llm_environment_path.clone()),
            || {
                discoveries += 1;
                None
            },
        );
        assert_eq!(
            paths,
            (Some(asr_environment_path), Some(llm_environment_path))
        );
        assert_eq!(discoveries, 0, "两种角色均已决定时不应发现 Worker");
    }

    #[test]
    fn model_paths_discover_once_for_unresolved_recommendations() {
        let settings = AppSettings::default();
        let recommended = (
            PathBuf::from("recommended/asr.gguf"),
            PathBuf::from("recommended/llm.gguf"),
        );
        let mut discoveries = 0;
        let paths = model_paths_with_fallback(&settings, None, None, None, || {
            discoveries += 1;
            Some(recommended.clone())
        });
        assert_eq!(paths, (Some(recommended.0), Some(recommended.1)));
        assert_eq!(discoveries, 1);
    }

    #[test]
    fn model_paths_keep_explicit_environment_path_when_discovery_fails() {
        let settings = AppSettings::default();
        let environment_path = PathBuf::from("custom/asr.gguf");
        let paths = model_paths_with_fallback(
            &settings,
            None,
            Some(environment_path.clone()),
            None,
            || None,
        );
        assert_eq!(paths, (Some(environment_path), None));
    }

    #[test]
    fn settings_round_trip_and_old_or_damaged_data_use_defaults() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path().join("settings.json");
        let settings = AppSettings {
            locale: Locale::ZhHant,
            auto_hide: false,
            asr_model: Some("whisper-small-q5_1".into()),
            llm_model: Some("hy-mt2-1.8b-q4_k_m".into()),
            source_language: "ja",
            target_language: TRADITIONAL_CHINESE.0,
            vad_enabled: false,
        };
        settings.save_to(&path)?;
        assert_eq!(AppSettings::load_from(&path), settings);
        let changed = AppSettings {
            locale: Locale::ZhHans,
            ..settings
        };
        changed.save_to(&path)?;
        assert_eq!(AppSettings::load_from(&path), changed);
        std::fs::write(&path, "{broken").map_err(|error| error.to_string())?;
        assert_eq!(AppSettings::load_from(&path), AppSettings::default());
        std::fs::write(&path, r#"{"version":2,"auto_hide":false}"#)
            .map_err(|error| error.to_string())?;
        assert_eq!(AppSettings::load_from(&path), AppSettings::default());
        std::fs::write(
            &path,
            r#"{"locale":"zh-Hans","asr_model":"hy-mt2-1.8b-q4_k_m"}"#,
        )
        .map_err(|error| error.to_string())?;
        let old = AppSettings::load_from(&path);
        assert_eq!(old.locale, Locale::ZhHans);
        assert!(old.auto_hide);
        assert_eq!(old.asr_model, None);
        assert_eq!(old.source_language, "auto");
        assert_eq!(old.target_language, "zh");
        assert!(old.vad_enabled, "旧配置缺少 VAD 项时默认为开启");
        std::fs::write(
            &path,
            r#"{"version":1,"locale":"zh-Hans","source_language":"zh-Hant","target_language":"auto"}"#,
        )
        .map_err(|error| error.to_string())?;
        let invalid_languages = AppSettings::load_from(&path);
        assert_eq!(invalid_languages.locale, Locale::ZhHans);
        assert_eq!(invalid_languages.source_language, "auto");
        assert_eq!(invalid_languages.target_language, "zh");
        std::fs::write(&path, vec![b' '; MAX_SETTINGS_BYTES as usize + 1])
            .map_err(|error| error.to_string())?;
        assert_eq!(AppSettings::load_from(&path), AppSettings::default());
        Ok(())
    }

    #[test]
    fn changes_from_stale_instances_merge_without_losing_fields() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path().join("settings.json");
        let previous = AppSettings::default();
        let locale = AppSettings {
            locale: Locale::ZhHant,
            source_language: "ja",
            ..previous.clone()
        };
        locale.save_changes_to(&previous, &path)?;
        let playback = AppSettings {
            auto_hide: false,
            target_language: "en",
            vad_enabled: false,
            ..previous.clone()
        };
        let lock = FileLock::acquire(&path.with_extension("lock"), Duration::ZERO)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            playback.save_changes_to(&previous, &path),
            Err("其他实例正在保存设置，请稍后重试".to_owned())
        );
        assert_eq!(AppSettings::load_from(&path), locale);
        drop(lock);
        let saved = playback.save_changes_to(&previous, &path)?;
        assert_eq!(saved.locale, Locale::ZhHant, "保留其他实例保存的语言");
        assert_eq!(saved.source_language, "ja", "保留其他实例保存的声源语言");
        assert_eq!(saved.target_language, "en", "保存当前实例的译文目标语言");
        assert!(!saved.auto_hide, "保存当前实例的播控偏好");
        assert!(!saved.vad_enabled, "保存当前实例的 VAD 偏好");
        assert_eq!(AppSettings::load_from(&path), saved);
        Ok(())
    }

    #[test]
    fn hardware_probe_does_not_block_the_summary_and_refreshes_once() -> Result<(), String> {
        let mut manager = ModelManager {
            directory: None,
            hardware: || echo_models::HardwareProfile {
                vram_mb: 16_304,
                system_ram_mb: 0,
                has_vulkan: true,
                has_metal: false,
                has_cuda: false,
            },
            ..ModelManager::new()
        };
        let (send, recv) = std::sync::mpsc::channel();
        let hardware = manager.hardware;
        manager.probe = Some(std::thread::spawn(move || {
            let _ = recv.recv();
            hardware()
        }));
        assert!(!manager.poll_probe(), "等待中不应提前完成");
        assert_eq!(manager.center_summary(Locale::ZhHans), None);
        send.send(()).map_err(|error| error.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.poll_probe() {
            if Instant::now() >= deadline {
                return Err("显卡探测未完成".into());
            }
            std::thread::yield_now();
        }
        let summary = manager
            .center_summary(Locale::ZhHans)
            .ok_or("未得到显卡摘要")?;
        assert_eq!(summary.hardware, "专用显存 15.9 GiB");
        assert!(summary.backend.contains("Vulkan"), "{}", summary.backend);
        assert_eq!(summary.recommendation_tier, "高质量推荐");
        assert!(!manager.poll_probe(), "就绪只应通知一次");
        Ok(())
    }

    #[test]
    fn failed_download_releases_slot_and_preserves_existing_file() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let mut manager = ModelManager {
            directory: Some(directory.path().to_path_buf()),
            ..ModelManager::new()
        };
        let spec = find_model("whisper-small-q5_1").ok_or_else(|| "缺少模型清单".to_owned())?;
        let path = spec.local_path(directory.path());
        std::fs::write(&path, b"wrong size").map_err(|error| error.to_string())?;
        for _ in 0..2 {
            manager.start_download(&spec.id)?;
            let Err(busy) = manager.start_download(&spec.id) else {
                return Err("下载结果处理前应拒绝第二个任务".into());
            };
            assert_eq!(busy, "已有模型正在下载");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let result = loop {
                if let Some(result) = manager.poll() {
                    break result;
                }
                assert!(std::time::Instant::now() < deadline, "模型下载线程未返回");
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            let Err(error) = result else {
                return Err("同名损坏文件应拒绝覆盖".into());
            };
            assert!(error.contains("模型长度不匹配"), "{error}");
            assert_eq!(
                std::fs::read(&path).map_err(|error| error.to_string())?,
                b"wrong size"
            );
        }
        Ok(())
    }

    #[test]
    fn selection_requires_an_installed_model_and_respects_category() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let manager = ModelManager {
            directory: Some(directory.path().to_path_buf()),
            ..ModelManager::new()
        };
        let mut settings = AppSettings::default();
        let spec = find_model("whisper-small-q5_1").ok_or_else(|| "缺少模型清单".to_owned())?;
        assert!(manager.select(&mut settings, &spec.id).is_err());
        assert_eq!(settings.asr_model, None);
        let file =
            File::create(spec.local_path(directory.path())).map_err(|error| error.to_string())?;
        file.set_len(spec.size_bytes)
            .map_err(|error| error.to_string())?;
        manager.select(&mut settings, &spec.id)?;
        assert_eq!(settings.asr_model.as_deref(), Some(spec.id.as_str()));
        assert_eq!(settings.llm_model, None);
        let row = manager
            .rows(&settings)
            .into_iter()
            .find(|row| row.id == spec.id)
            .ok_or_else(|| "缺少模型行".to_owned())?;
        assert!(row.installed && row.selected && row.asr);
        assert!(manager.select(&mut settings, "unknown").is_err());
        Ok(())
    }
}
