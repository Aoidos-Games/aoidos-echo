# 分级依赖规范

依赖从使用者指向提供者。每条 workspace 依赖边必须指向**严格更低**的等级，并出现在本页允许清单里。同级、反向和自依赖一律拒绝。沿路径等级严格下降，因此 workspace 依赖图构成有向无环图。模块职责见[分层与双进程架构](../architecture/foundation/layering.md)。

## Workspace 分级

| 等级 | 成员 | 允许直接依赖的 workspace 成员 | 外部能力边界 |
| --- | --- | --- | --- |
| L1 领域核心 | `echo-core` | 无 | 标准库与纯 Rust BLAKE3；承载播放状态机、主时钟、时间区间调度、快速指纹、术语表和语言表（`i18n/{en,zh-Hans,zh-Hant}.toml`），禁止引入媒体、数据库、GPU、音频设备或 Slint。 |
| L1 协议契约 | `echo-ipc` | 无 | `aoidos-platform`，承载 `stdin`/`stdout` 长度前缀二进制帧协议、原始 `f32` PCM 透传与 `SidecarClient` 双 Worker 子进程托管（含 Windows `CREATE_NO_WINDOW` 与 `stderr` JSONL 排空）。 |
| L2 媒体适配 | `echo-media` | `echo-core` | 消费 `aoidos-kit::aoidos-media` 安全抽象（零裸 FFI / 零 `cxx`），实现双解复用器预读窗口规划与 ASS 字幕光栅化调度。 |
| L2 音频适配 | `echo-audio` | `echo-core` | 固定容量零堆分配消费 `AudioRingBuffer` 与增量倍速主时钟驱动 `AudioEngine`，通过 `device-output` 接入 `cpal` 音频流。 |
| L2 渲染适配 | `echo-render` | `echo-core` | 消费 `aoidos-media` 帧/位图类型，内置 BT.709/BT.2020 NV12、P010 与 ASS 叠加 WGSL 着色器及纯安全 Rust RGBA8 软合成回退 `FrameComposer`。 |
| L2 模型管理 | `echo-models` | `echo-core` | `aoidos-platform`（启用 `file-publication` 原子无覆盖发布）、`sha2` 与系统 `curl`。提供显存分级推荐、多源镜像下载与摘要校验、滑动窗口批译与行数漂移回退、`.srt` 解析与无覆盖落盘。 |
| L3 推理会话 | `echo-inference` | `echo-core`、`echo-ipc`、`echo-models` | 桌面与 CLI 共用的双 Sidecar 会话、批译 DTO 和 SQLite WAL 字幕缓存，数据库类型留在 crate 内部。 |
| L4 无头批处理 | `echo-cli` | `echo-core`、`echo-inference`、`echo-ipc`、`echo-media`、`echo-models` | 共享无头批处理引擎（`sub` / `models` / `--version`），**严禁依赖 Slint、`wgpu` 或任何窗口系统库**。 |
| L5 独立 CLI | `echo-cli-bin` | `echo-cli` | 极薄独立无头二进制 `aoidos-echo-cli`（零 GUI/Slint/窗口系统依赖），适用于服务器、Docker 与 NAS。 |
| L6 桌面组合 | `echo-app` | `echo-core`、`echo-inference`、`echo-ipc`、`echo-media`、`echo-audio`、`echo-render`、`echo-models`、`echo-cli` | 主程序 `aoidos-echo`：`slint`（`backend-winit` + `renderer-femtovg`，无 Skia）+ `aoidos-platform`（启用 `crash-reporting` 原生崩溃日志）；终端传 `sub` / `models` 在 Slint 初始化前直通 `echo-cli`。 |
| L6 工程工具 | `xtask` | 无（复用 `yuki-xtask`、`aoidos-media`、`aoidos-platform`） | 禁止直接依赖 Slint 或 `wgpu`。执行 `fetch-sdk`（SHA-256 校验、暂存解压与目录切换）、分层检查、格式、Clippy、Miri、覆盖率、依赖审计与 Git hooks 调度。 |

```mermaid
flowchart TD
    App["L6 echo-app (aoidos-echo)"] --> Cli["L4 echo-cli"]
    CliBin["L5 echo-cli-bin (aoidos-echo-cli)"] --> Cli
    App --> Inference["L3 echo-inference"]
    Cli --> Inference
    App --> Audio["L2 echo-audio"]
    App --> Render["L2 echo-render"]
    App --> Core["L1 echo-core"]
    App --> Ipc["L1 echo-ipc"]
    App --> Media["L2 echo-media"]
    App --> Models["L2 echo-models"]
    Inference --> Ipc
    Inference --> Models
    Cli --> Core
    Cli --> Ipc
    Cli --> Media
    Cli --> Models
    Media --> Core
    Audio --> Core
    Render --> Core
    Models --> Core
```

## 关键边界约束

- **进程与 FFI 隔离铁律**：主进程 workspace 任意 crate 均**禁止**直接依赖或静态链接 `ggml`、`whisper.cpp`、`llama.cpp`（统一通过 `echo-ipc` 驱动独立的 `aoidos-asr-worker` 与 `aoidos-llm-worker` 纯 C++ Sidecar，AI 侧零 Rust FFI）；同时 `aoidos-echo` **禁止**直接编写裸 C/C++ FFI 或引入 `cxx`，FFmpeg 与 `libass` 的纯 C FFI（预生成 `bindgen` / 薄 `extern "C"`）与 `unsafe` 封装统一收口在 `aoidos-kit`（`aoidos-media`）内。
- **无头 CLI 零 GUI 铁律**：`echo-cli` 与 `echo-cli-bin` 禁止在普通或构建依赖中引入 `slint`、`wgpu`、`echo-render` 或 `echo-audio`。
- **L2 适配层互不依赖**：`echo-media`、`echo-audio`、`echo-render`、`echo-models` 同属 L2，彼此禁止直接依赖；跨子系统数据流通过 `echo-core` 领域类型在推理层及桌面和 CLI 中装配。
- **向上游基础仓的单向依赖**：`aoidos-echo`（GPLv3）单向依赖 `yuki-kit`、`aoidos-kit`（均为 Apache-2.0）与 `aoidos-sdk`（Apache-2.0），禁止将 GPL 代码回流至上游仓库。
