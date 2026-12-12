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
- [ ] 本地 1080p H.264 / HEVC / AV1（8-bit NV12 与 10-bit P010）实现流畅音画同步播放，硬解失败时降级至 CPU。保留三端物理设备与 AV1 回退验收。
- [x] 内嵌或外挂 `.ass` 特效字幕经 `DynamicAssRenderer`（优先原生 `libass`）光栅化叠加渲染链路已打通。
- [x] `cargo quality` 与无头 CLI `aoidos-echo-cli` 零 GUI 依赖铁律保持全绿。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo xtask fetch-sdk --base-url https://github.com/Aoidos-Games/aoidos-sdk/releases/download/v0.1.0` | 下载、校验 SHA-256 并解压至 `.toolchain/sdk/` | 通过（`aoidos-sdk v0.1.0` 正式 Release 15 个产物已发布并校验落盘） |
| `cargo test --locked -p echo-media --features native-media`（正式 SDK 0.1.2，Fedora 44） | 原生媒体链接与测试 | 12 项通过，未加载额外的 bzip2 兼容库 |
| `native_playback_presents_frames_and_seeks`（正式 SDK 0.1.2，1080p H.264 和 10 位 HEVC） | 呈现连续视频帧并在 Seek 后显示目标位置附近的帧 | 两种片源均通过 |
| `native_live_subtitles_recover_after_seeks`（正式 SDK 0.1.2 和已安装的模型） | 暂停后连续 Seek，恢复新代际的双语字幕 | 通过 |
| `native_playback_presents_av1_frames_and_seeks`（正式 SDK 0.1.2，1080p 10 位 AV1） | 缺少硬解设备时仍能呈现视频帧 | 失败。SDK AV1 解码器无法获取可用像素格式，SDK 未打包 AV1 软件解码器 |
| wgpu Vulkan llvmpipe 离屏读回 | NV12/P010/YUV420P/RGBA 与裁边 ASS 叠加和 CPU 合成一致 | 通过，逐通道最大差值为 1 |
| Slint 桌面冒烟（Linux Wayland、Mesa llvmpipe） | GPU 纹理导入后进入实际绘制，软件后端可显示同一视频帧，注入启动失败时自动重试软件后端 | 通过 GPU 与软件窗口截图断言和回退子进程测试。Linux CI 已配置 Xvfb 执行同一组测试 |
| `device_callback_consumes_pcm_and_resets_clock_after_seek`（ALSA 空输出设备） | 实际 CPAL 回调消费 PCM，Seek 后重置时钟 | 通过。物理音频设备另行验收 |
| `cargo test --locked -p echo-audio --features device-output` | 5.1 中置声道进入左右声道、满幅下混不削顶、整数 PCM 转换正确 | 通过 |
| 两个全新的 Ubuntu 24.04 容器依次执行 CI APT 步骤 | 相同版本计划命中同一缓存键 | 通过。含图形冒烟的清单首次下载 90.5 MB 的 `.deb`，复用后下载 0 B |
| `long_surround_gap_fills_available_capacity_in_one_tick`、`decode_error_stops_playback_and_is_not_retried_until_open` | 补静音跟上播放消耗，终止性错误停止播放并保留诊断 | 通过 |
| `cargo quality` | 格式化、分层、Clippy 与工作区单测通过 | 通过，63 项单测。显式执行了窗口和音频设备冒烟测试 |

## 结果与剩余项

已完成：
- `aoidos-sdk v0.1.0` 三平台正式 Release（含稳定 C99 桥接库 `aoidos_ffmpeg_bridge`、`libass`、`ggml` 与双 Sidecar Worker）与 [sdk-lock.toml](../../sdk-lock.toml) 真实 SHA-256 锁定；
- `xtask fetch-sdk` 实机下载、SHA-256 校验与原子解压闭环；
- `aoidos-kit::aoidos-media` 对接 `aoidos_ffmpeg_bridge` C99 ABI 与 `echo-media` / `echo-app` `native-media` feature 透传；
- `echo-media::PlaybackPipeline` 双解复用有界队列（视频/音频/16kHz Mono AI 预读）、`DynamicAssRenderer`（原生 `libass` 优先 + 优雅降级）；
- `echo-render::FrameComposer` 全像素格式支持（`Rgba8` / `Nv12` / `Yuv420p` / `P010` + ASS RGBA 叠加）与 `echo-audio::SharedAudioBridge` 非阻塞回调桥接；
- `echo-app` 桌面播放主循环（`PlayerController::step_playback`）、英文锚定分语言表（`en`/`zh-Hans`/`zh-Hant`）、模块化 Slint UI 拆解与 `aoidos-platform`（`file-publication` + `crash-reporting`）接入。

正式 SDK 0.1.2 已通过 `--disable-bzlib` 消除上述 Ubuntu/Fedora soname 差异。桌面接入 CPAL 设备输出以及 Slint 1.19.1 的 wgpu 纹理桥接。现有 SDK 的 C 桥输出软件 RGBA8，还需独立验证硬解失败回退、原生 NV12/P010 直通以及三平台的物理音频、显卡设备。[SDK 0.1.2](https://github.com/Aoidos-Games/aoidos-sdk/releases/tag/v0.1.2)
