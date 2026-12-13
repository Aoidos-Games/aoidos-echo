# 仓库协作指南

`aoidos-echo` 是 Aoidos-Games 组织的离线 AI 字幕视频播放器（Rust + Slint + `wgpu` + 一期 `libass`），采用“主播放器进程 + 双独立 AI 推理 Sidecar（`aoidos-asr-worker` 与 `aoidos-llm-worker`）”隔离架构、双解复用器、混合字幕调度器与双形态无头 CLI 设计。底层跨平台原生多媒体与 AI 运行时由 [`aoidos-sdk`](../aoidos-sdk/AGENTS.md) 预编译分发（通过 `sdk-lock.toml` 锁定），组织级纯 Rust 基础库由 [`aoidos-kit`](../aoidos-kit/AGENTS.md) 提供。当前实现状态见[任务索引](ai-docs/task-index.md)。

| 工作 | 入口 |
| --- | --- |
| 产品行为、双进程架构与子系统契约 | [架构总览](ai-docs/architecture/README.md) |
| 依赖版本、工作区和静态检查 | [工程规范](ai-docs/standards/README.md) |
| 新 crate、跨层接口和依赖边 | [分级依赖规范](ai-docs/standards/layering.md) |
| 实施、验证与独立评审 | [验证与评审](ai-docs/standards/validation-and-review.md) |
| 编写 Rust、Slint、WGSL 或公共接口 | [Rust](ai-docs/standards/rust.md)、[注释](ai-docs/standards/comments.md) |
| 提交、PR 与合并 | [提交规范](ai-docs/standards/commits.md) |
| 新任务与验收记录 | [任务索引](ai-docs/task-index.md)、[任务模板](ai-docs/task/_template.md) |

- 补充或扩展文档前，先查索引和相关篇目，找到该主题的权威文档。架构维护产品与系统契约，规范维护版本、许可和工具约定，任务记录进度和验证。技术事实优先引用与锁定版本匹配的官方资料。
- 发现重复内容时，先核对并合并到权威文档，删掉重复段落，其他位置保留必要的摘要并链接到原处。遇到相互冲突的描述，先依据实现、已记录的决策或上游文档核实，再同步受影响的引用。
- 文档长到难以定位或维护时，按主题或契约拆成专题页。原入口保留简短总览和索引，同时更新所有受影响的相对链接。
- 新任务使用 `ai-docs/task/NNN-kebab-case.md` 并登记在索引，采用下一个未使用的编号。任务记录受影响的契约、成功与失败路径、已运行的检查和结果。
- 主代理先确定接口契约、验收标准和文件归属，再按互不重叠的文件范围委派批量迁移或独立修复。按[独立评审流程](ai-docs/standards/validation-and-review.md#独立评审流程)选择相关领域并执行只读检查和独立终审。豁免须在任务中记录适用条件和验证结果。
- 第一方 Rust、Slint 与 WGSL 的解释性注释与文档注释用中文，命令、类型、API 和路径保留原标识符。具体写法见[注释规范](ai-docs/standards/comments.md)。
- 严守主进程与 Sidecar 进程隔离边界：禁止在主进程静态链接 `ggml`、`whisper.cpp` 或 `llama.cpp`；所有 AI 推理与动态后端加载隔离在 `aoidos-asr-worker` 与 `aoidos-llm-worker` 两个独立子进程中，通过 `stdin`/`stdout` 长度前缀二进制帧协议（`echo-ipc`）通信，`stderr` 专用于 JSON Lines 日志。
- 新增或升级依赖时按[依赖管理](ai-docs/standards/dependencies.md)核对标准库、`aoidos-kit`、已有依赖与 GPLv3 许可兼容性。原生 SDK 获取、格式化、静态检查与测试统一复用[工具链](ai-docs/standards/toolchain.md)的 Cargo 入口。
- 本仓库采用 [GNU General Public License v3.0](LICENSE)（`GPL-3.0-only`）。不得向 `aoidos-sdk` 或 `aoidos-kit` 回流 GPL 专属代码，确保上游基础仓库维持 Apache-2.0 协议边界。
