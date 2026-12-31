# AI 推理管线、混合调度、模型管理与持久化

## 双独立 Sidecar 通信与二进制帧协议（`echo-ipc`）

- 主进程分别启动并托管 **`aoidos-asr-worker`**（Silero VAD + `whisper.cpp`）与 **`aoidos-llm-worker`**（`llama.cpp` / 轻量 NMT）。
- **传输通道**：采用父子进程 **`stdin` / `stdout` 管道**传递二进制帧，**`stderr`** 专用于结构化日志（JSON Lines）。
  - 每个 Worker 的日志快照保留最近 128 行。单行内容最多 16 KiB，行尾的 LF 或 CRLF 不计入上限。持续排空超长行，跳过无效 UTF-8 行并继续接收后续记录。
  - 16kHz `f32` 单声道音频码率仅约 64 KB/s，管道吞吐充裕；无临时 Socket 文件或端口冲突；主进程异常退出时操作系统自动通过管道 EOF 触发子进程回收。
- **帧结构**：`[u32_le payload_len][u8 frame_type][payload bytes]`
  - 单帧载荷上限 16 MiB。发送前先检查字节数再复制请求或编码 PCM。超限请求留在本地，已握手会话仍可继续使用。接收时先校验帧头再分配正文。
  - `ControlHello`、`AsrSegment`、`TranslateBatch` 与 `TranslateResult` 使用 UTF-8 JSON。音频数据帧直接传输小端 `f32` PCM。
  - ASR 响应的时间戳相对于当前 PCM 窗口，宿主换算到媒体时间轴。`TranslateBatch` 带上最近三句原文和 JSON 术语表，返回行数漂移时逐句重试。
- **Seek 抢占与异常恢复**：
  - 桌面端用后台线程独立解码和重采样 AI 音轨，最多保留一个待消费的 PCM 批次。播放线程按主时钟请求预读并轮询结果。无头批处理顺序解码同一套 16 kHz PCM 窗口。
  - 打开视频或 Seek 会建立新的代际，清空旧预读窗口。推理线程尽可能发送 `CancelJob` 帧，终止仍在等待同步结果的 Worker。PCM 批次、原文识别与翻译回填均检查代际。实时字幕启用时，有效配置变化会从当前播放位置重建会话。暂停状态、播放速度与时钟代际保持不变。
  - 同一请求期限覆盖管道写入和应答。会话握手后发送有期限的 Ping/Pong，空闲后恢复请求前再次检查。Worker 异常退出或超时时销毁旧会话，按指数退避重启并重试当前窗口，最多重启三次。Seek 可以中断等待和旧代任务。达到上限后，桌面继续播放并显示 AI 受限，CLI 保留已完成进度并报告错误。模型初始化失败支持 CPU 回退。
- `echo-inference` 保存桌面与 CLI 共用的模型和 Worker 路径解析、握手、推理响应映射及翻译兜底策略。

## 运行离线推理

开发环境先运行 `cargo xtask fetch-sdk --package media`、`cargo xtask fetch-sdk --package asr-worker` 和 `cargo xtask fetch-sdk --package llm-worker`。`cargo echo` 会配置当前平台已安装的 SDK。直接通过 `cargo run --features native-media` 启动时，设置 `AOIDOS_SDK_DIR` 为解压目标目录（例如 `.toolchain/sdk/linux-x64`），设置 `AOIDOS_SDK_MEDIA_LIB_DIR` 为媒体包的 `lib/` 目录，并将媒体动态库目录加入系统搜索路径（Windows 使用 `bin/`，Linux 和 macOS 使用 `lib/`）。

使用 `cargo echo-cli models` 查看档位与模型 ID，再用 `cargo echo-cli models download <id>` 安装 ASR 和翻译模型。也可通过 `--asr-model`、`--llm-model` 指定本地权重。

ASR 默认使用 Silero 语音活动检测。歌曲等带伴奏的片源可在桌面设置关闭检测，也可使用 `AOIDOS_ASR_VAD_MODE=off` 或无头 `sub --no-vad`。关闭时直接识别媒体音轨，可能产生更多误识别。宿主检查 ASR Worker 的 `ControlHello.vad_enabled` 确认设置生效。

