# 005 — 原生媒体播放闭环与真实音画驱动

- 状态：`in-progress`
- 依赖：[002 — 基础播放器：音画同步与 Slint/wgpu/libass 桥接](002-media-playback-and-render.md)

## 目标与范围

优先打通后端真实音视频播放闭环：完成 `aoidos-sdk-media-<target>`（LGPL FFmpeg + ISC `libass`）实机产物拉取与校验，补齐 `aoidos-kit::aoidos-media`（`native-ffmpeg` / `native-libass`）真实解码循环，接入 `echo-audio` 真实 `cpal` 音频流与 `echo-render` 真实 `wgpu` NV12/P010/ASS 纹理桥接，实现本地主流封装视频的真实画面、声音与 ASS/SSA 特效字幕同步播放。

## 设计与实施

- **`xtask fetch-sdk` 真实拉取**：从 `aoidos-sdk` GitHub Release 下载 `sdk-lock.toml` 锁定的 `media` / `ggml` / `asr-worker` / `llm-worker` 归档，校验 SHA-256 后原子解压至 `.toolchain/sdk/`。
- **`aoidos-media` 原生解码补齐**：在 `aoidos-kit::aoidos-media`（`native-ffmpeg`）实现 `av_read_frame`、`avcodec_send_packet` / `avcodec_receive_frame`、`swresample` 重采样与跨平台硬解探测（D3D11VA / VAAPI / VideoToolbox + 失败自动回退 CPU 软解），并在 `echo-media` 驱动双解复用器真实吐出视频帧、播放音轨与 16kHz Mono AI 预读音轨。
- **真实音频输出（`echo-audio`）**：接入 `cpal`（WASAPI / PipeWire / ALSA / CoreAudio）回调直接从 `AudioRingBuffer` 零分配消费，驱动 `AudioMasterClock`。
- **真实 GPU 渲染与 Slint 纹理桥接（`echo-render` + `echo-app`）**：使用 `wgpu` 加载已内置的 `nv12_to_rgba.wgsl` / `p010_to_rgba.wgsl` / `ass_overlay.wgsl` 完成 GPU 合成并输出至 Slint 图像控件（驱动不可用时自动回退至现有纯 Rust `FrameComposer`）。

## 验收与验证

- [ ] `cargo xtask fetch-sdk` 可在三平台自动拉取、校验并解压 `aoidos-sdk` 产物，篡改 SHA-256 时拒绝落盘。
- [ ] 本地 1080p H.264 / HEVC / AV1（8-bit NV12 & 10-bit P010）视频实现流畅音画同步播放，硬解失败无崩溃降级至 CPU 软解。
- [ ] 内嵌或外挂 `.ass` 特效字幕经 `libass` 光栅化叠加渲染位置与透明度正确。
- [ ] `cargo quality` 与无头 CLI `aoidos-echo-cli` 零 GUI 依赖铁律保持全绿。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo xtask fetch-sdk` + `cargo echo <sample.mkv>` | 画面、音频与 ASS 字幕同步播放 | 未执行 |

## 结果与剩余项

已完成：
- `xtask fetch-sdk` 真实 SHA-256 校验与原子解压；
- `echo-media::PlaybackPipeline` 双解复用有界队列（视频/音频/16kHz Mono AI 预读）与无 SDK 时的优雅软件降级；
- `echo-render::FrameComposer` 全像素格式支持（`Rgba8` / `Nv12` / `Yuv420p` / `P010` + ASS RGBA 叠加）；
- `echo-audio::SharedAudioBridge` 非阻塞实时回调桥接；
- `echo-app` 桌面播放主循环（`PlayerController::step_playback` 由音频缓冲驱动主时钟、自动载入同目录 `.srt`/`.ass`/`.ssa`）、英文锚定分语言表（`en`/`zh-Hans`/`zh-Hant`）、模块化 Slint UI 拆解与 `aoidos-platform`（`file-publication` + `crash-reporting`）接入。

剩余项：待 `aoidos-sdk` 发布正式 Release 后在 `aoidos-kit::aoidos-media` 补齐真实 FFmpeg/`libass` 帧解码循环，并接入 `cpal` 硬件音频设备与 `wgpu` GPU 纹理渲染。
