//! `aoidos-echo` 工作区开发调度入口（复用 `aoidos-xtask` 核心，并扩展 `fetch-sdk`）。

use std::env;
use std::fs;
use std::process::ExitCode;

use aoidos_media::{SdkLock, SdkRuntimeLayout, SdkTarget};
use aoidos_platform::host::HostOs;
use aoidos_xtask::diagnostics::{self, MiriSpec};
use aoidos_xtask::layering::{self, LayerSpec, LayeringPolicy};
use aoidos_xtask::paths::Project;
use aoidos_xtask::{Result, command, hooks, report_exit, run_clippy, run_format, test_scope};

const XTASK_PACKAGE: &str = "xtask";
const HOOK_BINARY: &str = "echo-git-hook";
const COVERAGE_BASELINE_PCT: f64 = 80.0;

// 与 ai-docs/standards/layering.md 的允许边一同维护。
const LAYERING_POLICY: LayeringPolicy = LayeringPolicy {
    layers: &[
        LayerSpec {
            package: "echo-core",
            rank: 1,
            allowed: &[],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-ipc",
            rank: 1,
            allowed: &[],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-media",
            rank: 2,
            allowed: &["echo-core"],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-audio",
            rank: 2,
            allowed: &["echo-core"],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-render",
            rank: 2,
            allowed: &["echo-core"],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-models",
            rank: 2,
            allowed: &["echo-core"],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-cli",
            rank: 3,
            allowed: &["echo-core", "echo-ipc", "echo-media", "echo-models"],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-app",
            rank: 4,
            allowed: &[
                "echo-core",
                "echo-ipc",
                "echo-media",
                "echo-audio",
                "echo-render",
                "echo-cli",
            ],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "echo-cli-bin",
            rank: 4,
            allowed: &["echo-cli"],
            zero_required_dependencies: false,
        },
        LayerSpec {
            package: "xtask",
            rank: 5,
            allowed: &[],
            zero_required_dependencies: false,
        },
    ],
    // L1-L3（含无头 CLI）严禁出现 GUI/渲染引擎与裸 C/C++ FFI 或静态 AI 推理库
    forbidden_engine_prefixes: &[
        "slint",
        "wgpu",
        "ffmpeg-next",
        "cxx",
        "ggml",
        "whisper-rs",
        "llama-cpp",
    ],
    max_engine_free_rank: 3,
    forbidden_product_prefixes: &["historia-"],
};

const MIRI_SPEC: MiriSpec<'static> = MiriSpec {
    lib_packages: &[
        "echo-core",
        "echo-ipc",
        "echo-media",
        "echo-audio",
        "echo-render",
        "echo-models",
        "echo-cli",
        "echo-app",
    ],
    bin_targets: &[],
};

fn main() -> ExitCode {
    report_exit(dispatch())
}

fn dispatch() -> Result {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let project = Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?;
    match args.first().map(String::as_str) {
        Some("format") => match &args[1..] {
            [] => run_format(&project, false),
            [flag] if flag == "--check" => run_format(&project, true),
            other => Err(format!("未知 format 参数：{other:?}\n{}", usage()).into()),
        },
        Some("lint") => match &args[1..] {
            [flag] if flag == "--check" => {
                layering::check(&project, &LAYERING_POLICY)?;
                run_clippy(&project, &[], true)
            }
            [scope, flag] if scope == "layering" && flag == "--check" => {
                layering::check(&project, &LAYERING_POLICY)
            }
            [scope, flag] if scope == "clippy" && flag == "--check" => {
                run_clippy(&project, &[], true)
            }
            other => Err(format!("未知 lint 参数：{other:?}\n{}", usage()).into()),
        },
        Some("quality") => {
            reject_extra_args("quality", &args[1..])?;
            run_format(&project, true)?;
            layering::check(&project, &LAYERING_POLICY)?;
            run_clippy(&project, &[], true)?;
            command::run(project.cargo().args(["test", "--workspace"]))?;
            hooks::check_build(&project, XTASK_PACKAGE, HOOK_BINARY, false)
        }
        Some("fetch-sdk") => fetch_sdk(&project, &args[1..]),
        Some("ub-check") => {
            reject_extra_args("ub-check", &args[1..])?;
            diagnostics::miri(&project, &MIRI_SPEC)
        }
        Some("coverage") => {
            reject_extra_args("coverage", &args[1..])?;
            diagnostics::coverage(&project, COVERAGE_BASELINE_PCT)
        }
        Some("dependency-audit") => {
            reject_extra_args("dependency-audit", &args[1..])?;
            diagnostics::dependency_audit(&project, "deny.toml")
        }
        Some("test-plan") => test_scope::print_plan(&project, parse_base_flag(&args[1..])?),
        Some("verify-changed") => test_scope::verify_changed(
            &project,
            parse_base_flag(&args[1..])?,
            &LAYERING_POLICY,
            XTASK_PACKAGE,
            HOOK_BINARY,
        ),
        Some("hooks") => match &args[1..] {
            [sub] if sub == "install" => {
                hooks::install(&project, XTASK_PACKAGE, HOOK_BINARY, false)
            }
            [sub] if sub == "check" => {
                hooks::check_build(&project, XTASK_PACKAGE, HOOK_BINARY, false)
            }
            other => Err(format!("未知 hooks 参数：{other:?}\n{}", usage()).into()),
        },
        _ => Err(usage().into()),
    }
}