```bash
cargo echo sub movie.mkv --bilingual --target-language zh
cargo echo sub movie.mkv --srt original.srt --mono --target-language zh
cargo echo -- movie.mkv
```

`--srt` 直接翻译外部字幕。视频的 `--mono` 仅保存原文，外挂字幕的 `--mono` 保存译文。字幕原子发布为 `movie.srt`，已占用时依次采用 `movie.aoidos.srt`、`movie.aoidos.2.srt` 等文件名。CLI 的 `--glossary` 与桌面端的 `AOIDOS_GLOSSARY` 接受源词至目标词的 JSON 对象。

Linux x64 可在桌面设置中安装锁定的 CUDA 插件，也可运行 `cargo xtask fetch-sdk --package ggml-cuda` 后，将 `AOIDOS_GGML_PLUGIN_DIR` 指向插件包的 `lib/`。SDK v1.0.0 的显式插件目录由翻译 Worker 读取。插件与 `aoidos-llm-worker` 的 GGML 版本配套。通过 `--gpu-layers` 或 `AOIDOS_LLM_GPU_LAYERS` 控制翻译 GPU 卸载，设为 0 时在 CPU 上推理。

## 混合字幕调度器、SQLite 缓存与 `.srt` 自动落盘

桌面端按播放时间预读并按代际回填实时字幕。无头 CLI 按源顺序处理完整音轨或外挂字幕。两条路径共用 PCM 窗口、Sidecar 会话、批译规则和字幕缓存。

桌面全片翻译入口复用无头批处理，在后台依次识别与翻译当前视频的音轨。播放可继续进行，完整结果替换逐步字幕，可按媒体时间轴定位。同一媒体与有效推理配置再次发起时复用全片缓存。全片译文使用独立缓存身份，保留按原始顺序取得的上下文。

桌面优先使用环境变量指定的模型、源语言、目标语言与 VAD 模式。解析桌面偏好时，未指定的模型先取设置中已安装的选项，仍有空缺才查询推荐路径。启动全片翻译时，控制器记录任务刚解析出的模型路径，作为后续比较的依据。切换媒体或更改实际生效的偏好会使旧的全片任务失效。全片任务进行时，保存相同配置不会重启实时推理。已经尝试启动实时字幕的会话还会检查同一路径的模型是否变为可用或被移除，文件可用性变化可触发重试。

### 快速文件指纹与 SQLite（WAL）持久化

- 媒体使用 `BLAKE3(file_size + head_64KiB + tail_64KiB)` 快速指纹。外部 SRT 使用完整内容摘要。媒体推理配置纳入模型、VAD 模式及显式 VAD 权重指纹、语言与术语表。SDK v1 按容器起点计算音视频时间，升级后旧音轨识别字幕和完成区间需重新生成。外挂 SRT 沿用原缓存身份。
- `echo-inference` 在系统缓存目录维护 WAL 数据库。 `media_fingerprints` 保存媒体指纹，`subtitle_jobs` 保存音轨、配置身份及全片识别完成标记，`completed_windows` 保存完成的毫秒闭区间，`subtitle_segments` 按时间索引保存原文和译文。一次识别的字幕和完成区间在同一事务提交。静音窗口也可标记已识别。
- 首次启用 WAL 时，独立连接竞争锁升级可能直接收到 `SQLITE_BUSY`。仅该步骤按 5 秒预算退避重试，随后恢复常规忙等待。建表前在立即事务内复查版本，避免重复初始化。遇到未知版本时拒绝打开，建表失败则回滚。
- 二次打开使用当前代际回填字幕索引。CLI 跳过已完成窗口和已译行，全片识别完成时可跳过音轨解码。桌面在后台读取和写入缓存。

### 两种工作流模式

