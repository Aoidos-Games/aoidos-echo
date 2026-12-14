# Cargo 工具链

## Workspace 约定

- 根目录使用 Rust 2024、显式 `resolver = "3"`、`default-members = ["crates/echo-app"]`、共享 lint（`unsafe_code = "forbid"`、`warnings = "deny"`、`clippy::expect_used = "deny"`、`clippy::unwrap_used = "deny"`，仅 `echo-app` 对 `slint::include_modules!()` 生成模块局部放行）与一份 `Cargo.lock`。
- 使用 `rust-toolchain.toml` 固定 Rust `1.100.1`、`rustfmt` 与 `clippy`。
- 根 `.cargo/config.toml` 以别名分发至 `xtask` 与应用二进制，所有工程调度命令由纯 Rust `xtask`（复用 `aoidos-kit::aoidos-xtask`）执行。

## Cargo 入口

命令均从仓库根运行：

| 入口 | 语义 | 状态 |
| --- | --- | --- |
| `cargo echo [-- <视频路径>]` | 默认检查托管媒体 SDK 的锁快照。显式指定 SDK 路径时由调用方保证 v1 时间基准兼容。配置链接和运行库目录后启动原生桌面播放器。`models`、`--version` 和 `--help` 支持无 SDK 运行，`sub` 在媒体 SDK 可用时启用原生媒体。 | 已实现 |
| `cargo run [--features native-media]` | 直接运行桌面开发构建。默认构建支持无 SDK 的界面开发和测试。开启 `native-media` 后需提供[原生 SDK 环境](../architecture/ai-pipeline/README.md#运行离线推理)。 | 已实现 |
| `cargo echo-cli [args]` | 运行独立零 GUI 无头二进制 `aoidos-echo-cli`。 | 已实现 |
| `cargo xtask fetch-sdk [--target <t>] [--package <name>] [--from-file <path> \| --base-url <url>] [--cache-dir <dir>]` | 校验 `sdk-lock.toml`（含 `abi_major`）及归档 SHA-256，安装到 `.toolchain/sdk/<target>/`。无参数只检查当前平台媒体锁。指定包名时按[组件依赖](dependencies.md#aoidos-sdk-预编译产物消费约定)安装。离线安装用 `--from-file` 指向按原名保存的归档目录，单组件也接受文件，不能与下载源或缓存参数混用。指定缓存目录时，先校验已有归档，摘要不符则重新下载。同一缓存归档和同一安装目标分别互斥，单个组件的下载与缓存锁等待共用 15 分钟。 | 已实现 |
| `cargo format [--check]` | 运行 `cargo fmt` 检查或格式化 Rust 源码。 | 已实现 |
| `cargo lint [clippy\|layering] --check` | 执行分层依赖校验与全目标 Clippy（`-D warnings`）检查。 | 已实现 |
| `cargo test-plan [--json] [--base <ref>]` | 查看本地 L1、L2 和合并包列表，可输出 JSON。`cargo test-plan --ci` 从标准输入逐行读取路径，输出 L1、L2 和合并包列表。`--ci --force-full` 强制全量。 | 已实现 |
| `cargo verify-changed [--base <ref>]` | 无变更或纯文档时跳过。先检查格式与分层，再按[分级计划](ci.md)依次执行各级 Clippy 和测试，失败即停。全量回退与 `cargo quality` 共用执行逻辑。 | 已实现 |
| `cargo test-rust <包名...>` 或 `cargo test-rust --workspace` | 锁定依赖检查 benches 并运行测试。按 Cargo 元数据对有可选功能且未声明 native-media 的包追加全部 feature 测试。 | 已实现 |
| `cargo lint clippy --package <包名> --check` | 仅检查指定包。Clippy 对启用可选功能的包追加全部 feature 检查。 | 已实现 |
| `cargo test --locked --workspace` | 运行 workspace 全部单元测试与文档测试。 | 已实现 |
| `cargo quality` | 聚合只读格式、分层检查、Clippy、全量测试与 Git hooks 编译检查。 | 已实现 |
| `cargo ub-check` | 使用 Miri 检查 L1–L4 全部纯 Rust crate（`echo-core`、`echo-ipc`、`echo-media`、`echo-audio`、`echo-render`、`echo-models`、`echo-inference`、`echo-cli`）。 | 已实现 |
| `cargo dependency-audit` | 运行 `cargo-deny` 审计公告、GPLv3 兼容许可证与依赖来源。 | 已实现 |
| `cargo hooks <install\|check>` | 编译并启用本地原生 Rust Git hooks（`echo-git-hook`）。 | 已实现 |
| `cargo xtask package [--target <t>] [--out-dir <dir>]` | 在本机按锁定 SDK 构建桌面发行目录和独立 CLI 发行目录，汇集运行库、Sidecar、许可证与校验清单。启动器与 Worker 自检各限时 60 秒。发布前复核输出目录归属。原生安装包由[发布工作流](ci.md)组装。 | 已实现 |

项目本地缓存约定遵循 Aoidos-Games 统一设计：可将 `CARGO_HOME` 与 `RUSTUP_HOME` 指向 `.toolchain/cargo/` 与 `.toolchain/rustup/`，确保本机与 CI 环境隔离可复现。
