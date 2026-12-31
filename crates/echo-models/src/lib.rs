//! `echo-models`：L2 模型管理、模型清单与下载、显存分级推荐、原子无覆盖落盘、
//! 滑动窗口批译与外挂 `.srt` 离线翻译适配层。
//!
//! 遵守 L2 隔离：仅依赖 `echo-core` 与 `aoidos-platform`（启用 `file-publication`）。

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aoidos_platform::{FileLock, dirs, file_publication, normalize_line_endings};
use echo_core::{Glossary, SubtitleSegment, resolve_non_overwriting_srt_path};

mod download;
mod hardware;

pub use download::{
    DownloadControl, DownloadError, DownloadProgress, download_model, download_model_with_progress,
};
pub use hardware::{
    detect_hardware_profile, detected_vulkan_device_name, start_hardware_detection,
};

/// 返回当前宿主平台上 `aoidos-echo` 的默认本地模型缓存目录。
#[must_use]
pub fn default_models_dir() -> Option<PathBuf> {
    dirs::cache_dir("aoidos-echo").map(|root| root.join("models"))
}

/// 返回模型缓存当前占用的普通文件字节数；符号链接和子目录不会跟随统计。
pub fn model_cache_bytes(directory: &Path) -> io::Result<u64> {
    fn walk(path: &Path, total: &mut u64) -> io::Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.is_file() {
                *total = total.saturating_add(metadata.len());
            } else if metadata.is_dir() {
                walk(&entry.path(), total)?;
            }
        }
        Ok(())
    }
    if !directory.exists() {
        return Ok(0);
    }
    let mut total = 0;
    walk(directory, &mut total)?;
    Ok(total)
}

/// 返回模型缓存中未完成下载文件的占用字节数。
pub fn partial_download_bytes(directory: &Path) -> io::Result<u64> {
    let staging = directory.join(".downloads");
    let entries = match fs::read_dir(staging) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut total = 0_u64;
    for entry in entries {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "part")
        {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
}

/// 删除 `.downloads` 中未被其他下载持锁的暂存文件，返回释放的字节数。
pub fn clean_partial_downloads(directory: &Path) -> io::Result<u64> {
    let staging = directory.join(".downloads");
    let entries = match fs::read_dir(&staging) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut freed = 0_u64;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "part")
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let Some(_lock) = try_model_download_lock(&path.with_extension("lock"))? else {
            continue;
        };
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                fs::remove_file(&path)?;
                freed = freed.saturating_add(metadata.len());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(freed)
}

fn try_model_download_lock(path: &Path) -> io::Result<Option<FileLock>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "模型下载锁须为普通文件",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // 零等待只尝试一次，锁竞争沿用下载任务的 Busy 语义。
    match FileLock::acquire(path, std::time::Duration::ZERO) {
        Ok(lock) => Ok(Some(lock)),
        Err(error) if error.kind() == io::ErrorKind::TimedOut && error.raw_os_error().is_none() => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// 返回已安装的 CUDA 动态后端目录；优先使用用户显式配置。
#[must_use]
pub fn cuda_plugin_dir() -> Option<PathBuf> {
    let configured = std::env::var_os("AOIDOS_GGML_PLUGIN_DIR").map(PathBuf::from);
    configured
        .filter(|path| {
            path.join("ggml-cuda").exists()
                || path.join("libggml-cuda.so").exists()
                || path.join("ggml-cuda.dll").exists()
        })
        .or_else(|| {
            let version = sdk_lock_version()?;
            let root =
                dirs::cache_dir("aoidos-echo")?.join(format!("plugins/ggml-cuda/{version}/lib"));
            root.is_dir().then_some(root)
        })
}

fn sdk_lock_version() -> Option<String> {
    include_str!("../../../sdk-lock.toml")
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("sdk_version = "))
        .map(|version| version.trim_matches('"').to_owned())
}

