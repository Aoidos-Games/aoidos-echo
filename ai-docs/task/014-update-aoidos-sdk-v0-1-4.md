# 014 — 更新 aoidos-sdk 至 v0.1.4

- 状态：`planned`
- 依赖：[005](005-native-media-playback-loop.md)、[006](006-ai-models-and-sidecar-inference.md)、aoidos-sdk v0.1.4 正式发布

## 目标与范围

从 v0.1.3 切换到 v0.1.4 的 ABI 1 预编译运行时，消费显式设置较低 macOS 部署目标的 arm64 构建。以正式发布的二进制与校验清单作为兼容和锁定依据。[aoidos-sdk 部署目标与发版 PR](https://github.com/Aoidos-Games/aoidos-sdk/pull/16)

## 设计与实施

- 核对 SDK Release 的 `manifest.json`、`SHA256SUMS` 与归档，再更新 `sdk-lock.toml` 的版本、ABI、文件名与摘要。覆盖媒体、两份 Sidecar、独立 ggml 及已发布的 Linux 可选 CUDA 包。
- 用新包验证 C99 媒体桥、FFmpeg/libass、两个 Sidecar IPC 和 CLI。更新构建文档中与 SDK 版本绑定的运行时兼容说明。
- 检查 Apple Silicon 安装包内应用程序、动态库、插件与 Sidecar 的部署指令，按实际声明设置系统版本下限。运行验证同时记录构建 Runner 与被测运行系统版本。
- 验收失败时回退锁文件，重新按 v0.1.3 下载并复验受影响入口。

## 验收与验证

- [ ] 官方版本清单的 ABI 主版本为 1，锁定的三平台包与 CUDA 包摘要全部一致。
- [ ] 三平台重新安装 SDK 后，原生媒体播放、ASS、双 Sidecar 握手与 CLI 检查通过。
- [ ] macOS arm64 包记录实际部署版本，启动验证覆盖声明的最低系统版本，或明确记录实测环境缺口。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo xtask fetch-sdk`、`cargo quality` | 安装新锁定 SDK，全仓门禁通过 | 待发布并实施 |
| 三平台 Nightly 原生检查 | 播放、定位与 Worker IPC 正常 | 待执行 |
| macOS arm64 原生包与 Mach-O 检查 | 安装包声明与所带二进制兼容 | 待执行 |

## 结果与剩余项

版本更新单独立项，等待上游正式发布。内嵌音频和字幕轨 API 的验收继续由 [010](010-slint-drawers-model-center-and-packaging.md) 跟踪。
