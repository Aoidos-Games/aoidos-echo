# 持续集成（规划）

CI 复用[Cargo 工具链](toolchain.md)，共享 `aoidos-sdk` 锁定清单、工具链版本与锁文件。

| 工作流 / 触发 | 规划检查 |
| --- | --- |
| `ci.yml`（PR、主分支推送） | 顶层 `paths-ignore` 跳过纯 Markdown 与根目录 `LICENSE`。执行 `cargo format --check`、`cargo lint --check`、`cargo dependency-audit`、`cargo test --locked --workspace` 与 `echo-core` / `echo-ipc` 的条件 Miri 检查。 |
| `nightly.yml`（每日与手动触发） | 三平台矩阵（`ubuntu-24.04`、`windows-2025`、`macos-26`）拉取锁定 `aoidos-sdk`，运行全量测试、Rust 覆盖率与桌面无头/冒烟验证。 |
| `release.yml`（标签与受控发布） | 通过 `cargo xtask package` 生成 Windows MSI、Linux AppImage、macOS DMG（附带 `THIRD_PARTY_LICENSES/`）与 `SHA256SUMS`，在 checkout 外验证启动与降级路径后发布。 |

- 纯文档 PR 通过 `paths-ignore` 直接跳过重型构建作业。
- CI 缓存按目标平台、Rust 工具链、`Cargo.lock` 与 `aoidos-sdk` 清单摘要分键；Workflow 默认只读权限，安全问题报告见 [SECURITY.md](../../SECURITY.md)。