/// 下载、校验并安装 sdk-lock.toml 锁定的 Linux CUDA 动态后端包。
///
/// # Errors
/// 当前平台无锁定 CUDA 产物、网络传输、SHA-256 校验或归档展开失败时返回错误。
pub fn install_cuda_plugin() -> Result<PathBuf, String> {
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    return Err("当前平台没有锁定的 CUDA 插件包（仅 Linux x86_64 可用）".into());
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        install_cuda_plugin_linux()
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn install_cuda_plugin_linux() -> Result<PathBuf, String> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    // 版本与归档摘要来自仓库锁文件，下载内容必须通过摘要校验后才解压。
    let lock = include_str!("../../../sdk-lock.toml");
    let mut version = sdk_lock_version();
    let mut in_cuda_section = false;
    let mut filename = None;
    let mut expected_digest = None;
    for line in lock.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_cuda_section = section == "ggml-cuda.linux-x64";
            continue;
        }
        if let Some(value) = line.strip_prefix("sdk_version = ") {
            version = Some(value.trim_matches('"').to_owned());
        } else if in_cuda_section && line.starts_with("filename = ") {
            filename = Some(line[11..].trim().trim_matches('"').to_owned());
        } else if in_cuda_section && line.starts_with("sha256 = ") {
            expected_digest = Some(line[9..].trim().trim_matches('"').to_owned());
        }
    }
    let version = version.ok_or("sdk-lock.toml 缺少 SDK 版本")?;
    let filename = filename.ok_or("sdk-lock.toml 缺少 Linux CUDA 包名")?;
    let expected_digest = expected_digest.ok_or("sdk-lock.toml 缺少 Linux CUDA 摘要")?;
    let cache = dirs::cache_dir("aoidos-echo").ok_or("无法确定模型缓存目录")?;
    let plugins = cache.join("plugins/ggml-cuda");
    let target = plugins.join(format!("{version}/lib"));
    if target.join("libggml-cuda.so").is_file() {
        return Ok(target);
    }
    fs::create_dir_all(&plugins).map_err(|error| error.to_string())?;
    let _install_lock = try_model_download_lock(&plugins.join(".install.lock"))
        .map_err(|error| error.to_string())?
        .ok_or("CUDA 插件安装已在进行")?;
    if target.join("libggml-cuda.so").is_file() {
        return Ok(target);
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let staging = plugins.join(format!(".install-{}-{nonce}", std::process::id()));
    fs::create_dir(&staging).map_err(|error| error.to_string())?;
    let archive = staging.join(&filename);
    let url = format!(
        "https://github.com/Aoidos-Games/aoidos-sdk/releases/download/v{version}/{filename}"
    );
    let status = Command::new("curl")
        .args([
            "--disable",
            "--fail",
            "--location",
            "--proto",
            "=https",
            "--retry",
            "3",
            "--retry-all-errors",
            "--output",
        ])
        .arg(&archive)
        .arg(url)
        .status()
        .map_err(|error| format!("无法运行系统 curl：{error}"))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("CUDA 插件下载失败：{status}"));
    }
    let mut file = fs::File::open(&archive).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let actual = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if !actual.eq_ignore_ascii_case(&expected_digest) {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!(
            "CUDA 插件 SHA-256 不匹配：期望 {expected_digest}，实际 {actual}"
        ));
    }
    let unpacked = staging.join("unpacked");
    fs::create_dir(&unpacked).map_err(|error| error.to_string())?;
    let status = Command::new("tar")
        .args(["-xzf"])
        .arg(&archive)
        .args(["-C"])
        .arg(&unpacked)
        .arg("--strip-components=1")
        .status()
        .map_err(|error| format!("无法运行系统 tar：{error}"))?;
    if !status.success() || !unpacked.join("lib/libggml-cuda.so").is_file() {
        let _ = fs::remove_dir_all(&staging);
        return Err("CUDA 插件归档结构无效".into());
    }
    let final_root = plugins.join(&version);
    match fs::rename(&unpacked, &final_root) {
        Ok(()) => {}
        Err(_error) if final_root.join("lib/libggml-cuda.so").is_file() => {}
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("无法发布 CUDA 插件目录：{error}"));
        }
    }
    let _ = fs::remove_dir_all(&staging);
    Ok(target)
}

/// 宿主 GPU / 统一内存硬件画像，用于自动推荐离线模型档位与后端策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HardwareProfile {
    pub vram_mb: u64,
    pub system_ram_mb: u64,
    pub has_vulkan: bool,
    pub has_metal: bool,
    pub has_cuda: bool,
}

/// 推荐模型档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelTier {
    /// <6 GB 显存或纯 CPU 设备（轻量快速，确保 RTF < 0.3）。
    Lightweight,
    /// 6–10 GB 显存（均衡翻译质量与资源消耗）。
    Standard,
    /// >= 10 GB 显存或 >= 16 GB Apple Silicon 统一内存（高质量翻译大模型）。
    Quality,
}

/// 模型下载镜像源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelMirror {
    HuggingFace,
    HfMirror,
    ModelScope,
    CustomBaseUrl(String),
    /// 自定义包含 `{repo_path}` 与 `{filename}` 的完整 URL 模板。
    CustomUrlTemplate(String),
}

impl ModelMirror {
    /// 返回不带尾部斜杠的基础 URL。
    #[must_use]
    pub fn base_url(&self) -> &str {
        match self {
            Self::HuggingFace => "https://huggingface.co",
            Self::HfMirror => "https://hf-mirror.com",
            Self::ModelScope => "https://modelscope.cn",
            Self::CustomBaseUrl(url) => url.trim_end_matches('/'),
            Self::CustomUrlTemplate(url) => url,
        }
    }

    /// 校验自定义基础地址具有 HTTP(S) authority，且不含 query 或 fragment。
    pub fn validate_custom_base_url(url: &str) -> Result<(), String> {
        validate_http_authority(url)?;
        if url.contains('?') || url.contains('#') {
            return Err("自定义基础 URL 不能包含 query 或 fragment".into());
        }
        Ok(())
    }

    /// 校验自定义模型 URL 模板必须具有绝对 HTTP(S) 地址与 `{filename}` 占位符。
    pub fn validate_custom_url_template(template: &str) -> Result<(), String> {
        validate_http_authority(template)?;
        if !template.contains("{filename}") {
            return Err("自定义 URL 模板必须包含 {filename}".into());
        }
        let mut remaining = template;
        loop {
            let open = remaining.find('{');
            let close = remaining.find('}');
            if close.is_some() && (open.is_none() || close < open) {
                return Err("自定义 URL 模板包含未匹配的右花括号".into());
            }
            let Some(open) = open else {
                break;
            };
            let after_open = &remaining[open + 1..];
            let Some(close) = after_open.find('}') else {
                return Err("自定义 URL 模板包含未闭合占位符".into());
            };
            let placeholder = &after_open[..close];
            if !matches!(placeholder, "repo_path" | "filename") {
                return Err(format!("不支持的自定义 URL 占位符：{{{placeholder}}}"));
            }
            remaining = &after_open[close + 1..];
        }
        Ok(())
    }
}

