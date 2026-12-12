# 渲染与界面架构

## Slint + `wgpu` 视频合成与一期 `libass` 分层字幕管线

为兼顾“AI 双语字幕的现代交互质感”与“番剧/影视内嵌特效 ASS 字幕的完整还原”，采用**双层字幕渲染架构**：

1. **AI 双语字幕与普通文本字幕（SRT / WebVTT）-> Slint 原生叠加层**
   - UI 框架采用 **Slint**（`wgpu` / FemtoVG 渲染路径，明确避开 Skia，控制包体体积与跨平台一致性），渲染后端在 Windows 使用 DX12/Vulkan、Linux 使用 Vulkan、macOS 使用 Metal，自动硬件渲染未能启动时使用 Slint 软件后端。
   - 支持淡入淡出动效、双语字号/配色/描边/半透明背景自定义，以及**鼠标悬停暂停、点击字幕跳转时间点、拖拽微调字幕位置**等原生交互能力。
2. **复杂特效字幕（ASS / SSA）-> 一期 `libass` + `wgpu` 纹理叠加**
   - 直接集成 `aoidos-sdk-media-<target>` 提供的 `libass`（ISC 许可）动态库。
   - 渲染时按当前 PTS 将 ASS 矢量字幕光栅化为带 Alpha 通道的 RGBA 位图，上传至 `wgpu` 独立叠加纹理，在合成阶段直接与视频帧融合，完整保留多轨道排版、字体特效与卡拉 OK 动效。

## 视频帧通路

- **当前桌面通路**：Slint 1.19.1 的 FemtoVG WGPU 后端与视频合成共享设备及队列。桌面适配器将 WGSL 合成后的 RGBA 纹理直接交给 Slint，保留 `FrameComposer` 软件回退。默认直接选择 FemtoVG WGPU，省去临时适配器枚举。自动启动失败或选到未显式允许的 CPU 适配器时，在新进程中以 Slint 软件后端重试一次。SDK v0.1.3 的原生 FFmpeg 桥输出软件 RGBA8，NV12/P010 着色器目前通过离屏测试验收。
- **首版通路（通用稳定）**：硬解后经 `av_hwframe_transfer_data` 将 `NV12` / `P010` 帧读回系统内存，通过 `wgpu::Queue::write_texture` 上传至 Y/UV 纹理，在 WGSL Fragment Shader 中完成色彩空间转换（BT.709 / BT.2020）并与 `libass` RGBA 叠加纹理合成，将输出纹理桥接至 Slint 图像控件渲染。
- **后续演进（显存零拷贝）**：在通用通路稳定后，按平台逐步引入显存零拷贝导入（Windows `ID3D11Texture2D`、Linux `DMA-BUF`、macOS `IOSurface`），保持 `echo-render` 对外帧提交流程不变。

## 桌面视觉体验与模块化 Slint 结构

