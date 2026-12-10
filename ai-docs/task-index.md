# 任务索引

按编号实施，开始任务前完成其依赖。新增任务按[模板](task/_template.md)登记。

## 状态约定

沿用组织统一任务状态词汇：

| 状态 | 含义 |
| --- | --- |
| `draft` | 缺少范围或验收条件，不能开始 |
| `planned` | 已编排，但依赖或其他明确的开始条件尚未满足 |
| `ready` | 可开始，尚无实现 |
| `in-progress` | 正在实施 |
| `implemented` | 仓库内验证已完成，外部验收待补 |
| `blocked` | 有具体阻塞和解除条件 |
| `done` | 验收完成且有证据 |
| `deferred` | 暂不排入 |
| `cancelled` | 已取消，保留编号与原因 |

## 任务队列

| 编号 | 任务 | 状态 | 依赖 | 交付 |
| --- | --- | --- | --- | --- |
| 001 | [Workspace 骨架与 `xtask fetch-sdk`](task/001-workspace-and-sdk-fetch.md) | `implemented` | 无（`aoidos-sdk` 与 `aoidos-kit` 已就绪） | Cargo Workspace（含 `echo-core`/`echo-ipc`/`echo-media`/`echo-cli`/`echo-cli-bin`/`xtask`）、`sdk-lock.toml`、分层 lint、`fetch-sdk`、`deny.toml`、Git hooks 与基础 CI（待 PR CI 验收） |
| 002 | [基础播放器：音画同步与 Slint/wgpu/libass 桥接](task/002-media-playback-and-render.md) | `planned` | 001 | `echo-core`、`echo-media`（消费 `aoidos-media`）、`echo-audio`、`echo-render` 与 Slint 基础界面、硬解自动降级、NV12/P010 + `libass` RGBA 渲染 |
| 003 | [预读管线、双独立 Sidecar 合流与双形态 CLI](task/003-dual-demuxer-and-sidecar-ipc.md) | `planned` | 002 | 双解复用器、`echo-ipc`（`stdin`/`stdout` 二进制帧 + `stderr` JSONL）、`aoidos-asr-worker` / `aoidos-llm-worker` 托管、Seek 抢占重置、`BLAKE3` + SQLite WAL、`.srt` 自动落盘与 `echo-cli` / `echo-cli-bin` |
| 004 | [模型管理、持久化与三端发布](task/004-models-persistence-and-release.md) | `planned` | 003 | `echo-models`（多源镜像 + HTTP `Range` 断点续传 + 显存分级）、JSON Glossary、外挂字幕离线翻译、毛玻璃动效打磨与 DMG/MSI/AppImage 打包 |
