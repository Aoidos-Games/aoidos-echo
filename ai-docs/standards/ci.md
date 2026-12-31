# 持续集成

工作流共用[工具链](toolchain.md)、`Cargo.lock` 和 `sdk-lock.toml`。日常门禁提供 Linux 快速反馈，定时诊断负责多平台与原生环境验收。

| 工作流 | 触发与验收内容 |
| --- | --- |
| [CI](../../.github/workflows/ci.yml) | PR 与 `main` 推送在 Ubuntu 按路径选择检查、L1/L2 测试与 Miri。纯 Markdown 与根目录 `LICENSE` 改动跳过。 |
| [Nightly diagnostics](../../.github/workflows/nightly.yml) | 每天上海时间 02:37 运行全量诊断，可手动选全量或单个平台。Linux、Windows 和 macOS 分别下载并校验本平台 SDK，执行真实后台播放、FFmpeg/`libass` 链接和双 Worker IPC 生命周期回归。Linux 额外校验 CUDA 归档，并运行 Xvfb 窗口冒烟和 Miri。 |
| [Release packages](../../.github/workflows/release.yml) | 版本标签触发原生平台的 `cargo xtask package`，组装 Windows MSI、Linux AppImage、macOS arm64 DMG 和各平台的独立 CLI 包，汇总发布资产的 SHA-256。macOS 发行构建使用 `macos-26` 并检查 arm64 架构。 |

## Windows 发行包验收

在 Windows x64 上先按[工具链](toolchain.md#发行目录切换)生成两份暂存树。发版作业将 WiX 5.0.2 安装到 Runner 临时目录。用 PowerShell 7.3 或更高版本执行[组装脚本](../../.github/ci/windows-package.ps1)，传入 `-Tag vX.Y.Z` 和 `-WixPath` 指向的 `wix.exe`。本地复验可用 `-StageDir` 指定暂存根目录，用 `-OutputDir` 指定未占用的成品目录（默认 `target/windows-release`），输出需位于两个暂存包之外。

[WiX 定义](../../.github/ci/windows-product.wxs)在 `Package` 内将桌面树直接纳入安装目录并内嵌 CAB。脚本通过 `msiexec /a` 管理解包，在单独的目录展开 CLI ZIP。逐项对照各自暂存树的文件数、相对路径和 SHA-256，再运行桌面包的 `--version`、CLI 的 `models` 及两包内两个 Worker 的 `--self-test`。管理解包限时 180 秒，单次入口和 Worker 检查各限时 60 秒。全部通过后在同卷一次移交成品目录，拒绝覆盖已有目录。任一失败均不进入上传步骤。每份压缩成品上限为 150 MiB，低于 50 MiB 时仅提示。这些命令验证入口和 Worker 自检。桌面播放与实际模型推理见[任务 015](../task/015-desktop-video-import-and-live-ai-subtitles.md#windows-本机复验)。管理解包不覆盖真实安装、升级或卸载验收。工作流的 15 分钟时限涵盖整个组装步骤。单独运行脚本时，WiX 构建本身没有超时。管理解包超时后尝试停止本次进程树，无法保证 Windows Installer 服务立即结束其工作。

## 按路径选择检查和测试

普通 PR 在合并引用上检出两层历史，`cargo test-plan --ci --base "$BASE_SHA"` 用 NUL 分隔的 Git 路径比较目标提交与合并结果。删除和重命名的旧路径也参与规划。`main` 推送、缺失基线、空差异、共享配置或未知路径回退到全工作区 L2。本地 `cargo verify-changed` 遇到干净工作树直接跳过。

- 命中 Rust 检查时执行格式、分层和依赖审计。更改 `xtask` 或 hooks 时编译 Git hooks，影响 `echo-cli-bin` 时检查独立 CLI。全量计划包含这两项。
- L1 并行测试直接修改的包。L2 并行测试其余直接和间接消费者，仅在 L1 成功或 L1 为空且跳过时启动。Clippy 并行检查两级的并集。测试顺序与[架构层级](layering.md)相互独立。
- Miri 只解释执行两级并集命中的[受支持库](../../crates/xtask/src/policy.rs)，未命中跳过。例如 `echo-ipc` 的改动还会检查 `echo-inference` 和 `echo-cli`，单改桌面或 hooks 则不运行 Miri。普通 PR 即使回退到全包也使用 `--quick`，缩小媒体指纹和合成解码音频夹具，保留测试目标与断言。
- `main` 推送及包含 Linux 的 Nightly 使用全库、完整夹具。Nightly 的各平台均运行工作区测试。隔离的 Miri 工具链与稳定版分开缓存。

PR 如需验收可显式添加 `playback-acceptance` 标签。后续提交只重跑常规 Linux CI。需复验新提交时，可重新添加标签，或在默认分支登记该工作流后通过 Actions 手动选择 PR 工作分支和平台。

- **系统依赖**。Ubuntu 使用[基础 APT 清单](../../.github/ci/linux-apt-packages.txt)。需要窗口测试时额外使用 [Xvfb 与 Mesa 清单](../../.github/ci/linux-desktop-apt-packages.txt)。本仓库合并所需清单后调用锁定版本的 Kit APT Action；Action 使用 Runner 默认签名源，下载失败时重试，随后离线安装。
- **发行兼容下限**。SDK v1.0.0 的 macOS arm64 组件声明最低版本 14.0。发行流程扫描应用、动态库、插件和 Worker 的 Mach-O 部署版本，以最高值填入应用声明。实际最低系统运行验收见[任务 014](../task/014-update-aoidos-sdk-v0-1-4.md)。
- **编译缓存**。CI 和 Nightly 在 Cargo 依赖恢复后启用 `yuki-kit` 的 `rust-sccache`。L1/L2 按包选择负载，`xtask` 使用 32 MiB 池，`echo-app` 使用单独的 256 MiB 池，其余 debug 包共用 128 MiB 池。Nightly 全工作区每个平台使用 256 MiB 池。Clippy、Miri 和 Release 不启用 sccache。
- **缓存恢复与保存**。快照键区分平台、架构、工具版本、构建模式、池和大小、作业与选包以及 Git 树。精确未命中时先尝试同作业同选包，再尝试同池。只有成功的 `main` 推送、定时或手动任务可保存新快照，PR 只读。SDK 归档按平台和锁文件摘要缓存，安装时仍用 `cargo xtask fetch-sdk --cache-dir` 校验。日常检查无需下载原生归档。
- **验收口径**。三平台使用固定的合成媒体测试暂停、Seek、换片和释放后的重开。原生 Worker 检查握手、取消、退出和重启。Linux 窗口检查用 Xvfb 与 Mesa；控制器吞吐、物理音频设备和 GPU 性能的实测记入[任务 011](../task/011-multicore-playback-and-inference.md)。
- **权限**。常规验证工作流只读。发布工作流使用写入发行资产所需的权限。安全问题报告见 [SECURITY.md](../../SECURITY.md)。
