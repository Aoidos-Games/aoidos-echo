//! 对照 Cargo 依赖锁检查共享 Action、选测门禁与缓存的接入顺序。

use yuki_xtask::Result;

const RUN_MIRI: &str = include_str!("../../../.github/actions/run-miri/action.yml");
const SETUP_RUST: &str = include_str!("../../../.github/actions/setup-rust/action.yml");
const SETUP_LINUX: &str = include_str!("../../../.github/actions/setup-linux-packages/action.yml");
const CI: &str = include_str!("../../../.github/workflows/ci.yml");
const NIGHTLY: &str = include_str!("../../../.github/workflows/nightly.yml");
const RELEASE: &str = include_str!("../../../.github/workflows/release.yml");

#[test]
fn cargo_and_all_kit_actions_share_the_same_revision() -> Result {
    let manifest = include_str!("../../../Cargo.toml").parse::<toml::Table>()?;
    let dependencies = &manifest["workspace"]["dependencies"];
    let rev = dependencies["yuki-xtask"]["rev"]
        .as_str()
        .ok_or("缺少 Kit 修订")?;
    assert_eq!(rev.len(), 40);
    assert!(rev.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(dependencies["yuki-perf"]["rev"].as_str(), Some(rev));
    let yuki_url = dependencies["yuki-xtask"]["git"]
        .as_str()
        .ok_or("缺少 Kit 地址")?;
    let lock = include_str!("../../../Cargo.lock").parse::<toml::Table>()?;
    let source = format!("git+{yuki_url}?rev={rev}#{rev}");
    for package in lock["package"].as_array().ok_or("缺少锁定依赖")? {
        if package["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("yuki-"))
        {
            assert_eq!(package["source"].as_str(), Some(source.as_str()));
        }
    }
    for workflow in [SETUP_RUST, SETUP_LINUX, CI, NIGHTLY, RUN_MIRI, RELEASE] {
        assert!(!workflow.contains("Aoidos-Games/aoidos-kit/.github/actions/"));
        for action in workflow
            .lines()
            .filter_map(|line| line.split_once("uses: ").map(|(_, value)| value.trim()))
        {
            if action.starts_with("Yuki-Nagori/yuki-kit/") {
                assert_eq!(
                    action.rsplit_once('@').map(|(_, sha)| sha),
                    Some(rev),
                    "{action}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn l2_waits_for_the_selected_l1_and_only_regular_prs_use_quick_miri() {
    assert!(CI.contains("cargo test-plan --ci --base \"$BASE_SHA\""));
    assert!(CI.contains("if: needs.scope.outputs.rust == 'true'"));
    assert!(
        CI.contains("needs.scope.outputs.packages_l1 == '[]' && needs.test-l1.result == 'skipped'")
    );
    assert!(CI.contains("if: needs.scope.outputs.miri == 'true'"));
    assert!(CI.contains("packages: ${{ needs.scope.outputs.miri_packages }}"));
    assert!(CI.contains("quick: ${{ github.event_name == 'pull_request' && 'true' || 'false' }}"));
    assert!(NIGHTLY.contains("uses: ./.github/actions/run-miri"));
    assert!(!NIGHTLY.contains("quick:"));
    assert!(RUN_MIRI.contains("flags=(--isolated)"));
    assert!(RUN_MIRI.contains("flags+=(\"--packages=$PACKAGES\")"));
    assert!(RUN_MIRI.contains("flags+=(--quick)"));
    assert!(!RUN_MIRI.contains("rust-sccache"));
}

#[test]
fn debug_cache_restores_before_tests_and_only_saves_after_success() -> Result {
    let (preflight, tests) = CI.split_once("\n  test-l1:").ok_or("缺少 L1")?;
    assert!(!preflight.contains("rust-sccache"));
    assert!(tests.contains("steps: &test-steps") && tests.contains("steps: *test-steps"));
    assert!(tests.contains("selection: ${{ matrix.package }}"));
    assert!(tests.contains("matrix.package == 'xtask' && 'xtask'"));
    assert!(tests.contains("matrix.package == 'echo-app' && 'workspace-app'"));
    assert!(tests.contains("matrix.package == 'xtask' && '32M'"));
    assert!(tests.contains("matrix.package == 'echo-app' && '256M' || '128M'"));
    assert!(NIGHTLY.contains("selection: workspace"));
    assert!(NIGHTLY.contains("size: 256M"));
    for workflow in [tests, NIGHTLY] {
        let (restore, save) = workflow
            .split_once("run: cargo test-rust ")
            .ok_or("缺少测试步骤")?;
        assert!(restore.contains("actions/rust-sccache@"));
        assert!(save.contains(
            "- if: success()\n        uses: Yuki-Nagori/yuki-kit/.github/actions/rust-sccache@"
        ));
        assert!(save.contains("key: ${{ steps.sccache.outputs.key }}"));
        assert!(save.contains("cache-hit: ${{ steps.sccache.outputs.cache-hit }}"));
    }
    assert!(!RELEASE.contains("rust-sccache"));
    Ok(())
}

#[test]
fn nightly_checks_output_pixels_then_desktop_with_a_time_limit() -> Result {
    let (_, smoke) = NIGHTLY
        .split_once("name: Smoke-test Slint")
        .ok_or("缺少桌面冒烟")?;
    let (setup, windows) = smoke
        .split_once("gpu_pixels_match_software -- --ignored")
        .ok_or("缺少离屏读回")?;
    assert!(setup.contains("timeout-minutes: 12"));
    assert!(windows.contains("desktop_slint_smoke -- --ignored"));
    assert!(windows.contains("desktop_automatic_fallback_smoke -- --ignored"));
    Ok(())
}
