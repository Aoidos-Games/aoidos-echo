# 002 — 基础播放器：音画同步与 Slint/wgpu/libass 桥接

- 状态：`planned`
- 依赖：[001 — Workspace 骨架与 `xtask fetch-sdk`](001-workspace-and-sdk-fetch.md)

## 目标与范围

完成 `echo-core`、`echo-media`（基于 `aoidos-kit::aoidos-media` 安全抽象）、`echo-audio`、`echo-render` 与 `echo-app` 基础桌面播放器闭环：打通硬解自动探测与 CPU 软解降级、音频主时钟同步、NV12/P010 WGSL 着色器渲染、`libass` RGBA 特效字幕叠加、Slint 纹理桥接、基础播控（播放/暂停/Seek/倍速/音量/播放列表）与静态内嵌/外挂 `.srt` / `.ass` 字幕显示。

## 设计与实施

- 遵循[媒体与音频管线](../architecture/media/README.md)与[渲染与界面架构](../architecture/render/README.md)。
- 首版视频通路采用 `av_hwframe_transfer_data` + `wgpu::Queue::write_texture` + BT.709/BT.2020 WGSL Fragment Shader。
- 音频回调严格遵守无锁 `ringbuf` 约束，禁止堆分配与阻塞 I/O。

## 验收与验证

- [ ] 三平台（D3D11VA / VAAPI / VideoToolbox）可正常播放主流封装视频，硬解不可用时无崩溃自动回退软解。
- [ ] 音画同步在正常与倍速播放下稳定，Seek 后画面、音频与静态字幕时间一致。
- [ ] `echo-core` 状态机与字幕索引单测通过且满足 Miri 门控。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality` | 全量检查通过 | 未执行 |

## 结果与剩余项

待 001 完成后启动。
