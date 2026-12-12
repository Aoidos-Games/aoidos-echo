# 渲染与界面架构

## Slint + `wgpu` 视频合成与一期 `libass` 分层字幕管线

为兼顾“AI 双语字幕的现代交互质感”与“番剧/影视内嵌特效 ASS 字幕的完整还原”，采用**双层字幕渲染架构**：

1. **AI 双语字幕与普通文本字幕（SRT / WebVTT）-> Slint 原生叠加层**
   - UI 框架采用 **Slint**（`wgpu` / FemtoVG 渲染路径，明确避开 Skia，控制包体体积与跨平台一致性），渲染后端在 Windows 使用 DX12/Vulkan、Linux 使用 Vulkan、macOS 使用 Metal，异常时回退 `wgpu` 软件渲染 / WARP。
   - 支持淡入淡出动效、双语字号/配色/描边/半透明背景自定义，以及**鼠标悬停暂停、点击字幕跳转时间点、拖拽微调字幕位置**等原生交互能力。
2. **复杂特效字幕（ASS / SSA）-> 一期 `libass` + `wgpu` 纹理叠加**
   - 直接集成 `aoidos-sdk-media-<target>` 提供的 `libass`（ISC 许可）动态库。
   - 渲染时按当前 PTS 将 ASS 矢量字幕光栅化为带 Alpha 通道的 RGBA 位图，上传至 `wgpu` 独立叠加纹理，在合成阶段直接与视频帧融合，完整保留多轨道排版、字体特效与卡拉 OK 动效。

## 视频帧通路

- **当前桌面通路**：Slint 1.19.1 的 FemtoVG WGPU 后端与视频合成共享设备及队列。桌面适配器将 WGSL 合成后的 RGBA 纹理直接交给 Slint，保留 `FrameComposer` 软件回退。自动后端启动失败时，在新进程中以 Slint 软件后端重试一次。SDK v0.1.3 的原生 FFmpeg 桥输出软件 RGBA8，NV12/P010 着色器目前通过离屏测试验收。
- **首版通路（通用稳定）**：硬解后经 `av_hwframe_transfer_data` 将 `NV12` / `P010` 帧读回系统内存，通过 `wgpu::Queue::write_texture` 上传至 Y/UV 纹理，在 WGSL Fragment Shader 中完成色彩空间转换（BT.709 / BT.2020）并与 `libass` RGBA 叠加纹理合成，将输出纹理桥接至 Slint 图像控件渲染。
- **后续演进（显存零拷贝）**：在通用通路稳定后，按平台逐步引入显存零拷贝导入（Windows `ID3D11Texture2D`、Linux `DMA-BUF`、macOS `IOSurface`），保持 `echo-render` 对外帧提交流程不变。

## 桌面视觉体验与模块化 Slint 结构

- 结合 Slint 原生属性动画与平台原生毛玻璃效果（Windows Mica/Acrylic、macOS Vibrancy），打造轻量化悬浮控制栏与侧边栏抽屉。
- `crates/echo-app/ui/` 采用模块化目录拆分（`build.rs` 监听整个 `ui/` 目录）：
  - `ui/tokens.slint`：`EchoTheme` 全局视觉设计 Token（色彩、玻璃层阶、圆角、高度）；
  - `ui/components/top_bar.slint`：`EchoTopBar`（媒体标题、状态徽章与语言切换胶囊）；
  - `ui/components/subtitle_overlay.slint`：`EchoSubtitleOverlay`（悬浮双语字幕叠层与半透明暗色背板）；
  - `ui/components/control_bar.slint`：`EchoControlBar`（底部播控栏）；
  - `ui/main.slint`：薄窗口组合根 `EchoMainWindow`。

## 国际化（i18n）与文本规范

- **英文规范锚点与独立语言包**：按“一语言一对照表”维护 `crates/echo-core/i18n/<locale>.toml`（以 `en.toml` 为唯一规范锚点与按词条回退兜底，`zh-Hans.toml`、`zh-Hant.toml` 等各语言独立成表），单元测试自动校验所有语言包与 `en.toml` 词条键集合完全一致。
- **界面文案原则**：遵循现代原生播放器克制简洁的文案风格，避免在主界面暴露开发调试命令或冗余内部术语；右上角提供轻量语言切换胶囊支持实时无重启切换。