fn validate_http_authority(url: &str) -> Result<(), String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err("自定义地址必须使用绝对 HTTP(S) URL".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || authority.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err("自定义地址必须使用绝对 HTTP(S) URL 并包含主机名".into());
    }
    Ok(())
}

/// 单个模型权重清单条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSpec {
    pub id: String,
    pub filename: String,
    pub repo_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    /// 许可与适用场景说明（例如社区非商业许可或特定语言对优化）。
    pub license_note: String,
}

impl ModelSpec {
    /// 按所选镜像源拼接完整下载地址。
    #[must_use]
    pub fn download_url(&self, mirror: &ModelMirror) -> String {
        let repo_path = self.repo_path.trim_matches('/');
        match mirror {
            ModelMirror::HuggingFace | ModelMirror::HfMirror => format!(
                "{}/{}/resolve/main/{}",
                mirror.base_url(),
                repo_path,
                self.filename
            ),
            ModelMirror::ModelScope => {
                let model_scope_repo = match self.id.as_str() {
                    "hy-mt2-1.8b-q4_k_m" => "Tencent-Hunyuan/Hy-MT2-1.8B-GGUF",
                    "hy-mt2-7b-q4_k_m" => "Tencent-Hunyuan/Hy-MT2-7B-GGUF",
                    _ => repo_path,
                };
                format!(
                    "{}/models/{}/resolve/master/{}",
                    mirror.base_url(),
                    model_scope_repo,
                    self.filename
                )
            }
            ModelMirror::CustomBaseUrl(_) => format!(
                "{}/{}/resolve/main/{}",
                mirror.base_url(),
                repo_path,
                self.filename
            ),
            ModelMirror::CustomUrlTemplate(template) => template
                .replace("{repo_path}", repo_path)
                .replace("{filename}", &self.filename),
        }
    }

    /// 返回模型在本地模型目录中的目标落盘路径。
    #[must_use]
    pub fn local_path(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(&self.filename)
    }
}

#[derive(Clone, Copy)]
struct CatalogEntry {
    id: &'static str,
    filename: &'static str,
    repo_path: &'static str,
    size_bytes: u64,
    sha256: &'static str,
    license_note: &'static str,
}

const WHISPER_SMALL: CatalogEntry = CatalogEntry {
    id: "whisper-small-q5_1",
    filename: "ggml-small-q5_1.bin",
    repo_path: "ggerganov/whisper.cpp",
    size_bytes: 190_085_487,
    sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    license_note: "MIT · 轻量多语言语音识别",
};
const WHISPER_MEDIUM: CatalogEntry = CatalogEntry {
    id: "whisper-medium-q5_0",
    filename: "ggml-medium-q5_0.bin",
    repo_path: "ggerganov/whisper.cpp",
    size_bytes: 539_212_467,
    sha256: "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f",
    license_note: "MIT · 均衡语音识别",
};
const WHISPER_LARGE_TURBO: CatalogEntry = CatalogEntry {
    id: "whisper-large-v3-turbo-q5_0",
    filename: "ggml-large-v3-turbo-q5_0.bin",
    repo_path: "ggerganov/whisper.cpp",
    size_bytes: 574_041_195,
    sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
    license_note: "MIT · 高精度多语言语音识别",
};
const HY_MT2_1_8B: CatalogEntry = CatalogEntry {
    id: "hy-mt2-1.8b-q4_k_m",
    filename: "Hy-MT2-1.8B-Q4_K_M.gguf",
    repo_path: "tencent/Hy-MT2-1.8B-GGUF",
    size_bytes: 1_133_080_448,
    sha256: "dc5f44fcf1fa496ee7ad725982c0c8c553a4de00259b53af84c4b89fb0c06699",
    license_note: "Apache-2.0 · 轻量专用翻译模型",
};
const TRANSLATEGEMMA_4B: CatalogEntry = CatalogEntry {
    id: "translategemma-4b-q4_k_m",
    filename: "translategemma-4b-it-Q4_K_M.gguf",
    repo_path: "Menterium/translategemma-4b-it-GGUF",
    size_bytes: 2_489_909_312,
    sha256: "e7d9523174272fca61264b339f06d10c6115426267bb0f752b0124084e487b8e",
    license_note: "Gemma Terms of Use · 社区 GGUF 量化，55 种语言",
};
const HY_MT2_7B: CatalogEntry = CatalogEntry {
    id: "hy-mt2-7b-q4_k_m",
    filename: "Hy-MT2-7B-Q4_K_M.gguf",
    repo_path: "tencent/Hy-MT2-7B-GGUF",
    size_bytes: 4_624_648_896,
    sha256: "9f96256500f3fc1ab4d64336b58f52a949a95ad7516b0c229476eef782f9f77b",
    license_note: "Apache-2.0 · 高质量多语言专用翻译主力",
};
const TRANSLATEGEMMA_12B: CatalogEntry = CatalogEntry {
    id: "translategemma-12b-q4_k_m",
    filename: "translategemma-12b-it-Q4_K_M.gguf",
    repo_path: "Menterium/translategemma-12b-it-GGUF",
    size_bytes: 7_300_793_600,
    sha256: "a855e476cec53780a861c34a870b59abf0b8656133448eec868d78ffdc11d7c2",
    license_note: "Gemma Terms of Use · Menterium GGUF · 55 种语言",
};
const PLAMO_2B: CatalogEntry = CatalogEntry {
    id: "plamo-3-translate-2b-q4_k_m",
    filename: "plamo-3-translate-2b-Q4_K_M.gguf",
    repo_path: "pfnet/plamo-3-translate-2b-GGUF",
    size_bytes: 1_807_203_040,
    sha256: "1ffd9073afcc70e35ccc942428aa2b73d7aa2b9ea779bf504b775369e0276c13",
    license_note: "PLaMo Community License · 53 语种，日英互译优化",
};
const PLAMO_8B: CatalogEntry = CatalogEntry {
    id: "plamo-3-translate-8b-q4_k_m",
    filename: "plamo-3-translate-8b-Q4_K_M.gguf",
    repo_path: "pfnet/plamo-3-translate-8b-GGUF",
    size_bytes: 5_280_445_728,
    sha256: "94e5d3f91b421f7c8900ddaac27b11a19f7441426c954bbb25a2fd60a1640187",
    license_note: "PLaMo Community License · 高质量多语言专用翻译",
};

