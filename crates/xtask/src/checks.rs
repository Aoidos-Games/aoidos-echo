//! 用同一份工作区元数据和 Kit 规划结果调度本地全量与增量验证。

use std::collections::HashSet;
use std::io::{BufRead, Write};

use serde_json::Value;
use yuki_xtask::metadata::{self, WorkspaceMetadata, required_array, required_string};
use yuki_xtask::paths::Project;
use yuki_xtask::test_scope::{self, ChangePlan};
use yuki_xtask::{Result, hooks, layering, run_clippy_locked, run_format, run_rust_tests_locked};

use crate::policy::{CI_POLICY, HOOK_BINARY, LAYERING_POLICY, XTASK_PACKAGE};

#[derive(Default)]
pub(super) struct Checks {
    features: Vec<String>,
    portable: Vec<String>,
}

impl Checks {
    pub(super) fn load(project: &Project) -> Result<Self> {
        Self::from_metadata(&metadata::load_raw_locked(project, "--no-deps")?)
    }

    pub(super) fn validated(project: &Project) -> Result<Self> {
        let metadata = metadata::load_resolved_locked(project)?;
        let workspace = metadata::parse_workspace_metadata(&metadata)?;
        Self::validate(&workspace, &metadata)
    }

    fn validate(workspace: &WorkspaceMetadata, resolved: &Value) -> Result<Self> {
        crate::policy::validate_native_boundaries(workspace)?;
        layering::validate_metadata_with_resolved(workspace, resolved, &LAYERING_POLICY)?;
        Self::from_metadata(resolved)
    }

    fn from_metadata(metadata: &Value) -> Result<Self> {
        // 完整解析图还包含同名第三方包，按 Cargo ID 精确筛选工作区成员。
        let members = required_array(metadata, "workspace_members")?
            .iter()
            .map(|id| id.as_str().ok_or("无效的工作区成员 ID"))
            .collect::<std::result::Result<HashSet<_>, _>>()?;
        let mut checks = Self::default();
        for package in required_array(metadata, "packages")? {
            if !members.contains(required_string(package, "id")?) {
                continue;
            }
            let name = required_string(package, "name")?;
            let features = package["features"]
                .as_object()
                .ok_or("Cargo 元数据缺少 features")?;
            if features.keys().any(|key| key != "default") {
                checks.features.push(name.to_owned());
                // Clippy 无需链接 SDK。原生媒体测试在 Nightly 安装组件后执行。
                if !features.contains_key("native-media") {
                    checks.portable.push(name.to_owned());
                }
            }
        }
        // --no-deps 与解析全图时的包顺序不同，保持单独检查与全量验证的执行顺序一致。
        checks.features.sort_unstable();
        checks.portable.sort_unstable();
        Ok(checks)
    }

    pub(super) fn clippy(&self, project: &Project, packages: &[String]) -> Result {
        let features = self.features.iter().map(String::as_str).collect::<Vec<_>>();
        run_clippy_locked(project, packages, &features)
    }

    pub(super) fn test(&self, project: &Project, packages: &[String]) -> Result {
        let features = self.portable.iter().map(String::as_str).collect::<Vec<_>>();
        run_rust_tests_locked(project, packages, &features)
    }
}

/// 保留标准输入供本地脚本使用。Actions 直接比较两个已提交的树，避免路径中的换行被误分割。
pub(super) fn print_ci(
    project: &Project,
    args: &[String],
    input: impl BufRead,
    mut output: impl Write,
) -> Result {
    let paths = match args {
        [] => input
            .lines()
            .filter(|line| !matches!(line, Ok(s) if s.is_empty()))
            .collect::<std::io::Result<Vec<_>>>()?,
        [flag] if flag == "--force-full" => Vec::new(),
        _ => {
            let base = crate::parse_base_flag(args)?.ok_or("缺少 CI 基线")?;
            test_scope::collect_diff_paths(project, base, "HEAD").unwrap_or_else(|error| {
                eprintln!("无法读取基线，执行全量检查：{error}");
                Vec::new()
            })
        }
    };
    // 无法确定基线或 CI 差异为空时，Kit 的安全回退会将所有成员放入 L2。
    let plan = CI_POLICY.write_ci_plan(project, &paths, false, &mut output)?;
    let miri = CI_POLICY
        .miri_packages
        .iter()
        .copied()
        .filter(|name| plan.packages.contains(*name))
        .collect::<Vec<_>>();
    writeln!(output, "miri_packages={}", miri.join(","))?;
    writeln!(output, "cli={}", plan.packages.contains("echo-cli-bin"))?;
    Ok(())
}

pub(super) fn print_local(project: &Project, base: Option<&str>, json: bool) -> Result {
    let (count, plan) = test_scope::with_prepared_changes(project, base, |changes| {
        Ok((changes.paths().len(), changes.plan()?))
    })?;
    if json {
        println!("{}", plan.to_json()?);
    } else {
        println!(
            "changed_files={count}\nfull_scope={}\ndocs_only={}\nhooks={}",
            plan.full_scope, plan.docs_only, plan.hooks
        );
        for (key, packages) in [
            ("packages", &plan.packages),
            ("packages_l1", &plan.packages_l1),
            ("packages_l2", &plan.packages_l2),
        ] {
            println!(
                "{key}={}",
                packages.iter().cloned().collect::<Vec<_>>().join(",")
            );
        }
    }
    Ok(())
}

