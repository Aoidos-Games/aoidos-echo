# 017 — 桌面全片翻译与缓存复用

- 状态：`done`
- 依赖：[006](006-ai-models-and-sidecar-inference.md)、[007](007-sqlite-wal-persistence-and-stability.md)、[015](015-desktop-video-import-and-live-ai-subtitles.md)

## 目标与范围

把全屏图标左侧的复制按钮换成全片翻译入口，使用用户提供的翻译图标。点击后顺序处理当前媒体音轨，并通过现有批译规则携带前文。完成后显示全片结果，替换逐步生成的实时字幕。相同媒体和推理配置下再次点击优先读取缓存。

## 设计与实施

- 桌面复用 `echo-cli` 的批处理与 SQLite 缓存，沿用 [AI 管线](../architecture/ai-pipeline/README.md) 的模型、语言、术语表和 Sidecar 契约。
- 正在翻译时保留播放及已有字幕。只在成功取得非空全片结果后替换字幕来源。切换媒体或有效推理设置后，旧任务不得更新当前会话。

## 验收与验证

- [x] 翻译按钮位于全屏图标左侧。字幕上的逐行复制仍可用。
- [x] 完整结果取代实时字幕，向前或向后定位后仍在对应时间显示。
- [x] 第二次点击复用完整缓存，修改有效模型或语言时采用新配置。
- [x] 无音轨、空结果、推理失败及切换媒体时保留正确的播放和字幕状态。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo test --locked -p echo-app --lib --bin aoidos-echo`、`cargo test --locked -p echo-cli` | 结果替换、代际、失败和取消 | Linux 定向通过 |
| Linux Xvfb、SDK v0.1.3、实际 ASR 和翻译模型 | 按钮生成全片双语字幕，重复点击复用缓存 | 预置旧缓存后仍启动全片计算，产出四条双语字幕并替换既有字幕。定位后显示对应结果，重复点击未启动新 Worker |
| Windows x64、SDK v1.0.0、`native_full_translation_survives_seeks` | 冷启动完成后在全新进程禁用两个 Worker，复用完整双语结果 | AV1 和 HEVC 各 4 段，时间戳、原文和译文逐项一致。两轮都按首段、末段、首段定位验证新代际字幕 |

## 结果与剩余项

控制条使用用户提供的 SVG 资源。SQLite 为桌面全片翻译保留独立缓存身份，同一媒体和配置可恢复按顺序生成的译文，结果作为可选字幕来源保留在当前播放会话。任务取消时终止注册的 Worker，已完成窗口与译文仍可续算。桌面结果直接应用于播放器。

Windows 使用[任务 016 的实测环境](016-offline-ai-workflow-review.md#windows-本机复验)。实时与全片会话共用新数据库，首开锁竞争修复见 [029](029-subtitle-cache-first-open.md)。在本机单次对照中，AV1 冷启动 6645 ms、缓存恢复 24 ms，HEVC 分别为 5995 ms 和 17 ms。计时仅覆盖全片翻译调用，未计入进程启动和播放器初始化。
