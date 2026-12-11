# 005 — 原生媒体播放闭环与真实音画驱动

- 状态：`implemented`
- 依赖：[002 — 基础播放器：音画同步与 Slint/wgpu/libass 桥接](002-media-playback-and-render.md)

## 目标与范围

优先打通后端真实音视频播放闭环：完成 `aoidos-sdk-media-<target>`（LGPL FFmpeg + ISC `libass`）实机产物拉取与校验，补齐 `aoidos-kit::aoidos-media`（`native-ffmpeg` / `native-libass`）真实解码循环，接入 `echo-audio` 真实 `cpal` 音频流与 `echo-render` 真实 `wgpu` NV12/P010/ASS 纹理桥接，实现本地主流封装视频的真实画面、声音与 ASS/SSA 特效字幕同步播放。

## 设计与实施

- **`xtask fetch-sdk` 真实拉取**：从 `aoidos-sdk` GitHub Release 下载 `sdk-lock.toml` 锁定的 `media` / `ggml` / `asr-worker` / `llm-worker` 归档，校验 SHA-256 后原子解压至 `.toolchain/sdk/`。
- **`aoidos-media` 原生解码补齐**：在 `aoidos-kit::aoidos-media`（`native-ffmpeg`）实现 `av_read_frame`、`avcodec_send_packet` / `avcodec_receive_frame`、`swresample` 重采样与跨平台硬解探测（D3D11VA / VAAPI / VideoToolbox + 失败自动回退 CPU 软解），并在 `echo-media` 驱动双解复用器真实吐出视频帧、播放音轨与 16kHz Mono AI 预读音轨。
- **真实音频输出（`echo-audio`）**：接入 `cpal`（WASAPI / PipeWire / ALSA / CoreAudio）回调直接从 `AudioRingBuffer` 零分配消费，驱动 `AudioMasterClock`。
- **真实 GPU 渲染与 Slint 纹理桥接（`echo-render` + `echo-app`）**：使用 `wgpu` 加载已内置的 `nv12_to_rgba.wgsl` / `p010_to_rgba.wgsl` / `ass_overlay.wgsl` 完成 GPU 合成并输出至 Slint 图像控件（驱动不可用时自动回退至现有纯 Rust `FrameComposer`）。

## 验收与验证

- [x] `cargo xtask fetch-sdk` 可在三平台自动拉取、校验并解压 `aoidos-sdk` 产物，篡改 SHA-256 时拒绝落盘。
- [ ] 本地 1080p H.264 / HEVC / AV1（8-bit NV12 & 10-bit P010）视频实现流畅音画同步播放，硬解失败无崩溃降级至 CPU 软解（待接入真实 `cpal` / `wgpu` 硬件输出与 `aoidos-sdk v0.1.1` 跨发行版 `--disable-bzlib` 打包后补齐实机验收）。
- [x] 内嵌或外挂 `.ass` 特效字幕经 `DynamicAssRenderer`（优先原生 `libass`）光栅化叠加渲染链路已打通。
- [x] `cargo quality` 与无头 CLI `aoidos-echo-cli` 零 GUI 依赖铁律保持全绿。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo xtask fetch-sdk --base-url https://github.com/Aoidos-Games/aoidos-sdk/releases/download/v0.1.0` | 下载、校验 SHA-256 并解压至 `.toolchain/sdk/` | 通过（`aoidos-sdk v0.1.0` 正式 Release 15 个产物已发布并校验落盘） |
| `cargo test -p echo-media --features native-media`（链接 `v0.1.0`） | 无符号缺失完成原生链接 | 编译链接通过（记录 Fedora `libbz2.so.1.0` 跨发行版差异，后续 `aoidos-sdk v0.1.1` 加 `--disable-bzlib`） |
| `cargo quality` | 格式化、分层、clippy 与全部单测通过 | 通过（30/30 单测 + `--all-features` clippy 全绿） |

## 结果与剩余项

已完成：
- `aoidos-sdk v0.1.0` 三平台正式 Release（含稳定 C99 桥接库 `aoidos_ffmpeg_bridge`、`libass`、`ggml` 与双 Sidecar Worker）与 [sdk-lock.toml](../../sdk-lock.toml) 真实 SHA-256 锁定；
- `xtask fetch-sdk` 实机下载、SHA-256 校验与原子解压闭环；
- `aoidos-kit::aoidos-media` 对接 `aoidos_ffmpeg_bridge` C99 ABI 与 `echo-media` / `echo-app` `native-media` feature 透传；
- `echo-media::PlaybackPipeline` 双解复用有界队列（视频/音频/16kHz Mono AI 预读）、`DynamicAssRenderer`（原生 `libass` 优先 + 优雅降级）；
- `echo-render::FrameComposer` 全像素格式支持（`Rgba8` / `Nv12` / `Yuv420p` / `P010` + ASS RGBA 叠加）与 `echo-audio::SharedAudioBridge` 非阻塞回调桥接；
- `echo-app` 桌面播放主循环（`PlayerController::step_playback`）、英文锚定分语言表（`en`/`zh-Hans`/`zh-Hant`）、模块化 Slint UI 拆解与 `aoidos-platform`（`file-publication` + `crash-reporting`）接入。

外部验收待补：后续在 `aoidos-sdk v0.1.1` 补充 `--disable-bzlib` 消除 Ubuntu/Fedora soname 差异，并在宿主具备 ALSA/GPU 驱动环境时补齐 `cpal` 硬件音频设备与 `wgpu` 纹理直出实机冒烟。
