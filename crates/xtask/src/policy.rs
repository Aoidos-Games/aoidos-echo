//! Echo 的分层白名单、可解释执行的库和选包约束。

use yuki_xtask::Result;
use yuki_xtask::layering::{LayerSpec, LayeringPolicy};
use yuki_xtask::metadata::WorkspaceMetadata;
use yuki_xtask::test_scope::CiPolicy;

pub(super) const XTASK_PACKAGE: &str = "xtask";
pub(super) const HOOK_BINARY: &str = "echo-git-hook";

const fn layer(package: &'static str, rank: u8, allowed: &'static [&'static str]) -> LayerSpec {
    LayerSpec {
        package,
        rank,
        allowed,
        zero_required_dependencies: false,
    }
}

// 与 ai-docs/standards/layering.md 的允许边一同维护。
pub(super) const LAYERING_POLICY: LayeringPolicy = LayeringPolicy {
    layers: &[
        layer("echo-core", 1, &[]),
        layer("echo-ipc", 1, &[]),
        layer("echo-media", 2, &["echo-core"]),
        layer("echo-audio", 2, &["echo-core"]),
        layer("echo-render", 2, &["echo-core"]),
        layer("echo-models", 2, &["echo-core"]),
        layer(
            "echo-inference",
            3,
            &["echo-core", "echo-ipc", "echo-models"],
        ),
        layer(
            "echo-cli",
            4,
            &[
                "echo-core",
                "echo-ipc",
                "echo-inference",
                "echo-media",
                "echo-models",
            ],
        ),
        layer("echo-cli-bin", 5, &["echo-cli"]),
        layer(
            "echo-app",
            6,
            &[
                "echo-core",
                "echo-ipc",
                "echo-inference",
                "echo-media",
                "echo-audio",
                "echo-render",
                "echo-models",
                "echo-cli",
            ],
        ),
        layer(XTASK_PACKAGE, 6, &[]),
    ],
    forbidden_engine_prefixes: &["slint", "i-slint", "wgpu"],
    max_engine_free_rank: 5,
    forbidden_product_prefixes: &[],
};

// 桌面组合根可以使用 UI 引擎，但与其他层一样，不能绕过 Sidecar 和媒体 SDK。
// 使用 Cargo 给出的真实包名，依赖别名以及可选或平台特有声明也受约束。
pub(super) fn validate_native_boundaries(workspace: &WorkspaceMetadata) -> Result {
    for member in &workspace.packages {
        for dependency in &member.dependencies {
            let name = &dependency.name;
            let canonical = name.replace('_', "-");
            let matches = |prefix: &&str| {
                canonical
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-'))
            };
            // Kit 只按层级拦截 UI。L6 的工程工具也必须保持无窗口依赖。
            if member.name != "echo-app"
                && LAYERING_POLICY
                    .forbidden_engine_prefixes
                    .iter()
                    .any(matches)
            {
                return Err(format!("{} 禁止直接依赖 UI 引擎 {name}", member.name).into());
            }
            if [
                "ggml",
                "whisper-rs",
                "whisper-cpp",
                "llama-cpp",
                "cxx",
                "ffmpeg-next",
                "ffmpeg-sys",
                "libass-sys",
                "skia-safe",
                "skia-bindings",
            ]
            .iter()
            .any(matches)
            {
                return Err(format!(
                    "{} 禁止直接依赖 {name}，请核对原生库与进程隔离边界",
                    member.name
                )
                .into());
            }
        }
    }
    Ok(())
}

pub(super) const CI_POLICY: CiPolicy<'static> = CiPolicy {
    independent_paths: &[],
    miri_packages: &[
        "echo-core",
        "echo-ipc",
        "echo-media",
        "echo-audio",
        "echo-render",
        "echo-models",
        "echo-inference",
        "echo-cli",
    ],
};

pub(super) fn validate_packages(packages: &[String]) -> Result {
    for package in packages {
        if !LAYERING_POLICY
            .layers
            .iter()
            .any(|layer| layer.package == package)
        {
            return Err(format!("未知工作区包：{package}").into());
        }
    }
    Ok(())
}
