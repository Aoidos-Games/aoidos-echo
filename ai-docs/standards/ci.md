# 持续集成

CI 复用[Cargo 工具链](toolchain.md)，共享 `sdk-lock.toml`、工具链版本（`rust-toolchain.toml`）与 `Cargo.lock`。

| 工作流 / 触发 | 检查内容与实现状态 |
| --- | --- |
| `ci.yml`（PR、主分支推送，**已落地**） | 顶层 `paths-ignore` 跳过纯 Markdown 与根目录 `LICENSE`。执行 `cargo format --check`、`cargo lint --check`、`cargo dependency-audit`、`cargo xtask verify-layering`、三平台（`ubuntu-24.04`、`windows-2025`、`macos-26`）`cargo test --locked --workspace` 与 Miri（覆盖 `echo-core`、`echo-ipc`、`echo-media`、`echo-audio`、`echo-render`、`echo-cli`、`echo-models`）。 |
| `nightly.yml`（两周定时与手动触发，规划） | 三平台矩阵拉取锁定 `aoidos-sdk`，运行带原生 FFmpeg/`libass` 与真实 Sidecar 的端到端集成测试与覆盖率统计。 |
| `release.yml`（标签与受控发布，规划） | 通过 `cargo xtask package` 生成 Windows MSI、Linux AppImage、macOS DMG（附带 `THIRD_PARTY_LICENSES/`）与 `SHA256SUMS`，在 checkout 外验证启动与降级路径后发布。 |

- **缓存策略**：`ci.yml` 使用 `Swatinem/rust-cache@v2` 缓存 Rust 依赖与构建产物，并对 `.toolchain/tools` 工具目录单独按 `runner.os` 与工具版本号缓存，减少 `cargo-deny` 重复构建。
- **Linux 系统依赖**：`ubuntu-24.04` 作业在编译 `echo-app`（Slint `winit` + `FemtoVG`）前安装 `libfontconfig1-dev` 与 `libxkbcommon-dev`。
- **文档快速路径与权限**：纯文档 PR 通过 `paths-ignore` 直接跳过重型构建作业；Workflow 默认只读权限，安全问题报告见 [SECURITY.md](../../SECURITY.md)。