1. **边播边算模式（Live Progressive，默认）**：以当前播放 PTS 为锚点优先计算前方窗口，按代际显示新字幕，并将有效识别和翻译持久化。
2. **全片批处理模式（Batch）**：桌面按钮在后台使用独立解码流程顺序处理音轨。无头 CLI 可顺序处理音轨或外挂字幕并发布 SRT。两者的识别均按 PCM 窗口调用 Worker。

### 同目录 `.srt` 自动落盘策略

桌面实时字幕从头连续处理到音轨末尾且本次有待完成的识别或翻译时，在视频旁自动发布带语言后缀的字幕。只读媒体仍可从缓存恢复。无头批处理见[运行离线推理](#运行离线推理)。文件名和冲突处理见[存储位置](../foundation/storage.md)。

### 桌面整片翻译导出

整片翻译完成后，桌面在“设置 → 轨道”提供“导出双语 SRT”。重新打开原视频，可用相同配置再次点击整片翻译，复用缓存后导出。导出保留原视频时间，译文排在原文上方，播放时的字幕偏移不写入文件。轨道页显示实际文件名，目录不可写时保留可重试的译文。

点击时固定原视频路径和已应用的字幕快照。写入在后台执行，同一时间只接受一次请求。定位与切换字幕轨道保留反馈，换片或应用新译文时清除旧反馈。关窗时等待已请求的写入完成。

## 翻译质量保障与自定义术语表

- **滑动窗口批译与防漂移校验**：每批最多 4 句，附带前 3 句原文作为只读上下文。Worker 要求模型保留句间分隔符，再把译文封装成 JSON 字符串数组。宿主在行数漂移时逐句重试。
- **自定义术语表（Glossary）**：JSON 文件保存原词到译词的映射。LLM Worker 将映射作为翻译提示词的一部分，ASR 和已有字幕保持原样。桌面在打开视频时，依次采用 `AOIDOS_GLOSSARY`、同名 `<视频名>.glossary.json`、视频目录内的 `glossary.json`、用户配置目录内的 `glossary.json`。桌面术语表编辑器支持搜索和 JSON 导入导出，导入按原词合并。缓存键纳入实际用于本次翻译的术语表。
- **外挂 `.srt` 离线翻译**：直接跳过 VAD 与 ASR，仅调用 `aoidos-llm-worker` 完成离线翻译并复用同一套缓存与导出流程。

## 硬件探测与显存自动分级策略

桌面在后台探测，设置页先显示检测状态，读取结果后刷新。视频可以先播放。探测结束后，为当前媒体从片头或最近一次定位开始实时识别。全片任务在后台等候探测，期间保持独占推理。设置页与推理工厂复用同一次探测，驱动或设备变更后重启再检测。无头入口按需读取。

Windows 通过系统目录的 `vulkaninfo.exe --text --output` 读取显存。只在[独立显卡](https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDeviceType.html)中选择最大的单个[设备本地内存堆](https://docs.vulkan.org/refpages/latest/refpages/source/VkMemoryHeapFlagBits.html)。忽略共享堆、核显内存和随负载变化的预算。保留 `nvidia-smi` 路径。缺少工具、超时、退出失败或报告无效时，不采用这次命令的数据。无法确认 GPU 时使用轻量推荐，界面提示显存不可用。设置页的设备信息说明系统报告的硬件能力。Worker 单独加载推理后端，实际执行设备取决于驱动、模型和启动参数。

推荐使用硬件容量估算，6,144 MiB 和 10,240 MiB 分别为均衡档及高质量档起点。Apple Silicon 以统一内存的 65% 折算。推荐不会替换用户选择或强制下载模型。`AOIDOS_ASR_CPU=1` 和 `AOIDOS_LLM_GPU_LAYERS=0` 可分别指定 CPU 识别和翻译。下表为容量规划，系统合成器和视频硬解建议预留 1–2 GB，当前未按实时空闲显存分配各层。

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
- 桌面设置可查看探测到的显存或统一内存和推荐模型，选择下载源，查看传输进度和速率，暂停后继续传输，并清理闲置的下载暂存文件。模型摘要与断点文件命名和无头下载器共用。
