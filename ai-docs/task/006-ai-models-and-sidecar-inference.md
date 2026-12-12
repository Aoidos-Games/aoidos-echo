# 006 — AI 离线模型体系、多源下载器与双 Sidecar 真实推理

- 状态：`done`
- 依赖：[005 — 原生媒体播放闭环与真实音画驱动](005-native-media-playback-loop.md)

## 目标与范围

落地完整的离线 AI 语音识别与翻译后端：在 `aoidos-sdk` 双独立 Sidecar 中接入真实 Silero VAD、`whisper.cpp` 与 `llama.cpp` 推理引擎，在 `echo-models` 中实现多源 HTTP `Range` 断点续传下载器与模型校验管理，并打通“实时边播边译”与“无头离线批处理”双推理通路。

## AI 模型体系与架构设计

1. **三段式流水线与显存隔离**：
   - **VAD（常驻 CPU，`aoidos-asr-worker` 内置）**：SDK 打包 `ggml-silero-v6.2.0.bin` 并锁定 SHA-256。Whisper 的公开 VAD API 将有效语音切分为不超过 15 秒的区间，前后留出 200 ms，减少静音和纯音乐引发的误识别。
   - **ASR（`aoidos-asr-worker` + `whisper.cpp` + `GGML_BACKEND_DL`）**：
     - 硬件档位自动选择：
       - `Lightweight`（<6 GB 显存或纯 CPU）：`ggml-small-q5_1.bin`（~190 MB）
       - `Standard`（6–10 GB 显存）：`ggml-medium-q5_0.bin`（~539 MB）
       - `Quality`（≥10 GB 显存或 ≥16 GB Apple Silicon 统一内存）：`ggml-large-v3-turbo-q5_0.bin`（~574 MB）
     - 目标实时率：**RTF < 0.3**；GPU 探测失败自动回退 `ggml-cpu`（AVX2 / NEON）。
   - **离线翻译（`aoidos-llm-worker` + `llama.cpp` + `GGML_BACKEND_DL`）**：
     - 优先采用 **翻译专用开源模型** 替代通用对话模型，按显存自动分档并提供多模型预设供用户按目标语言对小规模实测切换：
       - `Lightweight`（<6 GB 显存或 CPU）：**`Hy-MT2-1.8B` (Q4_K_M)**（FLORES-200 多语言表现强劲；日英互译可选 **`PLaMo 3 Translate 2B`**，注意社区非商业许可条款）
       - `Standard`（6–10 GB 显存）：**`TranslateGemma-4B` (Q4_K_M)**（Google Gemma 3 架构，覆盖 55 语种，效率高）
       - `Quality`（≥10 GB 显存或 ≥16 GB 统一内存）：**`Hy-MT2-7B` (Q4_K_M)**（默认主力，可选切换 **`TranslateGemma-12B`** 或 **`PLaMo 3 Translate 8B`**）
     - 支持独立配置 `n_gpu_layers`，允许低显存机器 `asr-worker` 跑 GPU、`llm-worker` 跑 CPU 避免显存争抢 OOM。
     - 质量与对齐保障：固定 **3–6 句滑动窗口 + 3 句上文上下文 + JSON Glossary 术语表**，输出严格 JSON/编号行映射；出现行数漂移时自动触发 `echo-models` 逐句回退重试，绝不破坏字幕时间轴。
2. **多源模型下载与完整性校验（`echo-models`）**：
   - 支持 HuggingFace 官方源、HF 国内镜像（`hf-mirror.com`）、ModelScope 与自定义 URL 模板一键切换。
   - 实现 HTTP `Range` 断点续传、临时 `.part` 写入、SHA-256 流式校验与 `aoidos-platform::file-publication` 原子落盘，以及可选 `aoidos-sdk-ggml-cuda` 插件包按需拉取。
3. **双推理路径合流**：
   - **实时边播边译**：后台解复用器超前 15–30s 生成 16kHz Mono `f32` PCM，由 `asr-worker` 识别并即时显示原文，`llm-worker` 批译回填；Seek 时递增代际号、丢弃旧预读结果并抢占双 Worker，1–3 秒内恢复新位置字幕。
   - **离线批处理（`aoidos-echo sub` / `aoidos-echo-cli`）**：支持全片离线生成双语/单语 `.srt`（自动不覆盖落盘），以及外挂 `.srt` 跳过 ASR 直通 `llm-worker` 翻译。

## 验收与验证

