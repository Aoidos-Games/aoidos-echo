# aoidos-echo

`aoidos-echo` 是 Aoidos-Games 组织的离线 AI 字幕视频播放器，基于 Rust、Slint、`wgpu` 与一期 `libass` 构建，提供跨平台硬件加速视频播放、特效 ASS/SSA 与交互式双语字幕分层渲染、边播边算 + 批处理混合字幕调度、SQLite WAL 缓存与 `.srt` 自动落盘，以及双形态无头 CLI（`aoidos-echo sub ...` 与零 GUI 独立二进制 `aoidos-echo-cli`）。

本项目采用三仓解耦模式：本仓库负责播放器本体、CLI 与桌面端交互（GPLv3），跨平台 LGPL FFmpeg + ISC `libass`、`ggml` 动态后端与双独立 AI Worker（`aoidos-asr-worker`、`aoidos-llm-worker`）由 `Aoidos-Games/aoidos-sdk`（Apache-2.0）预编译分发（通过 `sdk-lock.toml` 锁定），组织级纯 Rust 跨平台基础能力由 `Aoidos-Games/aoidos-kit`（Apache-2.0）提供。

> 当前已完成 10 crate Cargo Workspace、Slint（`winit` + `FemtoVG`）模块化桌面窗口、双形态无头 CLI、英文锚点多语言表（`en` / `zh-Hans` / `zh-Hant`）、`fetch-sdk` SHA-256 校验与 `aoidos-sdk` 双 C++20 Sidecar 二进制帧 IPC 联调；后续任务见[任务索引](ai-docs/task-index.md)。

## 快速开始

```bash
cargo xtask fetch-sdk --package media  # 安装本平台锁定的原生媒体运行时
cargo echo -- movie.mkv     # 启动桌面播放器并打开本地视频
cargo echo models           # 查看显存分级推荐与专用翻译模型预设
cargo echo-cli models download whisper-small-q5_1  # 下载指定模型，重跑同一命令可续传
cargo echo-cli --version    # 运行独立零 GUI 无头二进制
cargo test-plan             # 查看 L1 直接变更包和 L2 下游包
cargo verify-changed        # 按级验证本地变更
cargo test-rust echo-ipc    # 按包运行锁定测试
cargo quality               # 格式、分层、Clippy、全量单测与 Git hooks 验证
```

从 SDK v0.1.x 升级时，请重新安装媒体和两个 Worker。SDK v1.0.0 按组件发布，原有包名仍可用于[组合安装](ai-docs/standards/dependencies.md#aoidos-sdk-预编译产物消费约定)。

使用 `native-media` 构建时，两个 CLI 入口均可对视频生成双语字幕。先按[原生 SDK 与模型配置](ai-docs/architecture/ai-pipeline/README.md#运行离线推理)安装媒体库、独立 Worker 和模型。

| 入口 | 内容 |
| --- | --- |
| [架构设计](ai-docs/architecture/README.md) | 产品定位、双进程隔离架构、音视频管线、渲染与 AI 字幕契约 |
| [工程规范](ai-docs/standards/README.md) | 依赖管理、分层检查、Rust 规范、测试、评审与 CI |
| [任务索引](ai-docs/task-index.md) | 分阶段实施顺序与验收标准 |
| [仓库协作指南](AGENTS.md) | 在仓库中工作时的文档入口和变更约定 |
| [GNU General Public License v3.0](LICENSE) | 仓库许可证（`GPL-3.0-only`，Copyright (C) 2026 Aoidos Games） |