pub(super) fn verify_changed(project: &Project, base: Option<&str>) -> Result {
    let selected = test_scope::with_prepared_changes(project, base, |changes| {
        let plan = changes.plan()?;
        if changes.paths().is_empty() || plan.docs_only {
            return Ok(None);
        }
        let checks = Checks::validate(changes.workspace(), changes.resolved())?;
        Ok(Some((checks, plan)))
    })?;
    let Some((checks, plan)) = selected else {
        println!("无代码变更，跳过增量验证。");
        return Ok(());
    };
    verify_selected(project, checks, Some(&plan))
}

pub(super) fn verify(project: &Project) -> Result {
    verify_selected(project, Checks::validated(project)?, None)
}

fn verify_selected(project: &Project, checks: Checks, plan: Option<&ChangePlan>) -> Result {
    run_format(project, true)?;
    if let Some(plan) = plan.filter(|p| !p.full_scope) {
        for (level, packages) in [("L1", &plan.packages_l1), ("L2", &plan.packages_l2)] {
            // Kit 将空包列表解释为整个工作区，因此必须在调度前跳过空层。
            if packages.is_empty() {
                continue;
            }
            let selected = packages.iter().cloned().collect::<Vec<_>>();
            println!("[xtask] {level} {}", selected.join(", "));
            checks.clippy(project, &selected)?;
            checks.test(project, &selected)?;
        }
        if !plan.hooks {
            return Ok(());
        }
    } else {
        checks.clippy(project, &[])?;
        checks.test(project, &[])?;
    }
    hooks::check_build(project, XTASK_PACKAGE, HOOK_BINARY, true)
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;

    #[test]
    fn local_clean_checkout_skips_both_levels_and_ipc_selects_consumers() -> Result {
        let project = Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?;
        let resolved = metadata::load_resolved_locked(&project)?;
        let workspace = metadata::parse_workspace_metadata(&resolved)?;
        let plan = |paths: &[String]| {
            test_scope::plan_for_paths_with_resolved(paths, &workspace, project.root(), &resolved)
        };
        let empty = plan(&[])?;
        assert!(!empty.full_scope);
        assert!(empty.packages.is_empty());
        let ipc = plan(&["crates/echo-ipc/src/client.rs".into()])?;
        assert_eq!(ipc.packages_l1, ["echo-ipc".to_owned()].into());
        assert!(ipc.packages_l2.contains("echo-app"));
        assert!(!ipc.packages_l2.contains("echo-ipc"));
        Ok(())
    }

    #[test]
    fn desktop_cannot_link_an_aliased_inference_library() -> Result {
        let project = Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?;
        let mut workspace = WorkspaceMetadata::load_no_deps_locked(&project)?;
        let app_index = workspace
            .packages
            .iter()
            .position(|pkg| pkg.name == "echo-app")
            .ok_or("缺少桌面包")?;
        for name in [
            "llama-cpp-sys-2",
            "llama_cpp",
            "whisper_rs_sys",
            "ggml",
            "skia-safe",
        ] {
            let dep = workspace.packages[app_index]
                .dependencies
                .first_mut()
                .ok_or("缺少桌面依赖")?;
            dep.rename = Some("local-ai".into());
            dep.optional = true;
            dep.name = name.into();
            let Err(error) = crate::policy::validate_native_boundaries(&workspace) else {
                return Err(format!("桌面包误接受了原生依赖 {name}").into());
            };
            assert_eq!(
                error.to_string(),
                format!("echo-app 禁止直接依赖 {name}，请核对原生库与进程隔离边界")
            );
        }
        Ok(())
    }

    #[test]
    fn only_the_desktop_can_use_ui_engines_at_rank_six() -> Result {
        let project = Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?;
        let workspace = WorkspaceMetadata::load_no_deps_locked(&project)?;
        let check = |member: &str, name: &str| -> Result {
            let mut graph = workspace.clone();
            let dep = graph
                .packages
                .iter_mut()
                .find(|pkg| pkg.name == member)
                .and_then(|pkg| pkg.dependencies.first_mut())
                .ok_or("缺少 L6 成员或依赖")?;
            dep.name = name.into();
            crate::policy::validate_native_boundaries(&graph)
        };
        for name in ["slint", "wgpu", "i-slint-core"] {
            check("echo-app", name)?;
            let Err(error) = check("xtask", name) else {
                return Err(format!("xtask 误接受了 UI 依赖 {name}").into());
            };
            assert_eq!(
                error.to_string(),
                format!("xtask 禁止直接依赖 UI 引擎 {name}")
            );
        }
        Ok(())
    }

    #[test]
    fn native_features_are_checked_without_linking_the_sdk() -> Result {
        let project = Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?;
        let checks = Checks::load(&project)?;
        let full = Checks::validated(&project)?;
        assert_eq!(checks.features, full.features);
        assert_eq!(checks.portable, full.portable);
        assert!(checks.features.iter().any(|p| p == "echo-media"));
        assert!(!checks.portable.iter().any(|p| p == "echo-media"));
        assert!(checks.portable.iter().any(|p| p == "echo-audio"));
        Ok(())
    }
}
