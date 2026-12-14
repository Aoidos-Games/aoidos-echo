//! 使用真实工作区依赖图检查 CI 的选包和回退行为。
#![cfg(not(miri))]

use std::io::Write;
use std::process::{Command, Stdio};

use aoidos_xtask::Result;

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
    for (paths, force) in [("", false), ("sdk-lock.toml\n", false), ("", true)] {
        let output = plan(paths, force)?;
        assert!(output.contains("full_scope=true\n"), "{output}");
        assert!(output.contains("packages_l1=[]\n"), "{output}");
        let packages = output
            .lines()
            .find_map(|line| line.strip_prefix("packages="))
            .ok_or("缺少工作区包列表")?;
        assert!(packages.contains("\"xtask\""), "{output}");
        assert!(packages.contains("\"echo-app\""), "{output}");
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
    let hook = plan(".githooks/hooks.rs\n", false)?;
    assert!(hook.contains("hooks=true\n"), "{hook}");
    assert!(hook.contains(r#"packages_l1=["xtask"]"#), "{hook}");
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
        (&["test-plan", "--ci", "--base", "HEAD"], "未知参数"),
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
