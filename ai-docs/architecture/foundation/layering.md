# 分层与双进程架构

## 主进程 + 双独立 Sidecar 隔离架构（规划）

`aoidos-echo` 采用 **“主播放器进程 + 双独立 AI Sidecar（`aoidos-asr-worker` 与 `aoidos-llm-worker`）”** 隔离架构，配合 **双解复用器（Dual Demuxer）** 实现播放、语音识别与离线翻译的完全解耦。

```mermaid
flowchart LR
    File[("本地视频文件")] --> DemuxPlay["播放解复用器"]
    File --> DemuxAI["AI 预读解复用器<br/>超前播放进度 15-30s"]

    subgraph MainProcess["主进程：aoidos-echo"]
        DemuxPlay --> VDec["视频硬解<br/>D3D11VA / VAAPI / VideoToolbox"]
        DemuxPlay --> ADec["音频解码"]
        DemuxPlay --> LibAss["libass 特效字幕光栅化<br/>ASS/SSA -> RGBA 纹理"]
        VDec --> WGPU["wgpu 视频合成管线<br/>NV12/P010 -> RGB + ASS 叠加"]
        LibAss --> WGPU
        WGPU --> SlintUI["Slint UI 渲染层<br/>wgpu/FemtoVG + 交互式双语字幕"]
        ADec --> AudioOut["音频输出 cpal<br/>主同步时钟"]
        SubCache[("SQLite WAL 字幕缓存<br/>+ BTreeMap 内存索引")] -.->|"按当前 PTS 查询"| SlintUI
    end

    subgraph AsrSidecar["Sidecar 1：aoidos-asr-worker"]
        DemuxAI -->|"stdin 原始 f32 PCM 16kHz Mono"| VAD["Silero VAD<br/>CPU 静音切分"]
        VAD --> ASR["whisper.cpp<br/>Vulkan / Metal / CUDA / CPU"]
    end

    subgraph LlmSidecar["Sidecar 2：aoidos-llm-worker"]
        Trans["llama.cpp / 轻量 NMT<br/>滑动窗口批译 + Glossary"]
    end

    MainProcess <-->|"stdin/stdout 二进制帧 + stderr JSONL"| AsrSidecar
    MainProcess <-->|"stdin/stdout 二进制帧 + stderr JSONL"| LlmSidecar
    AsrSidecar -->|"AsrSegment 原文片段"| SubCache
    LlmSidecar -->|"TranslateBatch 译文片段"| SubCache
```

### 核心架构要点

1. **为什么拆分为双独立 Sidecar Worker**：
   - **消除 `ggml` 版本对齐负担**：上游 `whisper.cpp` 与 `llama.cpp` 的 `ggml` 提交进度经常不一致，拆分后各自携带独立运行目录，升级互不牵连。
   - **精细化显存独立调度**：在 4–6 GB 独显或 8 GB 统一内存设备上，可独立控制两进程后端（如 `asr-worker` 占满 GPU，`llm-worker` 走 CPU 或按剩余显存设置 `n_gpu_layers`），且单模型 OOM 崩溃互不影响。
2. **双解复用器（Dual Demuxer）**：对同一视频打开两个只读上下文，AI 预读管线超前当前 PTS 15–30 秒抽取音轨；Seek 未命中缓存区间时立即发送 `CancelJob` 帧中断低优先级任务。
3. **动态后端加载（`GGML_BACKEND_DL`）**：两个 Worker 均按需探测加载 `ggml-vulkan` / `ggml-metal` / `ggml-cpu`（及可选 `ggml-cuda` 插件），避免破损驱动在启动期崩溃。

## 跨平台 × 跨硬件技术栈映射

| 模块 | Windows (N / A / I) | Linux (N / A / I) | macOS (Apple Silicon) | 兜底降级方案 |
| --- | --- | --- | --- | --- |
| **UI 与交互框架** | **Slint**（`wgpu` / FemtoVG，避开 Skia） | **Slint**（`wgpu` / FemtoVG） | **Slint**（`wgpu` / FemtoVG） | 软件渲染回退 |
| **特效字幕渲染** | `aoidos-kit::aoidos-media`（`libass` ISC 动态库安全封装）+ `wgpu` RGBA 叠加 | `aoidos-media`（`libass`）+ `wgpu` RGBA 叠加 | `aoidos-media`（`libass`）+ `wgpu` RGBA 叠加 | 纯文本回退至 Slint 叠层 |
| **音视频解码** | `aoidos-kit::aoidos-media`（LGPL FFmpeg）+ **D3D11VA** | `aoidos-media`（LGPL FFmpeg）+ **VAAPI** / Vulkan Video | `aoidos-media`（LGPL FFmpeg）+ **VideoToolbox** | FFmpeg CPU 软解 |
| **视频帧渲染** | `wgpu`（DX12 / Vulkan） | `wgpu`（Vulkan） | `wgpu`（Metal） | `wgpu` 软件渲染 / WARP |
| **音频输出** | `cpal`（WASAPI）+ `ringbuf` | `cpal`（ALSA / PulseAudio / PipeWire） | `cpal`（CoreAudio） | — |
| **语音检测 (VAD)** | Silero VAD（CPU，`asr-worker`） | Silero VAD（CPU，`asr-worker`） | Silero VAD（CPU，`asr-worker`） | 常驻 CPU，不占显存 |
| **语音识别 (ASR)** | `whisper.cpp`（**Vulkan** / 可选 CUDA） | `whisper.cpp`（**Vulkan** / 可选 CUDA） | `whisper.cpp`（**Metal**） | `ggml-cpu`（AVX2 / NEON） |
| **离线翻译** | `llama.cpp`（**Vulkan** / 可选 CUDA）/ NMT | `llama.cpp`（**Vulkan** / 可选 CUDA）/ NMT | `llama.cpp`（**Metal**）/ NMT | `ggml-cpu` |

