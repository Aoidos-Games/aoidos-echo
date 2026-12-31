//! `aoidos-echo` 工作区开发调度入口（复用 `yuki-xtask` 核心，并扩展 `fetch-sdk`）。

mod checks;
mod desktop;
mod fetch_sdk;
mod miri;
mod package;
mod policy;
mod publish;

use std::env;
use std::io;
use std::process::ExitCode;

use checks::Checks;
use policy::{HOOK_BINARY, XTASK_PACKAGE, validate_packages};
use yuki_xtask::paths::Project;
use yuki_xtask::{Result, diagnostics, hooks, report_exit, run_format};

const COVERAGE_BASELINE_PCT: f64 = 80.0;

fn main() -> ExitCode {
    report_exit(dispatch())
}

fn dispatch() -> Result {
    let project = Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?;
    let mut args_os = env::args_os().skip(1).peekable();
    if args_os.next_if(|arg| arg == "desktop").is_some() {
        return desktop::run(&project, args_os);
    }
    let args = args_os
        .map(|arg| arg.into_string().map_err(|_| "参数需要有效的 UTF-8"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    match args.first().map(String::as_str) {
        Some("format") => match &args[1..] {
            [] => run_format(&project, false),
            [flag] if flag == "--check" => run_format(&project, true),
            other => Err(format!("未知 format 参数：{other:?}\n{}", usage()).into()),
        },
        Some("lint") => match &args[1..] {
            [flag] if flag == "--check" => Checks::validated(&project)?.clippy(&project, &[]),
            [scope, flag] if scope == "layering" && flag == "--check" => {
                Checks::validated(&project).map(|_| ())
            }
            [scope, flag] if scope == "clippy" && flag == "--check" => {
                Checks::load(&project)?.clippy(&project, &[])
            }
            [scope, option, package, flag]
                if scope == "clippy" && option == "--package" && flag == "--check" =>
            {
                let packages = std::slice::from_ref(package);
                validate_packages(packages)?;
                Checks::load(&project)?.clippy(&project, packages)
            }
            other => Err(format!("未知 lint 参数：{other:?}\n{}", usage()).into()),
        },
        Some("quality") => {
            reject_extra_args("quality", &args[1..])?;
            checks::verify(&project)
        }
        Some("fetch-sdk") => fetch_sdk::run(&project, &args[1..]),
        Some("package") => package::run(&project, &args[1..]),
        Some("ub-check") => miri::run(&project, &args[1..]),
        Some("provision") => miri::provision(&project, &args[1..]),
        Some("coverage") => {
            reject_extra_args("coverage", &args[1..])?;
            diagnostics::coverage(&project, COVERAGE_BASELINE_PCT)
        }
        Some("dependency-audit") => {
            reject_extra_args("dependency-audit", &args[1..])?;
            diagnostics::dependency_audit(&project, "deny.toml")
        }
        Some("test-plan") => match &args[1..] {
            [flag, rest @ ..] if flag == "--ci" => {
                checks::print_ci(&project, rest, io::stdin().lock(), io::stdout().lock())
            }
            [flag, rest @ ..] if flag == "--json" => {
                checks::print_local(&project, parse_base_flag(rest)?, true)
            }
            other => checks::print_local(&project, parse_base_flag(other)?, false),
        },
        Some("test-rust") => match &args[1..] {
            [flag] if flag == "--workspace" => Checks::load(&project)?.test(&project, &[]),
            [] => Err(usage().into()),
            packages => {
                validate_packages(packages)?;
                Checks::load(&project)?.test(&project, packages)
            }
        },
        Some("verify-changed") => checks::verify_changed(&project, parse_base_flag(&args[1..])?),
        Some("hooks") => match &args[1..] {
            [sub] if sub == "install" => hooks::install(&project, XTASK_PACKAGE, HOOK_BINARY, true),
            [sub] if sub == "check" => {
                hooks::check_build(&project, XTASK_PACKAGE, HOOK_BINARY, true)
            }
            other => Err(format!("未知 hooks 参数：{other:?}\n{}", usage()).into()),
        },
        _ => Err(usage().into()),
    }
}

fn usage() -> &'static str {
    "用法：cargo <format|lint|quality|provision|ub-check|coverage|dependency-audit|test-plan|test-rust|verify-changed|hooks|xtask fetch-sdk|package>\n\
     - cargo format [--check]\n\
     - cargo lint [layering|clippy [--package <pkg>]] --check\n\
     - cargo quality\n\
     - cargo echo [视频路径 | sub … | models … | --version]\n\
     - cargo xtask fetch-sdk [--target <win-x64|linux-x64|macos-arm64>] [--package <media|ggml|asr-worker|llm-worker|ggml-cuda>] [--from-file <path>|--base-url <url>] [--cache-dir <dir>]\n\
     - cargo xtask package [--target <win-x64|linux-x64|macos-arm64>] [--out-dir <path>]\n\
     - cargo provision --miri [--cache-info]\n\
     - cargo ub-check [--quick] [--isolated] [--packages=<pkg,...>]\n\
     - cargo coverage\n\
     - cargo dependency-audit\n\
     - cargo test-plan [--ci [--force-full | --base <ref>] | [--json] [--base <ref>]]\n\
     - cargo test-rust <--workspace | package ...>\n\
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
        [flag, reference]
            if flag == "--base" && !reference.trim().is_empty() && !reference.starts_with('-') =>
        {
            Ok(Some(reference.as_str()))
        }
        _ => Err(format!("未知参数：{args:?}\n{}", usage()).into()),
    }
}