fn fetch_sdk(project: &Project, args: &[String]) -> Result {
    let mut target_override: Option<&str> = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--target" => {
                let value = args
                    .get(idx + 1)
                    .ok_or("--target 需要指定目标平台（win-x64 / linux-x64 / macos-arm64）")?;
                target_override = Some(value.as_str());
                idx += 2;
            }
            other => return Err(format!("未知 fetch-sdk 参数：{other}").into()),
        }
    }

    let lock_path = project.root().join("sdk-lock.toml");
    let lock_text = fs::read_to_string(&lock_path)
        .map_err(|err| format!("读取 {} 失败：{err}", lock_path.display()))?;
    let lock = SdkLock::parse(&lock_text)?;

    let target = match target_override {
        Some(raw) => SdkTarget::parse(raw)?,
        None => SdkTarget::current().ok_or("当前宿主平台不在 aoidos-sdk 支持矩阵内")?,
    };
    let artifact = lock
        .media_for(target)
        .ok_or_else(|| format!("sdk-lock.toml 未声明目标 {} 的 media 产物", target.as_str()))?;

    let target_os = match target {
        SdkTarget::WinX64 => HostOs::Windows,
        SdkTarget::LinuxX64 => HostOs::Linux,
        SdkTarget::MacOsArm64 => HostOs::Macos,
    };
    let sdk_dir = project.root().join(".toolchain").join("sdk");
    let layout = SdkRuntimeLayout::new(&sdk_dir, target_os);
    println!(
        "[xtask] sdk-lock.toml 校验通过：sdk_version={} abi_major={} target={} archive={} sha256={} dest={}",
        lock.sdk_version,
        lock.abi_major,
        target.as_str(),
        artifact.filename,
        artifact.sha256,
        layout.sdk_root().display()
    );
    Ok(())
}

fn usage() -> &'static str {
    "用法：cargo <format|lint|quality|ub-check|coverage|dependency-audit|test-plan|verify-changed|hooks|xtask fetch-sdk>\n\
     - cargo format [--check]\n\
     - cargo lint [layering|clippy] --check\n\
     - cargo quality\n\
     - cargo xtask fetch-sdk [--target <win-x64|linux-x64|macos-arm64>]\n\
     - cargo ub-check\n\
     - cargo coverage\n\
     - cargo dependency-audit\n\
     - cargo test-plan [--base <ref>]\n\
     - cargo verify-changed [--base <ref>]\n\
     - cargo hooks <install|check>"
}

fn reject_extra_args(name: &str, args: &[String]) -> Result {
    if args.is_empty() {
        Ok(())
    } else {
        Err(format!("{name} 不接受额外参数：{args:?}").into())
    }
}

fn parse_base_flag(args: &[String]) -> Result<Option<&str>> {
    match args {
        [] => Ok(None),
        [flag, reference] if flag == "--base" => Ok(Some(reference.as_str())),
        _ => Err(format!("未知参数：{args:?}\n{}", usage()).into()),
    }
}