- [x] `echo-models` 断点续传下载器可在中断后恢复下载，对损坏 SHA-256 拒绝落盘并清理临时文件。
- [x] 实机跑通 16kHz 音频 -> Silero VAD -> Whisper -> 专用翻译模型滑动窗口批译 -> 双语 `.srt` 输出，目标档位 RTF < 0.3。
- [x] 连续快速 Seek 无旧字幕串台，模拟任意单个 Sidecar 崩溃时主进程不闪退。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo test --locked -p echo-models download::tests`（Linux、环回 HTTP） | 断线后按偏移续传，保留短 206 响应进度，镜像忽略或拒绝 Range 时重下，拒绝错误摘要和并发写入 | 通过，5 项 |
| `cargo test --locked -p echo-inference -p echo-cli -p echo-cli-bin` | 共享推理会话、独立 CLI 及命令参数解析 | 通过，6 项 |
| `cargo quality`（Linux，允许环回套接字） | 格式、分层、Clippy、全量测试与 hooks 编译 | 通过，56 项单测，含 5 项下载用例 |
| `aoidos-echo-cli models download whisper-small-q5_1 --dir <临时目录>`（Linux、Hugging Face） | 从已有 1 MiB 暂存文件续传，校验并发布 190,085,487 字节权重 | 通过，发布后独立 `sha256sum` 与清单一致 |
| ModelScope Hy-MT2 1.8B 与 7B 文件清单和 HTTP 探测 | 字节数和 SHA-256 与 Hugging Face 清单相同，`Range: bytes=0-63` 返回 206 | 两项均通过 |
| 原生 CLI 对 14.22 秒样片执行 `sub --bilingual` | 生成合法双语 `.srt`，不覆盖已有文件，RTF < 0.3 | Linux 通过，AMD Vulkan 执行 Whisper Small，CPU 执行 Hy-MT2 1.8B，耗时 2.09 秒，RTF 0.147 |
| `cargo echo-cli sub <video> --srt <original.srt> --mono` | 外挂字幕通过 LLM 直接翻译，保持时间轴与原文件 | Linux 通过，两条英文字幕生成中文译文 |
| `native_live_subtitles_recover_after_seeks` | 暂停时连续三个 Seek，3 秒内显示最新代际的译文 | Linux 原生媒体与真实双 Worker，通过，约 1.4 秒 |
| `cargo test --locked -p echo-app --lib live_inference::tests` | 对阻塞握手快速 Seek，模拟 ASR 和 LLM Worker 退出并重试原任务，跳过等待期间过期的翻译 | Linux 通过，3 项 |
| `cargo test --locked -p echo-media` | 慢读时 Seek 和关闭保持响应，稀疏音轨及时提交，EOF 尾窗只发一次；PCM 拼接保留媒体时间轴 | 通过，12 项 |
| SDK 0.1.2 Linux 正式归档 | ASR 与 LLM 帧自检、原生媒体回归、连续 Seek、双语生成与外挂字幕翻译 | 通过。原生应用 5 项测试通过，连续 Seek 1.41 秒，14.22 秒样片双语输出耗时 1.72 秒，RTF 0.121。 |
| SDK 0.1.2 正式发布 | `sdk-lock.toml` 锁定三平台的 12 个基础归档及 Linux CUDA，校验官方大小和摘要并解压 | 13 项均通过。Windows 提供 Vulkan，Linux 提供 Vulkan 及可选 CUDA，macOS 提供 Metal。 |

## 结果与剩余项

模型下载入口及缓存发布行为见[模型管理器](../architecture/ai-pipeline/README.md#多源离线模型管理器)。

内置条目的字节数与 SHA-256 取自托管方的 LFS 元数据。[Whisper](https://huggingface.co/ggerganov/whisper.cpp/tree/main)、[Hy-MT2 1.8B](https://huggingface.co/tencent/Hy-MT2-1.8B-GGUF/tree/main)、[Hy-MT2 7B](https://huggingface.co/tencent/Hy-MT2-7B-GGUF/tree/main)、[PLaMo 2B](https://huggingface.co/pfnet/plamo-3-translate-2b-GGUF/tree/main)、[PLaMo 8B](https://huggingface.co/pfnet/plamo-3-translate-8b-GGUF/tree/main)、[TranslateGemma 4B](https://huggingface.co/api/models/Menterium/translategemma-4b-it-GGUF/tree/main)、[TranslateGemma 12B](https://huggingface.co/api/models/Menterium/translategemma-12b-it-GGUF/tree/main)。TranslateGemma GGUF 为社区量化产物。

Hy-MT2 两个镜像地址采用 ModelScope 的 `Tencent-Hunyuan` 命名空间。[1.8B 文件清单](https://modelscope.cn/api/v1/models/Tencent-Hunyuan/Hy-MT2-1.8B-GGUF/repo/files?Revision=master&Recursive=true)、[7B 文件清单](https://modelscope.cn/api/v1/models/Tencent-Hunyuan/Hy-MT2-7B-GGUF/repo/files?Revision=master&Recursive=true)。

模型下载和实时推理路径已完成分领域检查与独立复核。桌面控制器统一由实时推理对象持有两套 Worker 会话。旧的 `attach_asr_worker` 和 `attach_llm_worker` 挂载方法已移除，独立调用方可通过 `echo_inference::WorkerFactory` 启动会话。字幕索引使用已知的最长字幕区间约束查找范围，并保留重叠区间和 Seek 后的精确查询。

Linux 已实测模型下载与真实推理。Windows 和 macOS 的硬件推理待实机验证。主播放流的硬件设备输出见[任务 005 的验收记录](005-native-media-playback-loop.md#验收与验证)。

本任务在已发布的 SDK 0.1.2、ABI 主版本 1 上完成验收。CI 校验全套正式归档，并在 Linux 加载原生媒体桥及运行两个真实 Worker 的冒烟检查。[SDK 0.1.2 正式发布](https://github.com/Aoidos-Games/aoidos-sdk/releases/tag/v0.1.2) · [Linux/macOS 发布归档](https://github.com/Aoidos-Games/aoidos-sdk/actions/runs/48863648127) · [Windows Vulkan 发布归档](https://github.com/Aoidos-Games/aoidos-sdk/actions/runs/48933955334)
