# 006 — AI 离线模型体系、多源下载器与双 Sidecar 真实推理

- 状态：`planned`
- 依赖：[005 — 原生媒体播放闭环与真实音画驱动](005-native-media-playback-loop.md)

## 目标与范围

落地完整的离线 AI 语音识别与翻译后端：在 `aoidos-sdk` 双独立 Sidecar 中接入真实 Silero VAD、`whisper.cpp` 与 `llama.cpp` 推理引擎，在 `echo-models` 中实现多源 HTTP `Range` 断点续传下载器与模型校验管理，并打通“实时边播边译”与“无头离线批处理”双推理通路。

## AI 模型体系与架构设计

1. **三段式流水线与显存隔离**：
   - **VAD（常驻 CPU，`aoidos-asr-worker` 内置）**：Silero VAD v5（~2 MB），零显存占用；切分有效语音区间（1.5–15 秒语义块，附带 200ms 前后 padding），彻底抑制纯音乐/静音段触发 Whisper 幻觉重复。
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
   - **实时边播边译**：双解复用器超前 15–30s 喂 16kHz Mono `f32` PCM -> `asr-worker` -> 原文即时上屏 -> `llm-worker` 批译回填译文；Seek 时递增代际号并发送 `CancelJob` 帧，1–3 秒内恢复新位置字幕。
   - **离线批处理（`aoidos-echo sub` / `aoidos-echo-cli`）**：支持全片离线生成双语/单语 `.srt`（自动不覆盖落盘），以及外挂 `.srt` 跳过 ASR 直通 `llm-worker` 翻译。

## 验收与验证

- [ ] `echo-models` 断点续传下载器可在中断后恢复下载，对损坏 SHA-256 拒绝落盘并清理临时文件。
- [ ] 实机跑通 16kHz 音频 -> Silero VAD -> Whisper -> Qwen 滑动窗口批译 -> 双语 `.srt` 输出，目标档位 RTF < 0.3。
- [ ] 连续快速 Seek 无旧字幕串台，模拟任意单个 Sidecar 崩溃时主进程不闪退。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo echo-cli sub <video> --bilingual` | 生成合法双语 `.srt` 且不覆盖同名原字幕 | 未执行 |

## 结果与剩余项

待 005 完成后启动（后端核心里程碑）。
