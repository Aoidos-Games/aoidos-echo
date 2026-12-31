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
| 001 | [Workspace 骨架与 `xtask fetch-sdk`](task/001-workspace-and-sdk-fetch.md) | `done` | 无 | Cargo Workspace、分层检查、`fetch-sdk`、hooks 与基础 CI |
| 002 | [基础播放器：音画同步与 Slint/wgpu/libass 桥接](task/002-media-playback-and-render.md) | `done` | 001 | `echo-audio`、`echo-render` 与 `echo-app` 桌面/无头入口 |
| 003 | [预读管线、双独立 Sidecar 合流与双形态 CLI](task/003-dual-demuxer-and-sidecar-ipc.md) | `done` | 002 | 双 Sidecar IPC 托管、缓存/术语表核心与实机联调 |
| 004 | [模型管理、持久化与三端发布](task/004-models-persistence-and-release.md) | `done` | 003 | `echo-models` 专用翻译分档、`models` CLI 与 Slint 基础窗口 |
| 005 | [原生媒体播放闭环与真实音画驱动](task/005-native-media-playback-loop.md) | `implemented` | 002 | `v0.1.0` SDK 锁定、双解复用管线、`native-media` 链接与多语言界面 |
| 006 | [AI 离线模型体系、多源下载器与双 Sidecar 真实推理](task/006-ai-models-and-sidecar-inference.md) | `done` | 005 | 专用翻译模型体系、HTTP `Range` 下载器与双 Sidecar 真实推理 |
| 007 | [SQLite WAL 持久化缓存、BLAKE3 指纹与稳定性加固](task/007-sqlite-wal-persistence-and-stability.md) | `done` | 006 | BLAKE3 指纹、SQLite WAL 续算、Sidecar 超时重启与 SRT 导出 |
| 008 | [Slint 视觉设计系统与无边框窗口](task/008-slint-design-system-and-window-chrome.md) | `implemented` | 005 | `tokens.slint` 视觉体系、SVG 图标库、实底欢迎页与系统窗口交互 |
| 009 | [Slint 影院级播控交互、时间轴预览与交互式双语字幕](task/009-slint-playback-controls-and-interactive-subtitles.md) | `done` | 008 | 自动隐藏播控栏、字幕区间时间轴、快捷键 OSD 与交互式双语字幕 |
| 010 | [Slint 抽屉面板（模型中心、术语表、播放列表）与三端发版打包](task/010-slint-drawers-model-center-and-packaging.md) | `in-progress` | 006、007、009 | 滑出式抽屉（播放列表/模型中心/术语表）与三端打包发布 |
| 011 | [多核播放与推理调度](task/011-multicore-playback-and-inference.md) | `done` | 005、006 | 后台解码与有界队列、跨组件 CPU 预算、可复现的播放与推理基准 |
| 012 | [将通用窗口壳提取为 Kit 的可选 Slint 集成](task/012-kit-slint-window-integration.md) | `planned` | 008 | 通用窗口适配、默认关闭的 Slint 集成、Echo 消费迁移 |
| 013 | [Slint 主题变量与界面状态配色](task/013-slint-theme-tokens.md) | `done` | 009 | 统一界面颜色与控件状态，检查明暗画面和多档缩放 |
| 014 | [依次发布 aoidos-sdk 与 aoidos-echo v1.0.0](task/014-update-aoidos-sdk-v0-1-4.md) | `in-progress` | 005、006、016 | SDK 正式归档、Echo 版本锁定、原生体验复验与三端发布 |
| 015 | [桌面真实视频导入与离线 AI 字幕](task/015-desktop-video-import-and-live-ai-subtitles.md) | `implemented` | 006 | 真实文件播放、媒体打开失败反馈、首次 AI 配置与双语字幕端到端验收 |
| 016 | [离线 AI 使用全流程评审与修复](task/016-offline-ai-workflow-review.md) | `done` | 006、007、015 | 评审并修复模型、设置、采音、推理、缓存与字幕交付的用户路径 |
| 017 | [桌面全片翻译与缓存复用](task/017-full-video-translation.md) | `done` | 006、007、015 | 全片翻译入口、完整结果切换与重复点击复用 |
| 018 | [统一委派职责与独立评审条件](task/018-review-routing.md) | `done` | 无 | 区分验证与评审，明确子代理权限和豁免依据 |
| 019 | [SDK v1 组件安装与 Kit 分级测试](task/019-sdk-v1-and-layered-tests.md) | `implemented` | 001、018 | 运行时组合安装、缓存时间基准迁移与 L1/L2 测试 |
| 020 | [复用 Kit 的后台启动与文件锁](task/020-platform-reuse.md) | `implemented` | 019 | 复用进程、非阻塞锁、字幕换行和宿主打包接口 |
| 021 | [合并 Dependabot 更新并修复审计](task/021-dependabot-updates.md) | `implemented` | 020 | 发布工件、SDK 缓存、音频队列和 D-Bus 间接依赖 |
| 022 | [同步双 Kit、Rust 1.101 与分级 CI](task/022-kit-sync-and-performance.md) | `implemented` | 021 | 路径选测、Miri 快速模式、编译缓存和目录替换 |
| 023 | [复用发行包运行库和许可证，合并目录遍历](task/023-shared-package-runtime.md) | `implemented` | 022 | 独立入口、并行清单与失败恢复 |
| 024 | [限制 Worker 日志和请求分配，统一语音窗口边界](task/024-bounded-worker-io.md) | `implemented` | 023 | 有界日志、帧长度预检和 PCM 采样对齐 |
| 025 | [合并积压的最近播放记录并保留最新五项](task/025-recent-history-writes.md) | `implemented` | 024 | 有界待写路径、跨实例合并与失败恢复 |
| 026 | [复用界面语言包并减少播放列表移动](task/026-desktop-labels-and-playlist.md) | `implemented` | 025 | 按需加载词条、窗口标签映射和列表局部排序 |
| 027 | [缩小字幕窗口替换与逐帧显示的分配范围](task/027-subtitle-allocations.md) | `implemented` | 026 | 区间索引、借用查询、SRT 与下载诊断解析 |
| 028 | [复用视频合成资源并校验实际输出像素](task/028-frame-composition.md) | `implemented` | 027 | 共享视频平面、软件双缓冲、GPU 输入复用与回读 |
| 029 | [修复实时与全片字幕并发首开缓存](task/029-subtitle-cache-first-open.md) | `done` | 007 | WAL 切换限时重试、事务内版本复查和失败回滚 |
| 030 | [精简 Windows 运行库布局](task/030-windows-runtime-layout.md) | `done` | 023 | 媒体 DLL 单份放置、隔离 Worker 后端并去除链接输入 |
| 031 | [识别 Windows Vulkan 独显并修正设置页](task/031-windows-vulkan-detection.md) | `done` | 010、021 | 本机 AMD 独显、双显卡显存分级与后台探测 |
| 032 | [导出桌面整片双语字幕](task/032-export-full-translation.md) | `done` | 016、027 | 手动导出、原片时间轴、同名保护与结果反馈 |