const MODEL_CATALOG: &[CatalogEntry] = &[
    WHISPER_SMALL,
    WHISPER_MEDIUM,
    WHISPER_LARGE_TURBO,
    HY_MT2_1_8B,
    TRANSLATEGEMMA_4B,
    HY_MT2_7B,
    TRANSLATEGEMMA_12B,
    PLAMO_2B,
    PLAMO_8B,
];

const RECOMMENDED_QUALITY_ASR: CatalogEntry = WHISPER_LARGE_TURBO;
const RECOMMENDED_STANDARD_ASR: CatalogEntry = WHISPER_MEDIUM;
const RECOMMENDED_LIGHTWEIGHT_ASR: CatalogEntry = WHISPER_SMALL;
const RECOMMENDED_QUALITY_TRANSLATION: CatalogEntry = HY_MT2_7B;
const RECOMMENDED_STANDARD_TRANSLATION: CatalogEntry = TRANSLATEGEMMA_4B;
const RECOMMENDED_LIGHTWEIGHT_TRANSLATION: CatalogEntry = HY_MT2_1_8B;

impl CatalogEntry {
    fn to_spec(self) -> ModelSpec {
        ModelSpec {
            id: self.id.into(),
            filename: self.filename.into(),
            repo_path: self.repo_path.into(),
            size_bytes: self.size_bytes,
            sha256: self.sha256.into(),
            license_note: self.license_note.into(),
        }
    }
}

/// 按稳定模型 ID 查找内置 ASR 或翻译模型清单。
#[must_use]
pub fn find_model(id: &str) -> Option<ModelSpec> {
    MODEL_CATALOG
        .iter()
        .copied()
        .find(|entry| entry.id == id)
        .map(CatalogEntry::to_spec)
}

/// 返回内置专用翻译模型预设（可用性由 `ModelSpec::has_download_metadata` 判断）。
#[must_use]
pub fn builtin_translation_presets() -> Vec<ModelSpec> {
    MODEL_CATALOG
        .iter()
        .filter(|entry| !entry.id.starts_with("whisper-"))
        .copied()
        .map(CatalogEntry::to_spec)
        .collect()
}

/// 返回内置 ASR 模型档位清单。
#[must_use]
pub fn builtin_asr_presets() -> Vec<ModelSpec> {
    MODEL_CATALOG
        .iter()
        .filter(|entry| entry.id.starts_with("whisper-"))
        .copied()
        .map(CatalogEntry::to_spec)
        .collect()
}

/// 推荐的 ASR + 专用翻译模型组合方案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRecommendation {
    pub tier: ModelTier,
    pub asr: ModelSpec,
    pub llm: ModelSpec,
    pub suggest_cuda_plugin: bool,
}

/// 根据显存/统一内存与可用图形 API 自动推荐离线 ASR + 专用翻译模型档位。
#[must_use]
pub fn recommend_models(profile: &HardwareProfile) -> ModelRecommendation {
    let effective_vram_mb = if profile.has_metal {
        // Apple Silicon 统一内存按约 65% 可用于 GPU 推理估算
        (profile.system_ram_mb * 65) / 100
    } else if profile.has_vulkan || profile.has_cuda {
        profile.vram_mb
    } else {
        0
    };

    let tier = if effective_vram_mb >= 10_240 {
        ModelTier::Quality
    } else if effective_vram_mb >= 6_144 {
        ModelTier::Standard
    } else {
        ModelTier::Lightweight
    };

    let (asr, llm) = match tier {
        ModelTier::Quality => (
            RECOMMENDED_QUALITY_ASR.to_spec(),
            RECOMMENDED_QUALITY_TRANSLATION.to_spec(),
        ),
        ModelTier::Standard => (
            RECOMMENDED_STANDARD_ASR.to_spec(),
            RECOMMENDED_STANDARD_TRANSLATION.to_spec(),
        ),
        ModelTier::Lightweight => (
            RECOMMENDED_LIGHTWEIGHT_ASR.to_spec(),
            RECOMMENDED_LIGHTWEIGHT_TRANSLATION.to_spec(),
        ),
    };

    ModelRecommendation {
        tier,
        asr,
        llm,
        suggest_cuda_plugin: profile.has_cuda && !profile.has_metal,
    }
}

