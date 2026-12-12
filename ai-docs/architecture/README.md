# 架构索引

`aoidos-echo` 是跨平台离线 AI 字幕视频播放器。架构契约按板块维护。各板块的 README 用于导航，具体规则放在所属专题，不绑定具体任务编号。实现状态统一见[任务索引](../task-index.md)。

| 板块 | 内容 |
| --- | --- |
| [产品](product/README.md) | 项目定位、双仓解耦边界与完整功能清单 |
| [基础架构](foundation/README.md) | 双进程隔离架构、Cargo Workspace 分层与依赖方向 |
| [媒体与音频](media/README.md) | 双解复用器、硬件解码自动降级与音频主时钟同步 |
| [渲染与界面](render/README.md) | Slint + `wgpu` 视频管线、色彩空间转换与交互式双语字幕 |
| [AI 管线与模型](ai-pipeline/README.md) | Sidecar IPC、Seek 抢占、显存自动分级、模型管理与字幕持久化 |
| [性能与并发](performance/README.md) | 多核优化优先级、播放与推理的 CPU 预算及性能验收 |
