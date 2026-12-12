# 010 — Slint 抽屉面板（模型中心、术语表、播放列表）与三端发版打包

- 状态：`planned`
- 依赖：[006](006-ai-models-and-sidecar-inference.md)、[007](007-sqlite-wal-persistence-and-stability.md)、[009](009-slint-playback-controls-and-interactive-subtitles.md)

## 目标与范围

Slint 前端视觉打磨第三阶段与最终发版收口：完成右侧滑出式毛玻璃抽屉（播放列表、音轨/字幕轨、术语表编辑器）并扩展设置中的模型管理，以及 Windows MSI、macOS DMG、Linux AppImage 与独立 `aoidos-echo-cli` 的三端自动化打包发布流。

## 设计与实施

- **右侧滑出式毛玻璃抽屉**：
  - **播放列表与轨道面板**：拖拽排序、连播切换、音频识别轨与字幕轨切换、硬件解码/AI 后端实时状态徽章（Vulkan / Metal / CUDA / CPU）。
  - **术语表（Glossary）编辑器**：系列剧专有名词表可视化增删改查与 JSON 导入导出。
- **设置中的模型管理**：在 [008 的下载与模型选择](008-slint-design-system-and-window-chrome.md)基础上，自动展示本机显存/统一内存与推荐档位卡片，支持镜像源一键切换（HF / HF 镜像 / ModelScope / 自定义 URL）、下载速度/进度条、暂停与断点续传、可选 CUDA 插件一键安装与磁盘空间清理。
- **三端发布打包（`cargo xtask package` + GitHub Release）**：
  - 构建 Windows MSI、macOS DMG（arm64）、Linux AppImage，以及独立零 GUI 的 `aoidos-echo-cli` 便携包。
  - 随安装包严格附带 GPLv3 `LICENSE` 与完整 `THIRD_PARTY_LICENSES/`，控制本体安装包体积在 50–150 MB 区间（模型与可选 CUDA 插件按需下载）。

## 验收与验证

- [ ] 右侧抽屉滑入滑出动效流畅，模型下载进度、镜像切换与术语表编辑均可端到端生效。
- [ ] 三平台干净环境安装启动无缺失动态库报错，许可证与 `SHA256SUMS` 清单完整。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo xtask package` + Release 工作流 | 产出三平台桌面安装包、独立 CLI 包与校验清单 | 未执行 |

## 结果与剩余项

待 006、007、009 完成后启动。