/// 使用 `aoidos-platform::file_publication` 将校验完成的临时模型文件无覆盖原子发布至目标路径。
pub fn publish_model_without_replace(staging_path: &Path, target_path: &Path) -> io::Result<()> {
    file_publication::publish_without_replace(staging_path, target_path)?;
    // 若平台退回 hard_link，清理残留暂存文件
    if staging_path.exists() {
        let _ = fs::remove_file(staging_path);
    }
    Ok(())
}

/// 以 OS 级无覆盖发布原语自动落盘 `.srt` 字幕（绝不覆盖已有同名 `.srt`，冲突时自动采用 `.aoidos` 后缀）。
pub fn publish_srt_without_replace(video_path: &Path, srt_content: &str) -> io::Result<PathBuf> {
    let parent = video_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let sequence = NEXT_STAGING.fetch_add(1, Ordering::Relaxed);
    let staging = parent.join(format!(".aoidos-echo-{pid}-{sequence}.srt.tmp"));
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)?;
    let write_result = output
        .write_all(srt_content.as_bytes())
        .and_then(|()| output.sync_all());
    drop(output);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&staging);
        return Err(err);
    }

    for _ in 0..64 {
        let target =
            resolve_non_overwriting_srt_path(video_path, |path| fs::symlink_metadata(path).is_ok());
        match file_publication::publish_without_replace(&staging, &target) {
            Ok(()) => {
                if staging.exists() {
                    let _ = fs::remove_file(&staging);
                }
                return Ok(target);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                let _ = fs::remove_file(&staging);
                return Err(err);
            }
        }
    }

    let _ = fs::remove_file(&staging);
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "尝试多次后仍无法找到未占用的 .srt 落盘文件名",
    ))
}

/// 滑动窗口批译配置（契约：每批 3–6 句 + 3 句上文上下文，行数漂移时自动退化逐句翻译）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchTranslateConfig {
    pub batch_size: usize,
    pub context_lines: usize,
    pub glossary: Glossary,
}

impl Default for BatchTranslateConfig {
    fn default() -> Self {
        Self {
            batch_size: 4,
            context_lines: 3,
            glossary: Glossary::new(),
        }
    }
}

/// 滑动窗口批译执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchTranslateReport {
    pub segments: Vec<SubtitleSegment>,
    pub batch_calls: usize,
    pub drift_fallbacks: usize,
}

/// 使用滑动窗口批译器翻译字幕列表；若某批返回行数与输入不一致，自动退化为逐句调用避免时间轴错位。
pub fn translate_segments_sliding_window<F>(
    input: &[SubtitleSegment],
    config: &BatchTranslateConfig,
    translate_fn: F,
) -> Result<BatchTranslateReport, String>
where
    F: FnMut(&[&str], &[&str], &str) -> Result<Vec<String>, String>,
{
    translate_windows(input, config, |_| true, translate_fn, |_| {})
}

/// 保留已译字幕，并在每批缺失译文完成后移交该批结果。
pub fn resume_segment_translations(
    input: &[SubtitleSegment],
    config: &BatchTranslateConfig,
    translate: impl FnMut(&[&str], &[&str], &str) -> Result<Vec<String>, String>,
    checkpoint: impl FnMut(&[SubtitleSegment]),
) -> Result<BatchTranslateReport, String> {
    translate_windows(
        input,
        config,
        |segment| segment.translated_text.is_none(),
        translate,
        checkpoint,
    )
}

fn translate_windows(
    input: &[SubtitleSegment],
    config: &BatchTranslateConfig,
    needs_translation: impl Fn(&SubtitleSegment) -> bool,
    mut translate_fn: impl FnMut(&[&str], &[&str], &str) -> Result<Vec<String>, String>,
    mut checkpoint: impl FnMut(&[SubtitleSegment]),
) -> Result<BatchTranslateReport, String> {
    let batch_size = config.batch_size.clamp(3, 6);
    let context_limit = config.context_lines.min(6);
    let glossary_prompt = config.glossary.format_prompt_block();

    let mut out = Vec::with_capacity(input.len());
    let mut batch_calls = 0_usize;
    let mut drift_fallbacks = 0_usize;

    for (chunk_idx, chunk) in input.chunks(batch_size).enumerate() {
        let pending: Vec<_> = chunk
            .iter()
            .enumerate()
            .filter(|(_, segment)| needs_translation(segment))
            .collect();
        if pending.is_empty() {
            out.extend_from_slice(chunk);
            continue;
        }
        let chunk_start = chunk_idx * batch_size;
        let context_start = chunk_start.saturating_sub(context_limit);
        let context: Vec<&str> = input[context_start..chunk_start]
            .iter()
            .map(|seg| seg.source_text.as_str())
            .collect();
        let lines: Vec<_> = pending
            .iter()
            .map(|(_, seg)| seg.source_text.as_str())
            .collect();

        batch_calls += 1;
        let batch_result = translate_fn(&lines, &context, &glossary_prompt)?;
        let mut updated = chunk.to_vec();
        if batch_result.len() == pending.len() {
            for ((index, _), translated) in pending.into_iter().zip(batch_result) {
                updated[index].translated_text = Some(translated);
            }
        } else {
            // 行数漂移兜底：逐句重试，严格保持时间轴与句数 1:1 对齐
            drift_fallbacks += 1;
            for (index, seg) in pending {
                let single = translate_fn(&[seg.source_text.as_str()], &context, &glossary_prompt)?;
                let translated = single
                    .into_iter()
                    .next()
                    .ok_or_else(|| "逐句回退翻译返回空结果".to_owned())?;
                updated[index].translated_text = Some(translated);
            }
        }
        checkpoint(&updated);
        out.extend(updated);
    }

    Ok(BatchTranslateReport {
        segments: out,
        batch_calls,
        drift_fallbacks,
    })
}

