# 持续集成

工作流共用[工具链](toolchain.md)、`Cargo.lock` 和 `sdk-lock.toml`。日常门禁提供 Linux 快速反馈，定时诊断负责多平台与原生环境验收。

| 工作流 | 触发与验收内容 |
| --- | --- |
| [CI](../../.github/workflows/ci.yml) | PR 与 `main` 的代码推送在 Ubuntu 执行格式、分层、Clippy、Git hooks、依赖审计、工作区和无头 CLI 检查。纯 Markdown 与根目录 `LICENSE` 改动跳过。 |
| [Nightly diagnostics](../../.github/workflows/nightly.yml) | 每天上海时间 02:37 运行全量诊断，可手动选全量或单个平台。Linux、Windows 和 macOS 分别下载并校验本平台 SDK，执行真实后台播放、FFmpeg/`libass` 链接和双 Worker IPC 生命周期回归。Linux 额外校验 CUDA 归档，并运行 Xvfb 窗口冒烟和 Miri。 |
| [Release packages](../../.github/workflows/release.yml) | 版本标签触发原生平台的 `cargo xtask package`，组装 Windows MSI、Linux AppImage、macOS arm64 DMG 和各平台的独立 CLI 包，汇总发布资产的 SHA-256。macOS 发行构建使用 `macos-26` 并检查 arm64 架构。 |

PR 如需验收可显式添加 `playback-acceptance` 标签。后续提交只重跑常规 Linux CI。需复验新提交时，可重新添加标签，或在默认分支登记该工作流后通过 Actions 手动选择 PR 工作分支和平台。

- **系统依赖**。Ubuntu 使用[基础 APT 清单](../../.github/ci/linux-apt-packages.txt)。需要窗口测试时额外使用 [Xvfb 与 Mesa 清单](../../.github/ci/linux-desktop-apt-packages.txt)。APT 使用 Runner 默认签名源，缓存命中后仍校验并安装所需版本。
- **发行兼容下限**。锁定的 SDK v0.1.3 在 macOS 标注最低部署版本 26.0，在 Linux 使用最高至 `GLIBC_2.38` 的符号。发布只获取媒体包及两份 Sidecar 包，后端运行库随各自 Sidecar 交付。
- **缓存**。Cargo 缓存按检查用途和 Runner 分开。SDK 原始归档按平台及锁文件摘要缓存，每次通过 `cargo xtask fetch-sdk --cache-dir` 校验和安装。日常检查无需下载原生归档。
- **验收口径**。三平台使用固定的合成媒体测试暂停、Seek、换片和释放后的重开。原生 Worker 检查握手、取消、退出和重启。Linux 窗口检查用 Xvfb 与 Mesa；控制器吞吐、物理音频设备和 GPU 性能的实测记入[任务 011](../task/011-multicore-playback-and-inference.md)。
- **权限**。常规验证工作流只读。发布工作流使用写入发行资产所需的权限。安全问题报告见 [SECURITY.md](../../SECURITY.md)。
