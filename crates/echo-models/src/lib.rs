//! `echo-models`：L2 模型管理、显存分级推荐、专用翻译模型预设、原子无覆盖落盘、
//! 滑动窗口批译与外挂 `.srt` 离线翻译适配层。
//!
//! 严格遵守 L2 隔离：仅依赖 `echo-core` 与 `aoidos-platform`（启用 `file-publication`），
//! 不依赖其他 L2 crate，零 `unsafe`，100% Miri 隔离兼容。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use aoidos_platform::{dirs, file_publication};
use echo_core::{Glossary, SubtitleSegment, resolve_non_overwriting_srt_path};

/// 返回当前宿主平台上 `aoidos-echo` 的默认本地模型缓存目录。
#[must_use]
pub fn default_models_dir() -> Option<PathBuf> {
    dirs::cache_dir("aoidos-echo").map(|root| root.join("models"))
}

/// 宿主 GPU / 统一内存硬件画像，用于自动推荐离线模型档位与后端策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        }
    }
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
        format!(
            "{}/{}/resolve/main/{}",
            mirror.base_url(),
            self.repo_path.trim_matches('/'),
            self.filename
        )
    }

    /// 返回模型在本地模型目录中的目标落盘路径。
    #[must_use]
    pub fn local_path(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(&self.filename)
    }
}