/// 解析标准 `.srt` 字幕文本（兼容 UTF-8 BOM、CRLF/LF 与多行字幕），用于外挂字幕跳过 ASR 直接离线翻译。
pub fn parse_srt(content: &str) -> Result<Vec<SubtitleSegment>, String> {
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
    let normalized = normalize_line_endings(stripped);
    let mut segments = Vec::new();

    for block in normalized.split("\n\n") {
        let mut lines = block
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.is_empty());
        let Some(timing) = lines.find(|line| line.contains("-->")) else {
            continue;
        };
        let (start_ms, end_ms) = parse_srt_time_range(timing)?;
        let Some(first) = lines.next() else {
            continue;
        };
        // 仅计算输出会保留的正文和换行，不让已裁去的行尾空白撑大常驻分配。
        let capacity = first.len() + lines.clone().map(|line| 1 + line.len()).sum::<usize>();
        let mut source_text = String::with_capacity(capacity);
        source_text.push_str(first);
        for line in lines {
            source_text.push('\n');
            source_text.push_str(line);
        }
        segments.push(SubtitleSegment {
            start_ms,
            end_ms,
            source_text,
            translated_text: None,
            generation: 1,
        });
    }

    Ok(segments)
}

fn parse_srt_time_range(line: &str) -> Result<(i64, i64), String> {
    let Some((start_raw, end_raw)) = line.split_once("-->") else {
        return Err(format!("非法 SRT 时间轴行：{line}"));
    };
    let start_ms = parse_srt_timestamp(start_raw.trim())?;
    let end_ms = parse_srt_timestamp(end_raw.trim())?;
    if end_ms <= start_ms {
        return Err(format!("SRT 结束时间不晚于开始时间：{line}"));
    }
    Ok((start_ms, end_ms))
}