窗口壳使用 Slint 无边框、系统窗口移动和窗口大小调整。macOS 使用透明标题栏与全尺寸内容视图，将左侧 AppKit 交通灯保留在界面上。工具栏为交通灯预留空间。Windows 与 Linux 使用 Slint 绘制窗口按钮，通过窗口系统执行关闭、最小化和最大化。Windows 按右侧顺序布局，Linux 根据 GNOME 或 KDE 的窗口按钮配置确定两侧的按钮和顺序，其他桌面使用右侧默认布局。播放器内容区提供独立的全屏动作。[Slint Window](https://docs.slint.dev/latest/docs/slint/reference/window/window/) [Slint WindowMoveArea](https://docs.slint.dev/latest/docs/slint/reference/window/windowmovearea/)

标题栏、欢迎页和视频画布采用不透明底色。默认窗口化尺寸按当前屏幕物理宽、高各 50% 计算，并受 Slint 逻辑最小尺寸约束。可定位的平台居中，Wayland 交给合成器放置。支持窗口透明合成时裁切外侧四角，最大化和全屏恢复直角。应用使用 Slint 随系统更新的 DPI，标题栏非按钮区域的双击请求系统切换全屏。播放时，标题栏和底部播控随指针活动显示，空闲时同步淡出。指针停在任一栏、暂停播放或打开设置时保留两栏。

文件选择器、拖放、最近播放记录与启动参数共用媒体打开流程。当前 winit 在 Windows、macOS 和 X11 上提供文件拖放事件；Wayland 欢迎页提供文件选择入口和快捷键。最近播放只记录呈现首帧的视频，最多保留五项。同名视频显示区分用的目录，悬停及辅助技术可读取完整路径。记录在后台串行合并并原子替换，锁被其他实例占用时重试，退出时给予两秒排空时间。损坏记录可从空列表恢复，无法转为 UTF-8 的路径保留在当前会话。关闭文件选择器时保留当前页面或视频。文件位置见[本地数据存放位置](../foundation/storage.md)。

macOS 从系统应用菜单或 `⌘+,` 打开设置。Windows 和 Linux 从标题栏右侧齿轮或 `Ctrl+,` 打开。构建时选择窗口基组件，只有 macOS 注册 Slint 原生菜单，Windows 的透明合成可继续裁切窗口圆角。欢迎页按钮、拖放与 `Ctrl/⌘+O` 提供文件入口。从设置中打开视频时，呈现首帧后收起设置面板。设置面板集中管理界面语言、播控自动隐藏、离线 AI 状态以及内置语音识别和翻译模型。下载复用断点续传和校验流程，已安装模型可独立按角色选择。修改模型后在下一次打开视频时采用新设置，显式模型路径环境变量仍优先。配置文件位置见[本地数据存放位置](../foundation/storage.md)。

- `ui/tokens.slint` 统一影院色彩、文字、间距、圆角和动画时长。`ui/icons/` 使用仓库原创的 SVG 线性图标。`ui/assets/` 内置透明矢量标志。欢迎页使用 Slint 绘制与标志呼应的圆弧及响应光效。图标按钮提供当前语言的悬停说明及辅助功能名称。
- `ui/atoms/` 封装可复用的基础控件与交互，包括图标、按钮、开关和圆角裁切。原子只接收显示和交互参数，发出控件事件。共享布局原子让固定高度的开关、图标和按钮与行内容垂直居中。圆角裁切用于视频与装饰图案。
- `ui/components/` 将基础控件组合为标题栏、播控栏、欢迎面板和双语字幕叠层。设置面板在此层组织通用和离线 AI 两页，负责选项与模型列表的布局。
- `ui/screens/` 装配成品窗口，绑定 Rust 提供的设置、模型和播放状态，并把组件事件转交相应回调。`screens/main.slint` 是桌面编译入口，以系统 DPI 绘制画布与界面。共享逻辑尺寸从 `ui/tokens.slint` 读取，只有窗口平台适配层负责物理尺寸与逻辑坐标换算。
- `src/window_chrome.rs` 通过 winit 接收窗口事件，`src/window_chrome/platform/` 按平台适配窗口属性、能力和按钮布局。整行标题栏由 `ui/components/top_bar.slint` 统一设计，窗口按钮共用 `window_control.slint`。`src/recent_history.rs` 在桌面层管理最近播放记录。

## 国际化（i18n）与文本规范

- **英文规范锚点与独立语言包**：按“一语言一对照表”维护 `crates/echo-core/i18n/<locale>.toml`（以 `en.toml` 为唯一规范锚点与按词条回退兜底，`zh-Hans.toml`、`zh-Hant.toml` 等各语言独立成表），单元测试自动校验所有语言包与 `en.toml` 词条键集合完全一致。
- **界面文案原则**：遵循现代原生播放器克制简洁的文案风格，避免在主界面暴露开发调试命令或冗余内部术语；设置中的语言选项即时生效，并保存到下次启动。
