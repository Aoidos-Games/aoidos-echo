//! 用同一份工作区元数据和 Kit 规划结果调度本地全量与增量验证。

use std::io;

use aoidos_xtask::metadata::{load_raw_locked, required_array, required_string};
use aoidos_xtask::paths::Project;
use aoidos_xtask::test_scope::{self, ChangePlan};
use aoidos_xtask::{Result, hooks, layering, run_clippy_locked, run_format, run_rust_tests_locked};

use crate::{HOOK_BINARY, LAYERING_POLICY, XTASK_PACKAGE};

#[derive(Default)]
pub(super) struct Checks {
    features: Vec<String>,
    portable: Vec<String>,
}

impl Checks {
    pub(super) fn load(project: &Project) -> Result<Self> {
        let metadata = load_raw_locked(project, "--no-deps")?;
        let mut checks = Self::default();
        for package in required_array(&metadata, "packages")? {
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

fn local_plan(project: &Project, base: Option<&str>) -> Result<(usize, ChangePlan)> {
    let paths = test_scope::collect_changed_paths(project, base)?;
    plan_paths(project, &paths)
}

fn plan_paths(project: &Project, paths: &[String]) -> Result<(usize, ChangePlan)> {
    // CI 空输入可能是基线丢失，本地 Git 成功返回空集则可以跳过。
    if paths.is_empty() {
        return Ok((
            0,
            test_scope::plan_for_paths(
                paths,
                &aoidos_xtask::metadata::WorkspaceMetadata::load_no_deps_locked(project)?,
                project.root(),
            ),
        ));
    }
    let plan = test_scope::write_ci_plan(project, paths, false, io::sink())?;
    Ok((paths.len(), plan))
}

pub(super) fn print_local(project: &Project, base: Option<&str>, json: bool) -> Result {
    let (count, plan) = local_plan(project, base)?;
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
    let (count, plan) = local_plan(project, base)?;
    if count == 0 || plan.docs_only {
        println!("无代码变更，跳过增量验证。");
        return Ok(());
    }
    verify(project, Some(&plan))
}

pub(super) fn verify(project: &Project, plan: Option<&ChangePlan>) -> Result {
    run_format(project, true)?;
    layering::check_locked(project, &LAYERING_POLICY)?;
    let checks = Checks::load(project)?;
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
        let (_, empty) = plan_paths(&project, &[])?;
        assert!(!empty.full_scope);
        assert!(empty.packages.is_empty());
        let (_, ipc) = plan_paths(&project, &["crates/echo-ipc/src/client.rs".into()])?;
        assert_eq!(ipc.packages_l1, ["echo-ipc".to_owned()].into());
        assert!(ipc.packages_l2.contains("echo-app"));
        assert!(!ipc.packages_l2.contains("echo-ipc"));
        Ok(())
    }

    #[test]
    fn native_features_are_checked_without_linking_the_sdk() -> Result {
        let project = Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?;
        let checks = Checks::load(&project)?;
        assert!(checks.features.iter().any(|p| p == "echo-media"));
        assert!(!checks.portable.iter().any(|p| p == "echo-media"));
        assert!(checks.portable.iter().any(|p| p == "echo-audio"));
        Ok(())
    }
}
