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
| 001 | [Workspace 骨架与 `xtask fetch-sdk`](task/001-workspace-and-sdk-fetch.md) | `done` | 无（`aoidos-sdk` 与 `aoidos-kit` 已就绪） | Cargo Workspace（含 `echo-core`/`echo-ipc`/`echo-media`/`echo-cli`/`echo-cli-bin`/`xtask`）、`sdk-lock.toml`、分层 lint、`fetch-sdk`、`deny.toml`、Git hooks 与基础 CI（随 PR #2 合入） |
| 002 | [基础播放器：音画同步与 Slint/wgpu/libass 桥接](task/002-media-playback-and-render.md) | `done` | 001 | `echo-audio`、`echo-render`（NV12/P010/ASS WGSL + RGBA8 合成）与 `echo-app`（`cargo run` 启动、`sub` 无头分发、`PlayerController` 与 `ui/main.slint`）（随 PR #3 合入） |
| 003 | [预读管线、双独立 Sidecar 合流与双形态 CLI](task/003-dual-demuxer-and-sidecar-ipc.md) | `done` | 002 | `echo-ipc::SidecarClient` 双进程托管、`echo-core` 快速指纹 / 术语表 / 字幕缓存序列化，并跑通与 `aoidos-sdk` 双 C++20 Worker 实机联调（随 PR #4 合入） |
| 004 | [模型管理、持久化与三端发布](task/004-models-persistence-and-release.md) | `done` | 003 | 新增 L2 `echo-models`（显存分级、多源镜像、滑动窗口批译与漂移回退、`.srt` 解析）、`models` CLI 子命令与 CI Rust/工具缓存（随 PR #5/#6 合入并接入 Slint 基础窗口） |
| 005 | [原生媒体播放闭环与真实音画驱动](task/005-native-media-playback-loop.md) | `in-progress` | 002 | 已完成 `fetch-sdk` SHA-256 校验/解压、30fps Slint `Image` 视频画布与双语字幕同步、英文锚点多语言表（`en`/`zh-Hans`/`zh-Hant`）及模块化 UI 拆解（PR #9–#13）；剩余真实 `cpal`/`wgpu`/`aoidos-media` 原生解码联调 |
| 006 | [AI 离线模型体系、多源下载器与双 Sidecar 真实推理](task/006-ai-models-and-sidecar-inference.md) | `planned` | 005 | 优先后端：Silero VAD + `whisper.cpp` + `llama.cpp`（Qwen2.5 分档 + 滑动窗口 + 术语表）、HTTP `Range` 断点续传下载器与实时/离线双通路合流 |
| 007 | [SQLite WAL 持久化缓存、BLAKE3 指纹与稳定性加固](task/007-sqlite-wal-persistence-and-stability.md) | `planned` | 006 | 优先后端：`blake3` 快速指纹、`rusqlite` WAL 三表持久化、Sidecar 自动重启退避守护与原生崩溃日志采集 |
| 008 | [Slint 视觉设计系统与原生毛玻璃窗口壳](task/008-slint-design-system-and-window-chrome.md) | `planned` | 005 | Slint 阶段 1：`tokens.slint` 设计体系、SVG 线性图标库、无边框原生毛玻璃窗口壳（Acrylic/Vibrancy）与精致欢迎投放页 |
| 009 | [Slint 影院级播控交互、时间轴预览与交互式双语字幕](task/009-slint-playback-controls-and-interactive-subtitles.md) | `planned` | 008 | Slint 阶段 2：自动隐藏悬浮毛玻璃播控栏、AI 字幕区间高亮时间轴、快捷键 OSD 与高颜值交互式双语字幕叠层 |
| 010 | [Slint 抽屉面板（模型中心、术语表、播放列表）与三端发版打包](task/010-slint-drawers-model-center-and-packaging.md) | `planned` | 006、007、009 | Slint 阶段 3 + 发版：滑出式播放列表/可视化模型中心/术语表抽屉，以及 MSI / DMG / AppImage 与独立 CLI 打包发布 |
