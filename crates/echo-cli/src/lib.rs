//! `echo-cli`：L3 共享无头批处理引擎。
//!
//! 同时服务 `aoidos-echo sub ...`（桌面二进制内置无头模式）与独立零 GUI 二进制 `aoidos-echo-cli`。
//! 严禁在本 crate 引入 `slint`、`wgpu` 或任何窗口系统依赖。

use std::path::PathBuf;

use echo_core::resolve_non_overwriting_srt_path;
use echo_ipc::{SidecarClient, WorkerKind};
use echo_media::DualDemuxConfig;
use echo_models::{HardwareProfile, ModelMirror, builtin_translation_presets, recommend_models};

/// 解析后的无头 CLI 指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Version,
    Help,
    Models,
    Sub(SubJobSpec),
}

/// 离线字幕生成批处理任务参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubJobSpec {
    pub input_video: PathBuf,
    pub output_srt: PathBuf,
    pub bilingual: bool,
    pub asr_worker: Option<PathBuf>,
    pub llm_worker: Option<PathBuf>,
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
        Some("models") => Ok(CliCommand::Models),
        Some("sub") => parse_sub_args(&tokens[1..], exists),
        Some(other) => Err(format!("未知子命令：{other}\n{}", usage())),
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
    Ok(CliCommand::Sub(SubJobSpec {
        input_video,
        output_srt,
        bilingual,
        asr_worker,
        llm_worker,
    }))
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
            let rec = recommend_models(&HardwareProfile {
                vram_mb: 8_192,
                system_ram_mb: 16_384,
                has_vulkan: true,
                has_metal: false,
                has_cuda: false,
            });
            let mut out = format!(
                "推荐档位：{:?}\n  ASR: {} ({})\n  翻译: {} ({})\n    说明：{}\n\n内置专用翻译模型预设：",
                rec.tier,
                rec.asr.id,
                rec.asr.download_url(&ModelMirror::HuggingFace),
                rec.llm.id,
                rec.llm.download_url(&ModelMirror::HuggingFace),
                rec.llm.license_note,
            );
            for preset in builtin_translation_presets() {
                out.push_str(&format!("\n  - {} | {}", preset.id, preset.license_note));
            }
            Ok(out)
        }
        CliCommand::Sub(spec) => {
            let _demux = DualDemuxConfig::default();
            let mut summary = format!(
                "已规划无头字幕任务：input={} output={} bilingual={}",
                spec.input_video.display(),
                spec.output_srt.display(),
                spec.bilingual
            );

            if let Some(asr_path) = &spec.asr_worker {
                let mut client = SidecarClient::spawn(WorkerKind::Asr, asr_path)
                    .map_err(|err| format!("启动 ASR Sidecar 失败：{err}"))?;
                let hello = client
                    .hello()
                    .map_err(|err| format!("ASR Sidecar 握手失败：{err}"))?;
                let _ = client
                    .ping(b"echo-cli")
                    .map_err(|err| format!("ASR Sidecar 心跳失败：{err}"))?;
                let pcm_reply = client
                    .send_audio_pcm_16k(&[0.0, 0.25, -0.25, 0.5])
                    .map_err(|err| format!("ASR Sidecar PCM 发送失败：{err}"))?;
                let _ = client.shutdown();
                summary.push_str(&format!("\n  asr_hello={hello}\n  asr_pcm={pcm_reply}"));
            }

            if let Some(llm_path) = &spec.llm_worker {
                let mut client = SidecarClient::spawn(WorkerKind::Llm, llm_path)
                    .map_err(|err| format!("启动 LLM Sidecar 失败：{err}"))?;
                let hello = client
                    .hello()
                    .map_err(|err| format!("LLM Sidecar 握手失败：{err}"))?;
                let trans_reply = client
                    .send_translate_batch(br#"{"lines":["hello"]}"#)
                    .map_err(|err| format!("LLM Sidecar 批译失败：{err}"))?;
                let _ = client.shutdown();
                summary.push_str(&format!("\n  llm_hello={hello}\n  llm_batch={trans_reply}"));
            }

            Ok(summary)
        }
    }
}

#[must_use]
pub const fn usage() -> &'static str {
    "用法：aoidos-echo-cli <sub <video> [--bilingual|--mono] [--asr-worker <path>] [--llm-worker <path>] | models | --version | --help>"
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
        assert!(execute(CliCommand::Sub(cmd)).is_ok());
    }

    #[test]
    fn rejects_unknown_subcommand_or_missing_input() {
        assert!(parse_args(["unknown"]).is_err());
        assert!(parse_args(["sub"]).is_err());
    }
}
