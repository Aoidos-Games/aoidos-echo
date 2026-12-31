# Cargo 工具链

## Workspace 约定

- 根目录使用 Rust 2024、显式 `resolver = "3"`、`default-members = ["crates/echo-app"]`、共享 lint（`unsafe_code = "forbid"`、`warnings = "deny"`、`clippy::expect_used = "deny"`、`clippy::unwrap_used = "deny"`，仅 `echo-app` 对 `slint::include_modules!()` 生成模块局部放行）与一份 `Cargo.lock`。
- [rust-toolchain.toml](../../rust-toolchain.toml) 固定 [Rust 1.101.0](https://github.com/rust-lang/rust/blob/1.101.0/RELEASES.md#version-11010-2026-12-24)、`rustfmt` 和 `clippy`。全部成员继承工作区 `rust-version = "1.101"`。
- 根 [.cargo/config.toml](../../.cargo/config.toml) 将命令分发至应用和 `xtask`。Echo 在 [policy.rs](../../crates/xtask/src/policy.rs) 登记分层与选包规则，[checks.rs](../../crates/xtask/src/checks.rs) 复用 `yuki-xtask` 的锁定元数据、变更规划与命令执行器。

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
| `cargo test-plan [--json] [--base <ref>]` | 查看本地改动、L1、L2 和合并包列表。可输出 JSON。 | 已实现 |
| `cargo test-plan --ci [--base <ref> \| --force-full]` | 指定基线时读取基线至 HEAD 的已提交路径。省略参数时从标准输入逐行读取。输出 [CI](ci.md) 使用的包矩阵和检查开关。`--force-full` 强制全量。 | 已实现 |
| `cargo verify-changed [--base <ref>]` | 无变更或纯文档时跳过。先检查格式与分层，再按[分级计划](ci.md)依次执行各级 Clippy 和测试，失败即停。全量回退与 `cargo quality` 共用执行逻辑。 | 已实现 |
| `cargo test-rust <包名...>` 或 `cargo test-rust --workspace` | 锁定依赖检查 benches 并运行测试。按 Cargo 元数据对有可选功能且未声明 native-media 的包追加全部 feature 测试。 | 已实现 |
| `cargo lint clippy --package <包名> --check` | 仅检查指定包。Clippy 对启用可选功能的包追加全部 feature 检查。 | 已实现 |
| `cargo test --locked --workspace` | 运行 workspace 全部单元测试与文档测试。 | 已实现 |
| `cargo quality` | 聚合只读格式、分层检查、Clippy、全量测试与 Git hooks 编译检查。 | 已实现 |
| `cargo provision --miri [--cache-info]` | 准备 Kit 锁定的 nightly 和 Miri。`--cache-info` 仅打印隔离工具链的缓存键和相对目录。 | 已实现 |
| `cargo ub-check [--isolated] [--quick] [--packages=<pkg,...>]` | 默认使用共享环境、完整夹具和八个 L1–L4 库。`--isolated` 使用仓库内的 `.toolchain/miri/rustup`。`--quick` 仅缩小特定测试夹具。`--packages` 以逗号分隔库名，空项、重复项及未登记的包在启动前报错。 | 已实现 |
| `cargo dependency-audit` | 运行 `cargo-deny` 审计公告、GPLv3 兼容许可证与依赖来源。 | 已实现 |
| `cargo hooks <install\|check>` | 编译并启用本地原生 Rust Git hooks（`echo-git-hook`）。 | 已实现 |
| `cargo xtask package [--target <t>] [--out-dir <dir>]` | 在本机按锁定 SDK 构建桌面发行目录和独立 CLI 发行目录，汇集运行库、Sidecar、许可证与校验清单。启动器与 Worker 自检各限时 60 秒。[发布前复核目录归属并支持失败恢复](#发行目录切换)。原生安装包由[发布工作流](ci.md)组装。 | 已实现 |

项目本地缓存约定遵循 Aoidos-Games 统一设计：可将 `CARGO_HOME` 与 `RUSTUP_HOME` 指向 `.toolchain/cargo/` 与 `.toolchain/rustup/`，确保本机与 CI 环境隔离可复现。

## 发行目录切换

GUI 和独立 CLI 分别构建，以免 Cargo 合并功能。两者共用运行库和许可证的准备步骤，复制后独立写入启动器与实际程序。仅在多个注册表均已解包同名同版本依赖时，使用 `Cargo.lock` 对应的 `.crate` 缓存归档区分许可来源。锁文件同时包含多个同名同版本的注册表依赖时拒绝打包，避免覆盖许可证。每个入口和两个 Worker 均须自检通过。`SHA256SUMS` 按相对路径排序，排除根目录中的 `SHA256SUMS` 及 `PACKAGE_TARGET`。Unix 动态库可使用指向包内文件的相对符号链接，清单按链接名校验文件内容。目录链接、断链、绝对链接与包外目标会中止打包。桌面清单可与 CLI 准备并行，两份都完成后再发布。

Windows 发行包把媒体 DLL 放在实际程序所在的 `bin/`，启动器将该目录写入 `AOIDOS_SDK_MEDIA_LIB_DIR` 并置于子进程 `PATH` 首位。`sdk/` 保留媒体清单和许可，两个 Worker 各自使用对应的 SDK 后端。打包只在 Windows 运行库的 `bin/` 和 `lib/` 中排除 `.lib`，模型、清单、许可证和开发用 SDK 不变。启动器的临时源码和 PDB 不进入发行目录。

打包同时持有仓库构建锁和输出父目录的 `.aoidos-echo-package.lock`。后者在退出后保留。同一父目录内的打包任务互斥，避免一个检出把另一个检出的恢复目录当作发布目标。打包前和切换前均检查生成标记，拒绝覆盖其他目录。

切换时短暂将旧包移到 `<目录名>.aoidos-echo-previous/previous`。候选目录发布失败时恢复旧包。进程中断后，下一次运行只在目标缺失、恢复记录对应当前目录且旧包标记有效时恢复。两份目录并存、恢复位置被占用或归属不明时，保留现场并报告路径。
