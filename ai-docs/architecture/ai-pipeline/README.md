# AI 推理管线、混合调度、模型管理与持久化（规划）

## 双独立 Sidecar 通信与二进制帧协议（`echo-ipc`）

- 主进程分别启动并托管 **`aoidos-asr-worker`**（Silero VAD + `whisper.cpp`）与 **`aoidos-llm-worker`**（`llama.cpp` / 轻量 NMT）。
- **传输通道**：采用父子进程 **`stdin` / `stdout` 管道**传递二进制帧，**`stderr`** 专用于结构化日志（JSON Lines）。
  - 16kHz `f32` 单声道音频码率仅约 64 KB/s，管道吞吐充裕；无临时 Socket 文件或端口冲突；主进程异常退出时操作系统自动通过管道 EOF 触发子进程回收。
- **帧结构**：`[u32_le payload_len][u8 frame_type][payload bytes]`
  - **控制/文本帧**：使用 `postcard` 或 `MessagePack` 序列化（如 `InitBackend`、`LoadModel`、`CancelJob`、`AsrSegment`、`TranslateBatch`、`HealthPing`）。
  - **音频数据帧**：原始 `f32` PCM 字节流直接传输，零序列化开销。
- **Seek 抢占与异常恢复**：
  - 每次打开视频、切换音轨或 Seek 未命中缓存区间时，递增会话代际号并发送 `CancelJob` 帧中断低优先级块，丢弃旧代际迟到结果，1–3 秒内恢复新位置字幕。
  - 状态机持续监控子进程退出码与心跳超时；若探测到 GPU 驱动异常崩溃或 OOM，自动标记对应后端不可用并切换为 `ggml-cpu` 重启受影响的单个 Worker，另一条管线不受波及。

## 混合字幕调度器、SQLite 缓存与 `.srt` 自动落盘

播放器采用 **“渐进式边看边算 + 全片/队列批处理”** 混合架构，底层共用同一套基于时间区间（Time Range）的任务调度器：

### 快速文件指纹与 SQLite（WAL）持久化

- **快速文件指纹**：`BLAKE3(file_size + head_64KB + mid_64KB + tail_64KB)`，毫秒级完成，避免对几十 GB 4K 视频做全盘哈希。
- **本地 SQLite 缓存库（WAL 模式）**：
  - `media_fingerprints`：文件指纹、音轨索引、总时长、最近访问时间。
  - `subtitle_jobs`：按 `(指纹, 音轨, ASR模型, 翻译模型, 目标语言)` 记录**已完成的有序闭区间集合**（如 `[[0, 920000], [2400000, 3100000]]`，单位 ms），支持任意断点续算与防重复推理。
  - `subtitle_segments`：`start_ms`、`end_ms`、`source_text`、`translated_text`、`status`（仅原文 / 已译 / 已润色），配合内存 `BTreeMap` 支持按当前 PTS 亚毫秒级检索。

### 两种工作流模式

1. **边播边算模式（Live Progressive，默认）**：以当前播放 PTS 为锚点优先计算 `[PTS, PTS + 30s]`；算力充裕且允许后台续算时静默推进整片；若最近音频块实时率（RTF）连续高于 `0.85`，界面轻提示用户可一键转入全片批处理队列。
2. **全片 / 队列批处理模式（Batch / Queue）**：关闭视频硬解与 `wgpu` 渲染，将全部显存让渡给 AI Worker；先在 CPU 上跑完通片 Silero VAD 获取全局精确语音段边界，再批量送入 GPU 做 ASR 与带上下文翻译（支持跨句合并与可选二遍润色）。

### 同目录 `.srt` 自动落盘策略

当整片字幕全部就绪时，自动在视频所在目录写出 `.srt` 外挂字幕：

- **安全命名规范**：默认 `<视频文件名>.<目标语言>.srt`（或双语 `<视频文件名>.bilingual.<目标语言>.srt`，可自定义），**严格禁止覆盖用户原有同名 `.srt`**；若检测到同名文件已存在，自动追加 `.aoidos` 后缀（如 `movie.aoidos.zh.srt`）。
- **原子写入与只读容错**：先写入同目录临时文件 `.tmp` 再原子无覆盖发布（复用 `aoidos-platform` 的 `file-publication`）；若目标目录为只读挂载（如只读 NAS / 光盘镜像），静默保留在本地 SQLite 缓存中并给予轻量提示，不中断播放。

## 翻译质量保障与自定义术语表

- **滑动窗口批译与防漂移校验**：每次向小参数 LLM 提交 3–6 句原文，附带前 3 句已定稿译文作为只读上下文，强制按编号格式（`[1] ...`）输出并校验行数；若检测到漏行、合并或串行，自动回退为单句重译。
- **自定义术语表（Glossary）**：支持为单部视频或整季剧集绑定轻量 JSON 术语表（人名、专有名词对照），自动注入翻译 Prompt。
- **外挂 `.srt` 离线翻译**：直接跳过 VAD 与 ASR，仅调用 `aoidos-llm-worker` 完成离线翻译并复用同一套缓存与导出流程。

## 硬件探测与显存自动分级策略

启动时枚举 GPU（区分 `DiscreteGpu` 与 `IntegratedGpu`）及可用显存/统一内存，预留 **1–2 GB** 给系统合成器与视频硬解缓冲，自动匹配模型档位与两 Worker 后端分配：

| 硬件档位 | 显存 / 统一内存 | 推荐 ASR 模型 | 推荐专用翻译模型（可按语言对切换） | 显存与上下文策略 |
| --- | --- | --- | --- | --- |
| **轻量档** | 4 GB 独显 / 8 GB 核显或 Mac | `whisper-small`（Q5_1） | `Hy-MT2-1.8B` (Q4_K_M) / 可选 `PLaMo 3 Translate 2B`（日英专项，个人非商业免费） | `asr-worker` 优先占 GPU，`llm-worker` 走 CPU 或按剩余显存部分卸载（`n_gpu_layers`） |
| **主流档** | 6–10 GB 独显 | `whisper-medium`（Q5_0） | `TranslateGemma-4B` (Q4_K_M，55 语种) / 可选 `Hy-MT2-7B` | 全量 GPU，翻译上下文 `n_ctx` 严格限制在 **2048–4096** |
| **高配档** | ≥10 GB 独显 / ≥16 GB Mac | `whisper-large-v3-turbo`（Q5_0/Q8_0） | `Hy-MT2-7B` (Q4_K_M) / 可选 `TranslateGemma-12B`、`PLaMo 3 Translate 8B` | 全量 GPU，支持更长前文台词上下文润色 |
| **纯 CPU 档** | 无可用 GPU / 驱动异常 | `whisper-small`（Q5_1） | `Hy-MT2-1.8B` (Q4_K_M) 或 `PLaMo 3 Translate 2B` | 全 CPU（AVX2 / NEON），界面提示性能受限 |

## 多源离线模型管理器

- 安装包本体约 50–150 MB，不内置大模型权重。
- 支持多下载源切换（HuggingFace 官方、HF 镜像站、ModelScope 及自定义 URL）、HTTP `Range` 断点续传、SHA-256 强制校验与本地缓存空间清理；同时支持按需下载 `aoidos-sdk-ggml-cuda-<target>` 可选加速插件包。
