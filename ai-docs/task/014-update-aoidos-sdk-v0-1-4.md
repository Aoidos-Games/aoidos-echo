# 014 — 依次发布 aoidos-sdk 与 aoidos-echo v1.0.0

- 状态：`in-progress`
- 依赖：[005](005-native-media-playback-loop.md)、[006](006-ai-models-and-sidecar-inference.md)、[016](016-offline-ai-workflow-review.md) 的 SDK 能力与发布验收

## 目标与范围

先完成 `aoidos-sdk` 的实际体验审查并发布 v1.0.0。随后将 Echo 从 v0.1.3 切换到正式发布的 ABI 1 归档，完成兼容验收后再发布 Echo v1.0.0。原 v0.1.4 计划中 Apple Silicon 较低 macOS 部署目标的验收继续保留。[aoidos-sdk 部署目标与发版 PR](https://github.com/Aoidos-Games/aoidos-sdk/pull/16)

## 设计与实施

- SDK PR 纳入实际媒体、Seek 音频恢复和 ASR 设置的验证结果。按 SDK 仓库规则完成独立评审与 CI 后合并，再从已合并提交打包并发布 v1.0.0。
- 核对 SDK v1.0.0 正式 Release 的 `manifest.json`、`SHA256SUMS` 与归档，再更新 `sdk-lock.toml` 的版本、ABI、文件名与摘要。覆盖媒体、两份 Sidecar、独立 ggml 及已发布的 Linux 可选 CUDA 包。
- 用新包验证 C99 媒体桥、FFmpeg/libass、两个 Sidecar IPC 和 CLI。更新构建文档中与 SDK 版本绑定的运行时兼容说明。
- 检查 Apple Silicon 安装包内应用程序、动态库、插件与 Sidecar 的部署指令，按实际声明设置系统版本下限。运行验证同时记录构建 Runner 与被测运行系统版本。
- Echo PR 合并且发布准备验证通过后打 Echo v1.0.0 标签，确认三端安装包、独立 CLI、许可证与摘要随正式 Release 发布。
- 验收失败时回退锁文件，重新按 v0.1.3 下载并复验受影响入口。

## 验收与验证

- [x] 官方版本清单的 ABI 主版本为 1，锁定的三平台包与 CUDA 包摘要全部一致。
- [ ] 三平台重新安装 SDK 后，原生媒体播放、ASS、双 Sidecar 握手与 CLI 检查通过。
- [ ] 实际样片验证 AV1/AAC 播放、重复快进后的音频、语音识别、设置热切换及全片翻译缓存。记录 SDK 归档和平台，样片留在本地。
- [ ] macOS arm64 包记录实际部署版本，启动验证覆盖声明的最低系统版本，或明确记录实测环境缺口。
- [ ] SDK 与 Echo 的 v1.0.0 归档均可从正式 Release 获取并校验，Echo 锁定 SDK v1.0.0 的实际摘要。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo xtask fetch-sdk`、`cargo quality` | 安装正式 SDK，全仓门禁通过 | 见[任务 019](019-sdk-v1-and-layered-tests.md) |
| 三平台 Nightly 原生检查 | 播放、定位与 Worker IPC 正常 | 待执行 |
| macOS arm64 原生包与 Mach-O 检查 | 安装包声明与所带二进制兼容 | 待执行 |

## 结果与剩余项

SDK v1.0.0 已发布。Echo 已按[任务 019](019-sdk-v1-and-layered-tests.md)切换组件锁，仍待三端验收与 Echo 发布。内嵌音频和字幕轨 API 的验收继续由 [010](010-slint-drawers-model-center-and-packaging.md) 跟踪。