/// 内置专用翻译模型预设目录（覆盖 `Hy-MT2`、`TranslateGemma` 与 `PLaMo 3 Translate`）。
#[must_use]
pub fn builtin_translation_presets() -> Vec<ModelSpec> {
    vec![
        ModelSpec {
            id: "hy-mt2-1.8b-q4_k_m".into(),
            filename: "hy-mt2-1.8b-q4_k_m.gguf".into(),
            repo_path: "tencent/HY-MT2-1.8B-GGUF".into(),
            size_bytes: 1_180_000_000,
            sha256: "0".repeat(64),
            license_note: "轻量专用翻译首选（FLORES-200 多语言表现强劲）".into(),
        },
        ModelSpec {
            id: "translategemma-4b-q4_k_m".into(),
            filename: "translategemma-4b-q4_k_m.gguf".into(),
            repo_path: "google/translategemma-4b-it-GGUF".into(),
            size_bytes: 2_600_000_000,
            sha256: "0".repeat(64),
            license_note: "Gemma License · 覆盖 55 种语言，边缘/消费级高性价比".into(),
        },
        ModelSpec {
            id: "hy-mt2-7b-q4_k_m".into(),
            filename: "hy-mt2-7b-q4_k_m.gguf".into(),
            repo_path: "tencent/HY-MT2-7B-GGUF".into(),
            size_bytes: 4_550_000_000,
            sha256: "0".repeat(64),
            license_note: "高质量多语言专用翻译主力".into(),
        },
        ModelSpec {
            id: "translategemma-12b-q4_k_m".into(),
            filename: "translategemma-12b-q4_k_m.gguf".into(),
            repo_path: "google/translategemma-12b-it-GGUF".into(),
            size_bytes: 7_350_000_000,
            sha256: "0".repeat(64),
            license_note: "Gemma License · WMT24++ 高精度平衡档".into(),
        },
        ModelSpec {
            id: "plamo-3-translate-2b-q4_k_m".into(),
            filename: "plamo-3-translate-2b-q4_k_m.gguf".into(),
            repo_path: "pfnet/plamo-3-translate-2b-gguf".into(),
            size_bytes: 1_350_000_000,
            sha256: "0".repeat(64),
            license_note: "PLaMo 社区许可（个人及非商业免费）· 53 语种，日英互译专项优化".into(),
        },
        ModelSpec {
            id: "plamo-3-translate-8b-q4_k_m".into(),
            filename: "plamo-3-translate-8b-q4_k_m.gguf".into(),
            repo_path: "pfnet/plamo-3-translate-8b-gguf".into(),
            size_bytes: 4_900_000_000,
            sha256: "0".repeat(64),
            license_note: "PLaMo 社区许可（个人及非商业免费）· 日英高精度翻译".into(),
        },
    ]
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
            ModelSpec {
                id: "whisper-large-v3-turbo-q5_0".into(),
                filename: "ggml-large-v3-turbo-q5_0.bin".into(),
                repo_path: "ggerganov/whisper.cpp".into(),
                size_bytes: 574_000_000,
                sha256: "0".repeat(64),
                license_note: "MIT · 高精度多语言语音识别".into(),
            },
            ModelSpec {
                id: "hy-mt2-7b-q4_k_m".into(),
                filename: "hy-mt2-7b-q4_k_m.gguf".into(),
                repo_path: "tencent/HY-MT2-7B-GGUF".into(),
                size_bytes: 4_550_000_000,
                sha256: "0".repeat(64),
                license_note:
                    "高质量多语言专用翻译主力（可选切换 TranslateGemma-12B / PLaMo-3-8B）".into(),
            },
        ),
        ModelTier::Standard => (
            ModelSpec {
                id: "whisper-medium-q5_0".into(),
                filename: "ggml-medium-q5_0.bin".into(),
                repo_path: "ggerganov/whisper.cpp".into(),
                size_bytes: 539_000_000,
                sha256: "0".repeat(64),
                license_note: "MIT · 均衡语音识别".into(),
            },
            ModelSpec {
                id: "translategemma-4b-q4_k_m".into(),
                filename: "translategemma-4b-q4_k_m.gguf".into(),
                repo_path: "google/translategemma-4b-it-GGUF".into(),
                size_bytes: 2_600_000_000,
                sha256: "0".repeat(64),
                license_note: "Gemma License · 55 语种高效率专用翻译（可选切换 Hy-MT2-7B）".into(),
            },
        ),
        ModelTier::Lightweight => (
            ModelSpec {
                id: "whisper-small-q5_1".into(),
                filename: "ggml-small-q5_1.bin".into(),
                repo_path: "ggerganov/whisper.cpp".into(),
                size_bytes: 190_000_000,
                sha256: "0".repeat(64),
                license_note: "MIT · 轻量语音识别".into(),
            },
            ModelSpec {
                id: "hy-mt2-1.8b-q4_k_m".into(),
                filename: "hy-mt2-1.8b-q4_k_m.gguf".into(),
                repo_path: "tencent/HY-MT2-1.8B-GGUF".into(),
                size_bytes: 1_180_000_000,
                sha256: "0".repeat(64),
                license_note: "轻量专用翻译首选（日英场景可选 PLaMo-3-Translate-2B）".into(),
            },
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

    let pid = std::process::id();
    let staging = parent.join(format!(".aoidos-echo-{pid}.srt.tmp"));
    fs::write(&staging, srt_content)?;

    for _ in 0..64 {
        let target = resolve_non_overwriting_srt_path(video_path, Path::exists);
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
    mut translate_fn: F,
) -> Result<BatchTranslateReport, String>
where
    F: FnMut(&[&str], &[&str], &str) -> Result<Vec<String>, String>,
{
    let batch_size = config.batch_size.clamp(3, 6);
    let context_limit = config.context_lines.min(6);
    let glossary_prompt = config.glossary.format_prompt_block();

    let mut out = Vec::with_capacity(input.len());
    let mut batch_calls = 0_usize;
    let mut drift_fallbacks = 0_usize;

    for (chunk_idx, chunk) in input.chunks(batch_size).enumerate() {
        let chunk_start = chunk_idx * batch_size;
        let context_start = chunk_start.saturating_sub(context_limit);
        let context: Vec<&str> = input[context_start..chunk_start]
            .iter()
            .map(|seg| seg.source_text.as_str())
            .collect();
        let lines: Vec<&str> = chunk.iter().map(|seg| seg.source_text.as_str()).collect();

        batch_calls += 1;
        let batch_result = translate_fn(&lines, &context, &glossary_prompt)?;

        if batch_result.len() == chunk.len() {
            for (seg, translated) in chunk.iter().zip(batch_result) {
                let mut updated = seg.clone();
                updated.translated_text = Some(translated);
                out.push(updated);
            }
        } else {
            // 行数漂移兜底：逐句重试，严格保持时间轴与句数 1:1 对齐
            drift_fallbacks += 1;
            for seg in chunk {
                let single = translate_fn(&[seg.source_text.as_str()], &context, &glossary_prompt)?;
                let translated = single
                    .into_iter()
                    .next()
                    .ok_or_else(|| "逐句回退翻译返回空结果".to_owned())?;
                let mut updated = seg.clone();
                updated.translated_text = Some(translated);
                out.push(updated);
            }
        }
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
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let mut segments = Vec::new();

    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }

        let Some(time_idx) = lines.iter().position(|line| line.contains("-->")) else {
            continue;
        };
        let (start_ms, end_ms) = parse_srt_time_range(lines[time_idx])?;
        let text_lines = &lines[time_idx + 1..];
        if text_lines.is_empty() {
            continue;
        }
        segments.push(SubtitleSegment {
            start_ms,
            end_ms,
            source_text: text_lines.join("\n"),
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
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() != 3 {
        return Err(format!("非法 SRT 时间戳（需要 HH:MM:SS）：{raw}"));
    }
    let hours = parts[0]
        .parse::<i64>()
        .map_err(|_| format!("非法小时：{raw}"))?;
    let mins = parts[1]
        .parse::<i64>()
        .map_err(|_| format!("非法分钟：{raw}"))?;
    let secs = parts[2]
        .parse::<i64>()
        .map_err(|_| format!("非法秒数：{raw}"))?;
    let millis = ms_str
        .parse::<i64>()
        .map_err(|_| format!("非法毫秒：{raw}"))?;
    Ok(((hours * 60 + mins) * 60 + secs) * 1_000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn parse_srt_handles_bom_crlf_and_multiline_cues() {
        let srt = "\u{feff}1\r\n00:00:01,250 --> 00:00:03,500\r\nHello\r\nWorld\r\n\r\n2\r\n00:00:04,000 --> 00:00:05,000\r\nSecond\r\n";
        let parsed = match parse_srt(srt) {
            Ok(v) => v,
            Err(err) => panic!("SRT 解析失败：{err}"),
        };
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
