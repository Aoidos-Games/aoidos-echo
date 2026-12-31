//! 使用真实工作区依赖图检查 CI 的选包和回退行为。
#![cfg(not(miri))]

use std::io::Write;
use std::process::{Command, Stdio};

use yuki_xtask::Result;

fn plan(paths: &str, force: bool) -> Result<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_xtask"));
    command.args(["test-plan", "--ci"]);
    if force {
        command.arg("--force-full");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("缺少规划输入")?
        .write_all(paths.as_bytes())?;
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "规划失败：{}", output.status);
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn ipc_changes_include_transitive_consumers_only_in_l2() -> Result {
    let output = plan("crates/echo-ipc/src/lib.rs\nREADME.md\n", false)?;
    assert!(
        output.contains("miri=true\nmiri_packages=echo-ipc,echo-inference,echo-cli\ncli=true\n"),
        "{output}"
    );
    assert!(output.contains("full_scope=false\n"), "{output}");
    assert!(output.contains(r#"packages_l1=["echo-ipc"]"#), "{output}");
    assert!(
        output.contains(r#"packages_l2=["echo-app","echo-cli","echo-cli-bin","echo-inference"]"#),
        "{output}"
    );
    Ok(())
}

#[test]
fn empty_unknown_and_forced_plans_use_full_l2() -> Result {
    let mut expected: Vec<_> = yuki_xtask::metadata::WorkspaceMetadata::load_no_deps_locked(
        &yuki_xtask::paths::Project::from_xtask_manifest(env!("CARGO_MANIFEST_DIR"))?,
    )?
    .packages
    .into_iter()
    .map(|pkg| pkg.name)
    .collect();
    expected.sort();
    for (paths, force) in [("", false), ("sdk-lock.toml\n", false), ("", true)] {
        let output = plan(paths, force)?;
        assert!(output.contains("full_scope=true\n"), "{output}");
        assert!(output.contains("miri=true\n"), "{output}");
        assert!(output.contains("packages_l1=[]\n"), "{output}");
        let packages = output
            .lines()
            .find_map(|line| line.strip_prefix("packages="))
            .ok_or("缺少工作区包列表")?;
        assert_eq!(serde_json::from_str::<Vec<String>>(packages)?, expected);
        assert!(output.contains("miri_packages=echo-core,echo-ipc,echo-media,echo-audio,echo-render,echo-models,echo-inference,echo-cli\ncli=true\n"), "{output}");
        assert!(
            output.contains(&format!("packages_l2={packages}\n")),
            "{output}"
        );
    }
    Ok(())
}

#[test]
fn docs_skip_tests_and_external_hook_belongs_to_xtask() -> Result {
    let docs = plan("README.md\nLICENSE\n", false)?;
    assert!(docs.contains("docs_only=true\n"), "{docs}");
    assert!(docs.contains("packages=[]\n"), "{docs}");
    assert!(
        docs.contains("rust=false\nmiri=false\nmiri_packages=\ncli=false\n"),
        "{docs}"
    );
    let hook = plan(".githooks/hooks.rs\n", false)?;
    assert!(hook.contains("hooks=true\n"), "{hook}");
    assert!(hook.contains("rust=true\nmiri=false\n"), "{hook}");
    assert!(hook.contains(r#"packages_l1=["xtask"]"#), "{hook}");
    Ok(())
}

#[test]
fn desktop_skips_miri_and_mixed_edits_select_only_supported_libraries() -> Result {
    let gui = plan("crates/echo-app/src/main.rs\n", false)?;
    assert!(
        gui.contains("packages_l1=[\"echo-app\"]\npackages_l2=[]"),
        "{gui}"
    );
    assert!(
        gui.contains("rust=true\nmiri=false\nmiri_packages=\ncli=false\n"),
        "{gui}"
    );
    let mixed = plan(
        "crates/echo-app/src/main.rs\ncrates/echo-render/src/lib.rs\n",
        false,
    )?;
    assert!(
        mixed.contains("packages_l1=[\"echo-app\",\"echo-render\"]\npackages_l2=[]"),
        "{mixed}"
    );
    assert!(
        mixed.contains("miri=true\nmiri_packages=echo-render\ncli=false\n"),
        "{mixed}"
    );
    Ok(())
}

#[test]
fn missing_ci_base_falls_back_to_full_scope() -> Result {
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["test-plan", "--ci", "--base", "refs/missing/echo-base"])
        .output()?;
    assert!(output.status.success());
    let result = String::from_utf8(output.stdout)?;
    assert!(result.contains("full_scope=true\n"), "{result}");
    assert!(result.contains("miri=true\n"), "{result}");
    Ok(())
}

#[test]
fn malformed_selectors_fail_before_running_cargo() -> Result {
    for (args, message) in [
        (&["test-rust"][..], "用法"),
        (&["test-rust", "--workspace", "echo-app"], "未知工作区包"),
        (
            &["lint", "clippy", "--package", "*", "--check"],
            "未知工作区包",
        ),
        (&["test-plan", "--ci", "--base", "--force-full"], "未知参数"),
        (&["ub-check", "--quick", "--quick"], "重复"),
        (&["ub-check", "--packages="], "无效"),
        (&["ub-check", "--packages=echo-app"], "无效"),
        (&["ub-check", "--packages=echo-core,echo-core"], "重复"),
        (&["ub-check", "--packages=--packages=echo-media"], "无效"),
        (
            &["ub-check", "--packages=echo-ipc", "--packages=echo-cli"],
            "重复",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(args)
            .output()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "意外接受参数：{args:?}");
        assert!(stderr.contains(message), "{args:?}：{stderr}");
    }
    Ok(())
}
