# 010 — Slint 抽屉面板（模型中心、术语表、播放列表）与三端发版打包

- 状态：`in-progress`
- 依赖：[006](006-ai-models-and-sidecar-inference.md)、[007](007-sqlite-wal-persistence-and-stability.md)、[009](009-slint-playback-controls-and-interactive-subtitles.md)

## 目标与范围

Slint 前端视觉打磨第三阶段与最终发版收口：完成右侧滑出式毛玻璃抽屉（播放列表、音轨/字幕轨、术语表编辑器）并扩展设置中的模型管理，以及 Windows MSI、macOS DMG、Linux AppImage 与独立 `aoidos-echo-cli` 的三端自动化打包发布流。

## 设计与实施

- **右侧滑出式毛玻璃抽屉**：
  - **播放列表**：标题栏打开右侧抽屉，可多选追加、拖放视频、拖拽排序、使用按钮上移或下移、移除和切换条目。当前媒体自然播完后接着播放下一项，最后一项停在末帧。队列顺序保存到本地缓存，恢复时删除失效路径。底部控件显示当前和总时长，提供回到开头、双击切到上一项和切到下一项。
  - **轨道面板**：音频识别轨与字幕轨切换、硬件解码与 AI 后端状态徽章。
  - **术语表（Glossary）编辑器**：系列剧专有名词表可视化增删改查与 JSON 导入导出。
- **设置中的模型管理**：在 [008 的下载与模型选择](008-slint-design-system-and-window-chrome.md)基础上，自动展示本机显存/统一内存与推荐档位卡片，支持镜像源一键切换（HF / HF 镜像 / ModelScope / 自定义 URL）、下载速度/进度条、暂停与断点续传、可选 CUDA 插件一键安装与磁盘空间清理。
- **三端发布打包（`cargo xtask package` + GitHub Release）**：
  - 构建 Windows MSI、macOS DMG（arm64）、Linux AppImage，以及独立零 GUI 的 `aoidos-echo-cli` 便携包。
  - 随安装包严格附带 GPLv3 `LICENSE` 与完整 `THIRD_PARTY_LICENSES/`，控制本体安装包体积在 50–150 MB 区间（模型与可选 CUDA 插件按需下载）。

## 验收与验证

- [x] 播放列表抽屉支持追加、排序、移除、切换与停在队尾。
- [x] 缓存保留播放顺序，启动及抽屉展开期间清理失效路径。起始键单击回到当前视频开头，双击切换上一项，末尾键切到下一项。
- [ ] 模型下载进度、镜像切换与轨道及术语表编辑均可端到端生效。
- [ ] 三平台干净环境安装启动无缺失动态库报错，许可证与 `SHA256SUMS` 清单完整。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality` | 全仓格式、分层、Clippy、测试和 hooks | 通过 |
| `cargo test --locked -p echo-app --features native-media --test native_playback` | 正常结束与收尾、暂停定位、重播和解码恢复 | 五项通过。控制器测试另覆盖声明时长超过实际音视频和 1 fps 末帧保持播放 |
| Linux Xvfb，133% | 批量添加、拖动排序、键盘切换、缓存恢复和连播 | 在最小窗口验证队列、拖动到边缘时滚动及前后导航。在视频播放时验证双击起始键、末尾键、暂停和自然结束。重启和展开抽屉时均清除了已删除的临时媒体副本 |
| `cargo xtask package` + Release 工作流 | 产出三平台桌面安装包、独立 CLI 包与校验清单 | 未执行 |

## 结果与剩余项

本轮实施播放列表。轨道、术语表、模型管理扩展和打包仍待实施。