## 规划 Cargo Workspace 目录与职责

| 工作区成员 | 职责 | 对外边界 |
| --- | --- | --- |
| `crates/echo-core` | 核心状态机、音画时钟同步、混合字幕时间区间调度、`BLAKE3` 指纹、SQLite WAL 缓存与 `.srt` 自动落盘、配置与术语表管理 | 纯 Rust 领域契约，无窗口、无 FFmpeg/GPU 依赖 |
| `crates/echo-ipc` | 双 Sidecar 生命周期托管、心跳检测与 `stdin`/`stdout` 长度前缀二进制帧协议（`postcard`/`MessagePack` + 原始 `f32` PCM） | 进程托管与纯 Rust 帧编解码（成熟后可评估迁入 `aoidos-kit`） |
| `crates/echo-media` | 基于 `aoidos-kit` 的 `aoidos-media` 安全封装实现播放解复用、硬解降级、AI 预读 16kHz Mono 音轨抽取与 ASS 字幕光栅化调度（本仓零裸 FFI） | 仅使用 Safe Rust，输出托管视频帧、RGBA 字幕位图与音频缓冲 |
| `crates/echo-audio` | `cpal` + `ringbuf` 音频输出、重采样消费与主同步时钟维护 | 音频设备控制与当前播放 PTS 查询 |
| `crates/echo-render` | `wgpu` 视频与 ASS RGBA 纹理合成管线、NV12/P010 WGSL 着色器、Slint 纹理桥接 | 接收视频帧与 ASS 叠加位图并桥接至 Slint 图像控件 |
| `crates/echo-models` | GPU 显存分级探测、多源模型下载（HF / HF 镜像 / ModelScope / 自定义 URL）、HTTP `Range` 断点续传与 SHA-256 校验 | 硬件档位建议、模型清单与本地权重路径（成熟后可评估迁入 `aoidos-kit`） |
| `crates/echo-inference` | 桌面与 CLI 共用的双 Sidecar 配置、握手、进程会话及批译 DTO | 不依赖 UI 或媒体播放适配层 |
| `crates/echo-cli` | 共享无头批处理引擎（命令行参数解析、队列调度、进度条、`.srt` 自动落盘），无 GUI 依赖 | 同时供 `echo-app`（内置 `sub` 子命令）与 `echo-cli-bin` 消费 |
| `crates/echo-app` | 主桌面端二进制 `aoidos-echo`（终端传 `sub` 子命令时在 Slint 初始化前直接分发至 `echo-cli`；无参数启动 Slint GUI 与无边框窗口适配） | 桌面端组合根装配 |
| `crates/echo-cli-bin` | 极薄独立无头二进制 `aoidos-echo-cli`（零 Slint/GUI/窗口系统依赖），供 Linux 服务器、Docker 与 NAS 使用 | 独立命令行入口 |
| `xtask` | 自动化工具：`fetch-sdk`（按 `sdk-lock.toml` 拉取校验）、分层检查、质量验证与打包（复用 `aoidos-kit` 的 `aoidos-xtask`） | 统一开发与 CI 命令行入口 |

跨平台路径、目录边界、后台进程启动（Windows `CREATE_NO_WINDOW`）、防覆盖发布（`file-publication`）与崩溃日志（`crash-reporting`）统一复用 `aoidos-kit` 的 `aoidos-platform`；FFmpeg 与 `libass` 的纯 C FFI 与 `unsafe` 边界（预生成 `bindgen` / 薄 `extern "C"`，不使用 `cxx`）收敛在 `aoidos-kit` 的 `aoidos-media` 中，保证 `aoidos-echo` 保持纯安全 Rust、零裸 FFI。详细依赖边与白名单见[分级依赖规范](../../standards/layering.md)。
