# aoidos-echo

`aoidos-echo` 是 Aoidos-Games 组织的离线 AI 字幕视频播放器，基于 Rust、Slint、`wgpu` 与一期 `libass` 构建，提供跨平台硬件加速视频播放、特效 ASS/SSA 与交互式双语字幕分层渲染、边播边算 + 批处理混合字幕调度、SQLite WAL 缓存与 `.srt` 自动落盘，以及双形态无头 CLI（`aoidos-echo sub ...` 与零 GUI 独立二进制 `aoidos-echo-cli`）。

本项目采用三仓解耦模式：本仓库负责播放器本体、CLI 与桌面端交互（GPLv3），跨平台 LGPL FFmpeg + ISC `libass`、`ggml` 动态后端与双独立 AI Worker（`aoidos-asr-worker`、`aoidos-llm-worker`）由 `Aoidos-Games/aoidos-sdk`（Apache-2.0）预编译分发（通过 `sdk-lock.toml` 锁定），组织级纯 Rust 跨平台基础能力由 `Aoidos-Games/aoidos-kit`（Apache-2.0）提供。

> 当前仓库处于**纯文档与架构规划阶段**，Cargo Workspace 与源码按[任务索引](ai-docs/task-index.md)分阶段落地。

| 入口 | 内容 |
| --- | --- |
| [架构设计](ai-docs/architecture/README.md) | 产品定位、双进程隔离架构、音视频管线、渲染与 AI 字幕契约 |
| [工程规范](ai-docs/standards/README.md) | 依赖管理、分层检查、Rust 规范、测试、评审与 CI |
| [任务索引](ai-docs/task-index.md) | 分阶段实施顺序与验收标准 |
| [仓库协作指南](AGENTS.md) | 在仓库中工作时的文档入口和变更约定 |
| [GNU General Public License v3.0](LICENSE) | 仓库许可证（`GPL-3.0-only`，Copyright (C) 2026 Aoidos Games） |
