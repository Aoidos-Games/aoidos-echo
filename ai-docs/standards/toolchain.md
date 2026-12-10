# Cargo 工具链

## Workspace 约定（规划）

- 根目录使用 Rust 2024、显式 `resolver = "3"`、共享 lint（`unsafe_code = "forbid"`、`warnings = "deny"`、`clippy::expect_used = "deny"`、`clippy::unwrap_used = "deny"`）与一份 `Cargo.lock`。
- 使用 `rust-toolchain.toml` 固定 Rust 版本、`rustfmt` 与 `clippy`。
- 根 `.cargo/config.toml` 以别名分发至 `xtask`，所有调度命令由纯 Rust `xtask` 执行，避免维护多套 Shell/PowerShell 胶水脚本。

## 规划 Cargo 入口

命令均从仓库根运行（以下入口将在阶段一 Workspace 搭建后逐步落地）：

| 入口 | 语义 | 状态 |
| --- | --- | --- |
| `cargo xtask fetch-sdk [--target <triple>]` | 按 `sdk-lock.toml` 从 `aoidos-sdk` Release 拉取并校验 `media`（LGPL FFmpeg + ISC `libass`）、`ggml` 动态后端、`aoidos-asr-worker` 与 `aoidos-llm-worker` 至 `.toolchain/sdk/`。 | 规划 |
| `cargo format [--check]` | 运行 `cargo fmt` 检查或格式化 Rust 源码。 | 规划 |
| `cargo lint [clippy\|layering] --check` | 执行分层依赖校验与全目标 Clippy 检查。 | 规划 |
| `cargo test --locked --workspace` | 运行 workspace 单元测试与集成测试。 | 规划 |
| `cargo quality` | 聚合只读格式、分层检查、Clippy 与全量测试。 | 规划 |
| `cargo ub-check` | 使用固定 nightly 的 Miri 检查 `echo-core`、`echo-ipc` 与 `xtask` 的纯 Rust 单元测试。 | 规划 |
| `cargo dependency-audit` | 运行 `cargo-deny` 审计公告、许可证与依赖来源。 | 规划 |
| `cargo xtask package` | 组装目标平台的 DMG / MSI / AppImage 安装包（附带 `THIRD_PARTY_LICENSES/`）。 | 规划 |
| `cargo hooks install` | 编译并启用本地 Git hooks。 | 规划 |

项目本地缓存约定遵循 Aoidos-Games 统一设计：可将 `CARGO_HOME` 与 `RUSTUP_HOME` 指向 `.toolchain/cargo/` 与 `.toolchain/rustup/`，确保本机与 CI 环境隔离可复现。
