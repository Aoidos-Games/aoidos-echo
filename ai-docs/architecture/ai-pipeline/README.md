# AI 推理管线、混合调度、模型管理与持久化

## 双独立 Sidecar 通信与二进制帧协议（`echo-ipc`）

- 主进程分别启动并托管 **`aoidos-asr-worker`**（Silero VAD + `whisper.cpp`）与 **`aoidos-llm-worker`**（`llama.cpp` / 轻量 NMT）。
- **传输通道**：采用父子进程 **`stdin` / `stdout` 管道**传递二进制帧，**`stderr`** 专用于结构化日志（JSON Lines）。
  - 16kHz `f32` 单声道音频码率仅约 64 KB/s，管道吞吐充裕；无临时 Socket 文件或端口冲突；主进程异常退出时操作系统自动通过管道 EOF 触发子进程回收。
- **帧结构**：`[u32_le payload_len][u8 frame_type][payload bytes]`
  - `ControlHello`、`AsrSegment`、`TranslateBatch` 与 `TranslateResult` 使用 UTF-8 JSON。音频数据帧直接传输小端 `f32` PCM。
  - ASR 响应的时间戳相对于当前 PCM 窗口，宿主换算到媒体时间轴。`TranslateBatch` 带上最近三句原文和 JSON 术语表，返回行数漂移时逐句重试。
- **Seek 抢占与异常恢复**：
  - 桌面端用后台线程独立解码和重采样 AI 音轨，最多保留一个待消费的 PCM 批次。播放线程按主时钟请求预读并轮询结果。无头批处理顺序解码同一套 16 kHz PCM 窗口。
  - 打开视频或 Seek 会建立新的代际，清空旧预读窗口。推理线程尽可能发送 `CancelJob` 帧，终止仍在等待同步结果的 Worker。PCM 批次、原文识别与翻译回填均检查代际。
  - 两条推理通路分别在后台运行，Worker 崩溃后重启并重试同代窗口一次。模型初始化失败支持 CPU 回退。持久化和长期守护见[任务 007](../../task/007-sqlite-wal-persistence-and-stability.md)。
- `echo-inference` 保存桌面与 CLI 共用的模型和 Worker 路径解析、握手、推理响应映射及翻译兜底策略。

## 运行离线推理

开发环境先运行 `cargo xtask fetch-sdk --package media`、`cargo xtask fetch-sdk --package asr-worker` 和 `cargo xtask fetch-sdk --package llm-worker`。设置 `AOIDOS_SDK_DIR` 为解压目标目录（例如 `.toolchain/sdk/linux-x64`），并将媒体产物的 `lib/` 加到系统动态库搜索路径。构建时用 `AOIDOS_SDK_MEDIA_LIB_DIR` 指向包含桥接库和 libass 的目录。

使用 `cargo echo-cli models` 查看档位与模型 ID，再用 `cargo echo-cli models download <id>` 安装 ASR 和翻译模型。也可通过 `--asr-model`、`--llm-model` 指定本地权重。

```bash
cargo run -p echo-cli-bin --features native-media -- sub movie.mkv --bilingual --target-language zh
cargo run -p echo-cli-bin --features native-media -- sub movie.mkv --srt original.srt --mono --target-language zh
cargo run -p echo-app --features native-media -- movie.mkv
```

`--srt` 直接翻译外部字幕。视频的 `--mono` 仅保存原文，外挂字幕的 `--mono` 保存译文。字幕原子发布为 `movie.srt`，已占用时依次采用 `movie.aoidos.srt`、`movie.aoidos.2.srt` 等文件名。CLI 的 `--glossary` 与桌面端的 `AOIDOS_GLOSSARY` 接受源词至目标词的 JSON 对象。

有已锁定 CUDA 产物的平台可运行 `cargo xtask fetch-sdk --package ggml-cuda`，再设置 `AOIDOS_GGML_PLUGIN_DIR` 为插件包的 `lib/`。插件与 `aoidos-llm-worker` 的 GGML 版本配套。通过 `--gpu-layers` 或 `AOIDOS_LLM_GPU_LAYERS` 控制翻译 GPU 卸载，设为 0 时在 CPU 上推理。

## 混合字幕调度器、SQLite 缓存与 `.srt` 自动落盘

桌面端按播放时间预读并按代际回填实时字幕。无头 CLI 按源顺序处理完整音轨或外挂字幕。两条路径共用 PCM 窗口、Sidecar 会话和批译规则。跨会话时间区间的去重和恢复见[任务 007](../../task/007-sqlite-wal-persistence-and-stability.md)。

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

无头批处理的文件命名与发布规则见[运行离线推理](#运行离线推理)。播放过程中持久化字幕，以及在只读挂载下恢复缓存，见[任务 007](../../task/007-sqlite-wal-persistence-and-stability.md)。

## 翻译质量保障与自定义术语表

- **滑动窗口批译与防漂移校验**：每批最多 4 句，附带前 3 句原文作为只读上下文。Worker 要求模型保留句间分隔符，再把译文封装成 JSON 字符串数组。宿主在行数漂移时逐句重试。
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
- `aoidos-echo models download <id>` 与 `aoidos-echo-cli models download <id>` 共用 `echo-models` 下载器。默认源为 Hugging Face。通过 `--mirror` 选择 `hf-mirror`、`modelscope`、兼容 Hugging Face 路径的基础 URL，或带 `{filename}` 的 HTTP(S) URL 模板。模板可用 `{repo_path}` 复用清单仓库路径，也可直接写入镜像的不同仓库路径。镜像需要提供相同的文件内容。
- 下载器需要系统 `curl` 7.63.0 或更新版本。再次执行下载命令时，按摘要查找本地 `.part` 文件，以 HTTP `Range` 从已写入的位置续传，也可切换到拥有同一权重的其他镜像。对忽略或拒绝 `Range` 的镜像发起一次完整请求。[curl 7.63.0 变更记录](https://curl.se/ch/7.63.0.html)
- 发布前验证锁定的字节数和 SHA-256，通过 `aoidos-platform::file_publication` 无覆盖发布。已有权重必须通过同样的校验才会复用。下载器清理摘要错误的暂存文件。
- 本地缓存空间管理由后续模型中心任务实现。
