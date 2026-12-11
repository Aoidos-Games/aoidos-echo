//! `echo-cli`：L4 共享无头批处理引擎。
//!
//! 同时服务 `aoidos-echo sub ...`（桌面二进制内置无头模式）与独立零 GUI 二进制 `aoidos-echo-cli`。
//! 严禁在本 crate 引入 `slint`、`wgpu` 或任何窗口系统依赖。

use std::path::PathBuf;

pub use echo_inference::{
    AsrSegment, AsrSession, AsrWorkerConfig, InferenceError as CliError, LlmSession,
    LlmWorkerConfig, SourceLanguage, TranslationRequest, WorkerConfig, WorkerFactory,
    load_glossary,
};

use echo_core::{SubtitleIndex, SubtitleSegment, resolve_non_overwriting_srt_path};
use echo_ipc::WorkerKind;
use echo_media::AsrAudioReader;
use echo_models::{
    BatchTranslateConfig, ModelMirror, builtin_asr_presets, builtin_translation_presets,
    default_models_dir, download_model, find_model, parse_srt, publish_srt_without_replace,
    recommend_models, translate_segments_sliding_window,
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
    pub llm_model: Option<PathBuf>,
    pub source_language: String,
    pub target_language: String,
    pub cpu: bool,
    pub gpu_layers: Option<u32>,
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
    let mut llm_model = None;
    let mut source_language = "auto".to_owned();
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
                idx += 2;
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
        llm_model,
        source_language,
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
    let mut factory = WorkerFactory::discover().map_err(|err| err.to_string())?;
    let mut config = factory.config().clone();
    if let Some(path) = spec.asr_worker {
        config.asr.binary = Some(path);
    }
    if let Some(path) = spec.llm_worker {
        config.llm.binary = Some(path);
    }
    if let Some(path) = spec.asr_model {
        config.asr.model = path;
    }
    if let Some(path) = spec.vad_model {
        config.asr.vad_model = Some(path);
    }
    if let Some(path) = spec.llm_model {
        config.llm.model = path;
    }
    if spec.source_language != "auto" {
        config.asr.source_language = SourceLanguage::Code(spec.source_language.clone());
    }
    config.asr.cpu |= spec.cpu;
    if spec.gpu_layers.is_some() {
        config.llm.gpu_layers = spec.gpu_layers;
    }
    let effective_source_language = config.asr.source_language.as_str().to_owned();
    factory = WorkerFactory::new(config);

    let glossary = match spec.glossary.as_deref() {
        Some(path) => load_glossary(path).map_err(|err| err.to_string())?,
        None => Default::default(),
    };

    let mut segments = if let Some(srt_path) = spec.input_srt.as_deref() {
        let input = std::fs::read_to_string(srt_path)
            .map_err(|err| format!("读取外挂 SRT 失败（{}）：{err}", srt_path.display()))?;
        parse_srt(&input).map_err(|err| format!("解析外挂 SRT 失败：{err}"))?
    } else {
        let mut reader = AsrAudioReader::open(&spec.input_video)
            .map_err(|err| format!("打开媒体音轨失败：{err}"))?;
        let mut asr = factory.spawn_asr().map_err(|err| err.to_string())?;
        let mut result = Vec::new();
        while let Some(batch) = reader
            .next_batch()
            .map_err(|err| format!("解码音频失败：{err}"))?
        {
            for item in asr
                .transcribe_at(batch.start_ms, &batch.samples)
                .map_err(|err| err.to_string())?
            {
                if !item.text.trim().is_empty() {
                    result.push(SubtitleSegment {
                        start_ms: item.start_ms,
                        end_ms: item.end_ms,
                        source_text: item.text,
                        translated_text: None,
                        generation: 1,
                    });
                }
            }
        }
        result
    };

    if spec.bilingual || spec.input_srt.is_some() {
        let mut llm = factory.spawn_llm().map_err(|err| err.to_string())?;
        let report = translate_segments_sliding_window(
            &segments,
            &BatchTranslateConfig::default(),
            |lines, context, _glossary| {
                llm.translate_lines(TranslationRequest {
                    source_language: effective_source_language.clone(),
                    target_language: spec.target_language.clone(),
                    lines: lines.iter().map(|line| (*line).to_owned()).collect(),
                    context: context.iter().map(|line| (*line).to_owned()).collect(),
                    glossary: glossary.clone(),
                })
                .map_err(|err| err.to_string())
            },
        )
        .map_err(|err| format!("字幕批译失败：{err}"))?;
        segments = report.segments;
    }

    let mut index = SubtitleIndex::new();
    for segment in segments {
        let _ = index.insert(segment);
    }
    let subtitle = index.export_srt(spec.bilingual);
    let output_path = publish_srt_without_replace(&spec.input_video, &subtitle)
        .map_err(|err| format!("发布 SRT 失败：{err}"))?;
    Ok(format!("字幕已生成：{}", output_path.display()))
}

#[must_use]
pub const fn usage() -> &'static str {
    "用法：aoidos-echo-cli <sub <video> [--srt <input.srt>] [--glossary <json>] [--bilingual|--mono] [--asr-worker <path>] [--llm-worker <path>] [--asr-model <path>] [--vad-model <path>] [--llm-model <path>] [--source-language <code|auto>] [--target-language <code>] [--cpu] [--gpu-layers <integer>] | models [download <id> [--mirror hf|hf-mirror|modelscope|<http(s)-base-or-template>] [--dir <path>]] | --version | --help>"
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
