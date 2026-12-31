# 媒体与音频管线（规划）

## 双解复用器职责划分

对同一本地视频文件打开两个独立的只读解复用上下文：

- **播放解复用器（Playback Demuxer）**：位于 `echo-media`，按当前播放位置与倍速读取视频包、主音轨包及内嵌字幕包；桌面模式由后台线程独占解复用器，打开媒体、Seek 与解码均在该线程执行。Slint 在每次更新时收取有界队列中的视频和音频数据。连续 Seek 清空待消费数据，仅交付最新定位的结果。
- **AI 预读解复用器（AI Prefetch Demuxer）**：位于 `echo-media`，读取选定识别音轨，始终超前播放进度（PTS）**15–30 秒**，经重采样输出 **16kHz 单声道 PCM** 流送往 Sidecar。用户切换识别音轨或触发 Seek 时，立即丢弃旧预读缓冲并从新 PTS 重新抽取。

## 当前轨道与后端显示

锁定的 SDK v1.0.0 通过媒体桥返回默认音轨，AI 预读使用该轨道。桌面「设置 → 轨道」显示这条音轨及实际的视频解码后端，并读取运行中的两个 Sidecar 在 IPC 握手中报告的后端名称。字幕可切换为自动、实时 AI、同名外挂 SRT、同名外挂 ASS/SSA 或关闭，按媒体和渲染后端提供可用选项。切换保留当前播放状态和时钟。内嵌轨道枚举、选择与解码仍需 SDK 媒体桥和 Kit 安全接口支持。

## 视频硬件解码与降级

- 优先按平台顺序探测硬解后端：Windows `D3D11VA`、Linux `VAAPI` / `Vulkan Video`、macOS `VideoToolbox`。
- 任一硬解初始化失败、不支持当前编码格式/色深或运行期设备丢失时，自动回退至 FFmpeg CPU 软解，并向状态层上报降级诊断，不中断播放。
- 原生媒体打开失败或解码、Seek 最终返回错误时，桌面停止播放、释放该媒体的解码与音频输出，并显示错误。打开新媒体时清除故障状态。
- 运行时链接的 FFmpeg（LGPL）与 `libass`（ISC）动态库严格来自 `aoidos-sdk-media-<target>`，所有纯 C FFI 与 `unsafe` 边界统一收口在 `aoidos-kit::aoidos-media`（零 `cxx`，零编译期 `libclang` 依赖），`echo-media` 仅以纯安全 Rust 消费其 `MediaDecoder`、`AssRenderer` 与 `AudioPcmChunk::into_asr_pcm_16k_mono()` 抽象。

## 音频输出与主同步时钟

- `echo-audio` 使用 `cpal`（WASAPI / ALSA / PulseAudio / PipeWire / CoreAudio）配合无锁环形缓冲区 `ringbuf` 驱动音频播放。
- 桌面输出按设备回调实际消费的 PCM 推进时钟。输出设备为双声道时，环绕声按输入布局下混，保留中置和环绕声。Seek 会清除旧代际缓冲，并按音频块时间戳裁剪旧样本或为间隙补静音。音轨播完后，剩余视频按软件时钟继续播放。
- 音频时钟作为音画同步的主时钟（Audio Master Clock）：视频渲染管线按音频已播放 PTS 决定帧呈现时机，倍速播放与暂停/恢复由主时钟统一驱动。
- 字幕缓存以当前主时钟 PTS 为查询键检索双语字幕条目。