fn parse_srt_timestamp(raw: &str) -> Result<i64, String> {
    let (hms, ms_str) = raw
        .split_once(',')
        .or_else(|| raw.split_once('.'))
        .ok_or_else(|| format!("非法 SRT 时间戳（缺少毫秒分隔符）：{raw}"))?;
    let mut parts = hms.split(':');
    let (Some(hours), Some(mins), Some(secs), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("非法 SRT 时间戳（需要 HH:MM:SS）：{raw}"));
    };
    let hours = hours
        .parse::<i64>()
        .map_err(|_| format!("非法小时：{raw}"))?;
    let mins = mins
        .parse::<i64>()
        .map_err(|_| format!("非法分钟：{raw}"))?;
    let secs = secs
        .parse::<i64>()
        .map_err(|_| format!("非法秒数：{raw}"))?;
    let millis = ms_str
        .parse::<i64>()
        .map_err(|_| format!("非法毫秒：{raw}"))?;
    if hours < 0
        || !(0..60).contains(&mins)
        || !(0..60).contains(&secs)
        || !(0..1000).contains(&millis)
    {
        return Err(format!("SRT 时间戳超出范围：{raw}"));
    }
    hours
        .checked_mul(3_600_000)
        .and_then(|base| base.checked_add(mins * 60_000 + secs * 1_000 + millis))
        .ok_or_else(|| format!("SRT 时间戳超出范围：{raw}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(miri))]
    #[test]
    fn partial_cleanup_only_removes_part_files_and_reports_freed_bytes() -> io::Result<()> {
        let dir = test_directory("partial-cleanup")?;
        let staging = dir.join(".downloads");
        fs::create_dir_all(&staging)?;
        fs::write(staging.join("abc.part"), b"12345")?;
        fs::write(staging.join("abc.lock"), b"lock")?;
        let busy = staging.join("busy.part");
        fs::write(&busy, b"abc")?;
        let lock = try_model_download_lock(&busy.with_extension("lock"))?
            .ok_or_else(|| io::Error::other("无法获取测试下载锁"))?;
        assert_eq!(clean_partial_downloads(&dir)?, 5);
        assert!(!staging.join("abc.part").exists());
        assert!(staging.join("abc.lock").exists());
        assert_eq!(fs::read(&busy)?, b"abc");
        drop(lock);
        assert_eq!(clean_partial_downloads(&dir)?, 3);
        assert!(!busy.exists());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    #[cfg(not(miri))]
    fn cache_size_counts_regular_files_without_following_links() -> io::Result<()> {
        let dir = test_directory("cache-size")?;
        fs::write(dir.join("model.bin"), b"123456")?;
        fs::create_dir(dir.join("nested"))?;
        fs::write(dir.join("nested/part"), b"123")?;
        assert_eq!(model_cache_bytes(&dir)?, 9);
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[cfg(not(miri))]
    fn test_directory(label: &str) -> io::Result<PathBuf> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "aoidos-echo-models-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(path)
    }

    #[test]
    fn hardware_tiering_recommends_specialized_translation_models() {
        let high_end = HardwareProfile {
            vram_mb: 12_288,
            system_ram_mb: 32_768,
            has_vulkan: true,
            has_metal: false,
            has_cuda: true,
        };
        let rec = recommend_models(&high_end);
        assert_eq!(rec.tier, ModelTier::Quality);
        assert_eq!(rec.llm.id, "hy-mt2-7b-q4_k_m");
        assert!(rec.suggest_cuda_plugin);
        assert!(
            rec.asr
                .download_url(&ModelMirror::HfMirror)
                .starts_with("https://hf-mirror.com/")
        );

        let mid = HardwareProfile {
            vram_mb: 8_192,
            system_ram_mb: 16_384,
            has_vulkan: true,
            has_metal: false,
            has_cuda: false,
        };
        assert_eq!(recommend_models(&mid).llm.id, "translategemma-4b-q4_k_m");

        let cpu_only = HardwareProfile {
            vram_mb: 0,
            system_ram_mb: 8_192,
            has_vulkan: false,
            has_metal: false,
            has_cuda: false,
        };
        assert_eq!(recommend_models(&cpu_only).llm.id, "hy-mt2-1.8b-q4_k_m");

        let presets = builtin_translation_presets();
        assert!(
            presets
                .iter()
                .any(|m| m.id == "plamo-3-translate-2b-q4_k_m")
        );
        assert!(presets.iter().any(|m| m.id == "translategemma-12b-q4_k_m"));
        assert_eq!(
            find_model("whisper-large-v3-turbo-q5_0").as_ref(),
            Some(&rec.asr)
        );
        assert!(find_model("not-a-model").is_none());
        assert!(
            find_model("translategemma-4b-q4_k_m").is_some_and(|spec| spec.has_download_metadata())
        );
    }

    #[test]
    fn mirror_urls_use_provider_routes_and_validate_custom_templates() {
        let model = match find_model("whisper-small-q5_1") {
            Some(model) => model,
            None => panic!("内置 ASR 模型清单缺少测试模型"),
        };
        assert_eq!(
            model.download_url(&ModelMirror::ModelScope),
            "https://modelscope.cn/models/ggerganov/whisper.cpp/resolve/master/ggml-small-q5_1.bin"
        );
        let hy_mt2_1_8b = match find_model("hy-mt2-1.8b-q4_k_m") {
            Some(model) => model,
            None => panic!("内置 Hy-MT2 1.8B 模型清单缺少测试模型"),
        };
        assert_eq!(
            hy_mt2_1_8b.download_url(&ModelMirror::ModelScope),
            "https://modelscope.cn/models/Tencent-Hunyuan/Hy-MT2-1.8B-GGUF/resolve/master/Hy-MT2-1.8B-Q4_K_M.gguf"
        );
        let hy_mt2_7b = match find_model("hy-mt2-7b-q4_k_m") {
            Some(model) => model,
            None => panic!("内置 Hy-MT2 7B 模型清单缺少测试模型"),
        };
        assert_eq!(
            hy_mt2_7b.download_url(&ModelMirror::ModelScope),
            "https://modelscope.cn/models/Tencent-Hunyuan/Hy-MT2-7B-GGUF/resolve/master/Hy-MT2-7B-Q4_K_M.gguf"
        );
        let template = "https://models.example/download/{repo_path}/{filename}";
        assert!(ModelMirror::validate_custom_url_template(template).is_ok());
        assert!(
            ModelMirror::validate_custom_url_template("https://models.example/files/{filename}")
                .is_ok()
        );
        assert_eq!(
            model.download_url(&ModelMirror::CustomUrlTemplate(template.into())),
            "https://models.example/download/ggerganov/whisper.cpp/ggml-small-q5_1.bin"
        );
        assert!(
            ModelMirror::validate_custom_url_template("https://models.example/{repo_path}/file")
                .is_err()
        );
        assert!(
            ModelMirror::validate_custom_url_template(
                "https://models.example/{repo_path}/{unknown}/{filename}"
            )
            .is_err()
        );
        assert!(
            ModelMirror::validate_custom_url_template(
                "https://models.example/}/{repo_path}/{filename}"
            )
            .is_err()
        );
        assert!(ModelMirror::validate_custom_url_template("https://?query=missing-host").is_err());
        assert!(ModelMirror::validate_custom_base_url("https://mirror.example/root").is_ok());
        assert!(ModelMirror::validate_custom_base_url("https://").is_err());
        assert!(ModelMirror::validate_custom_base_url("https://mirror.example/?query").is_err());
        assert!(ModelMirror::validate_custom_base_url("https://mirror.example/#fragment").is_err());
    }

    #[test]
    fn sliding_window_recovers_from_line_count_drift_via_single_line_fallback() {
        let input: Vec<SubtitleSegment> = (0..4)
            .map(|i| SubtitleSegment {
                start_ms: i * 1_000,
                end_ms: (i + 1) * 1_000,
                source_text: format!("line-{i}"),
                translated_text: None,
                generation: 1,
            })
            .collect();

        let report = match translate_segments_sliding_window(
            &input,
            &BatchTranslateConfig::default(),
            |lines, _ctx, _glossary| {
                if lines.len() > 1 {
                    Ok(vec!["drifted-1".into(), "drifted-2".into()])
                } else {
                    Ok(vec![format!("ZH:{}", lines[0])])
                }
            },
        ) {
            Ok(v) => v,
            Err(err) => panic!("批译回退失败：{err}"),
        };

        assert_eq!(report.batch_calls, 1);
        assert_eq!(report.drift_fallbacks, 1);
        assert_eq!(report.segments.len(), 4);
        assert_eq!(
            report.segments[3].translated_text.as_deref(),
            Some("ZH:line-3")
        );
    }

    #[test]
    fn retries_only_untranslated_rows_after_an_interrupted_batch() -> Result<(), String> {
        let mut input: Vec<_> = (0..5)
            .map(|i| SubtitleSegment {
                start_ms: i * 1_000,
                end_ms: (i + 1) * 1_000,
                source_text: i.to_string(),
                translated_text: (i == 1).then(|| "已有译文".into()),
                generation: 1,
            })
            .collect();
        let mut saved = Vec::new();
        let interrupted = resume_segment_translations(
            &input,
            &BatchTranslateConfig::default(),
            |lines, context, _| {
                if lines == ["4"] {
                    assert_eq!(context, ["1", "2", "3"]);
                    return Err("Worker 中断".into());
                }
                assert_eq!(lines, ["0", "2", "3"]);
                Ok(lines.iter().map(|line| format!("译文 {line}")).collect())
            },
            |batch| saved.extend_from_slice(batch),
        );
        assert_eq!(interrupted, Err("Worker 中断".into()));
        assert_eq!(saved.len(), 4);
        input[..4].clone_from_slice(&saved);
        let report = resume_segment_translations(
            &input,
            &BatchTranslateConfig::default(),
            |lines, context, _| {
                assert_eq!(lines, ["4"]);
                assert_eq!(context, ["1", "2", "3"]);
                Ok(vec!["译文 4".into()])
            },
            |_| {},
        )?;
        assert_eq!(report.batch_calls, 1);
        assert_eq!(
            report.segments[1].translated_text.as_deref(),
            Some("已有译文")
        );
        assert_eq!(
            report.segments[4].translated_text.as_deref(),
            Some("译文 4")
        );
        Ok(())
    }

    #[test]
    fn parse_srt_checks_time_fields_before_skipping_empty_cues() -> Result<(), String> {
        let parsed = parse_srt(
            "00:00:01.0 --> 00:00:02.0\n\n2\n00:00:03,000 --> 00:00:04,000\n  a   \n  \nb",
        )?;
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].source_text, "  a\nb");
        for raw in ["01:00,000", "01:02:03:04,000"] {
            let input = format!("{raw} --> 00:00:01,000");
            assert_eq!(
                parse_srt(&input),
                Err(format!("非法 SRT 时间戳（需要 HH:MM:SS）：{raw}"))
            );
        }
        Ok(())
    }

    #[test]
    fn parse_srt_preserves_multibyte_and_expanding_body_lines() -> Result<(), String> {
        let body = (0..10)
            .map(|n| "字".repeat(1 << n))
            .collect::<Vec<_>>()
            .join("\n");
        let input = format!(
            "说明\n00:00:00,000 --> 00:00:01,000\n  {body}    \n  \n\n2\n00:00:01,000 --> 00:00:02,000\n下一句"
        );
        let cues = parse_srt(&input)?;
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].source_text, format!("  {body}"));
        assert_eq!(cues[1].source_text, "下一句");

        let padding = " ".repeat(4_096);
        let padded = parse_srt(&format!("00:00:00,000 --> 00:00:01,000\na{padding}\nb"))?;
        assert_eq!(padded[0].source_text, "a\nb");
        assert!(
            padded[0].source_text.capacity() < padding.len(),
            "不应为行尾空白保留整段容量"
        );
        Ok(())
    }

    #[test]
    fn parse_srt_handles_bom_crlf_and_multiline_cues() {
        let srt = "\u{feff}1\r\n00:00:01,250 --> 00:00:03,500\r\nHello\r\nWorld\r\n\r\n2\r\n00:00:04,000 --> 00:00:05,000\r\nSecond\r\n";
        let parsed = match parse_srt(srt) {
            Ok(v) => v,
            Err(err) => panic!("SRT 解析失败：{err}"),
        };
        for newline in ["\n", "\r"] {
            assert_eq!(parse_srt(&srt.replace("\r\n", newline)), Ok(parsed.clone()));
        }
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].start_ms, 1_250);
        assert_eq!(parsed[0].end_ms, 3_500);
        assert_eq!(parsed[0].source_text, "Hello\nWorld");
        assert_eq!(parsed[1].source_text, "Second");
    }

    #[cfg(not(miri))]
    #[test]
    fn publish_srt_without_replace_preserves_existing_file() {
        let dir = std::env::temp_dir().join(format!("aoidos-echo-srt-pub-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(fs::create_dir_all(&dir).is_ok());

        let video = dir.join("clip.mkv");
        let existing_srt = dir.join("clip.srt");
        assert!(fs::write(&existing_srt, "ORIGINAL").is_ok());

        let published = match publish_srt_without_replace(&video, "GENERATED") {
            Ok(path) => path,
            Err(err) => panic!("无覆盖发布失败：{err}"),
        };
        assert_eq!(published, dir.join("clip.aoidos.srt"));
        assert_eq!(
            fs::read_to_string(&existing_srt).ok().as_deref(),
            Some("ORIGINAL")
        );
        assert_eq!(
            fs::read_to_string(&published).ok().as_deref(),
            Some("GENERATED")
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
