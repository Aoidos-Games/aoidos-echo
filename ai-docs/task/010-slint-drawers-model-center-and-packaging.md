# 010 — Slint 抽屉面板（模型中心、术语表、播放列表）与三端发版打包

- 状态：`in-progress`
- 依赖：[006](006-ai-models-and-sidecar-inference.md)、[007](007-sqlite-wal-persistence-and-stability.md)、[009](009-slint-playback-controls-and-interactive-subtitles.md)

## 目标与范围

Slint 前端视觉打磨第三阶段与最终发版收口：完成右侧滑出式毛玻璃抽屉（播放列表、术语表编辑器），并在设置中提供轨道和模型管理，以及 Windows MSI、macOS DMG、Linux AppImage 与独立 `aoidos-echo-cli` 的三端自动化打包发布流。

## 设计与实施

- **右侧滑出式毛玻璃抽屉**：
  - **播放列表**：标题栏打开右侧抽屉，可多选追加、拖放视频、拖拽排序、使用按钮上移或下移、移除和切换条目。当前媒体自然播完后接着播放下一项，最后一项停在末帧。队列顺序保存到本地缓存，恢复时删除失效路径。底部控件显示当前和总时长，提供回到开头、双击切到上一项和切到下一项。
  - **术语表（Glossary）编辑器**：系列剧专有名词表可视化增删改查与 JSON 导入导出。
- **设置 → 轨道**：复用设置侧栏、标题栏和关闭控件。可切换当前媒体的字幕来源，并查看默认识别音轨、视频解码与 AI 后端。
- **设置中的模型管理**：在 [008 的下载与模型选择](008-slint-design-system-and-window-chrome.md)基础上，自动展示本机显存/统一内存与推荐档位卡片，支持镜像源一键切换（HF / HF 镜像 / ModelScope / 自定义 URL）、下载速度/进度条、暂停与断点续传、可选 CUDA 插件一键安装与磁盘空间清理。
- **三端发布打包（`cargo xtask package` + GitHub Release）**：
  - 构建 Windows MSI、macOS DMG（arm64）、Linux AppImage，以及独立零 GUI 的 `aoidos-echo-cli` 便携包。
  - 随安装包严格附带 GPLv3 `LICENSE` 与完整 `THIRD_PARTY_LICENSES/`，按[发布工作流](../standards/ci.md#windows-发行包验收)检查压缩体积（模型与可选 CUDA 插件按需下载）。

## 验收与验证

- [x] 播放列表抽屉支持追加、排序、移除、切换与停在队尾。
- [x] 缓存保留播放顺序，启动及抽屉展开期间清理失效路径。起始键单击回到当前视频开头，双击切换上一项，末尾键切到下一项。
- [x] 桌面可切换模型下载源并观察传输进度。暂停后按已写入字节续传。
- [x] 桌面可编辑与导入导出术语表，并在「设置 → 轨道」选择实时字幕、同名 SRT、同名 ASS/SSA 或关闭字幕。
- [ ] 可切换容器内的识别音轨和字幕轨。
- [ ] 可在配备 NVIDIA GPU 的 Linux x64 机器安装并加载可选 CUDA 翻译后端。
- [ ] 三平台干净环境安装启动无缺失动态库报错，许可证与 `SHA256SUMS` 清单完整。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality` | 全仓格式、分层、Clippy、测试和 hooks | 通过，覆盖暂停及 HTTP Range 续传、缓存清理与跨实例下载锁 |
| `cargo test --locked -p echo-app --features native-media --test native_playback` | 正常结束与收尾、暂停定位、重播和解码恢复 | 六项通过，新增暂停时切换 SRT、ASS 和关闭字幕，断言字幕像素、时钟和暂停状态。控制器测试另覆盖声明时长超过实际音视频和 1 fps 末帧保持播放 |
| Linux Xvfb，133% | 批量添加、拖动排序、键盘切换、缓存恢复和连播 | 在最小窗口验证队列、拖动到边缘时滚动及前后导航。在视频播放时验证双击起始键、末尾键、暂停和自然结束。重启和展开抽屉时均清除了已删除的临时媒体副本 |
| Linux Xvfb，软件渲染 | 轨道切换与术语表操作 | 1280 × 720 验证关闭字幕后的画面、单片词条导入、搜索、编辑、导出、删除及 Esc 退出。在 760 × 500 检查抽屉布局 |
| Linux Xvfb，软件渲染 | 设置 → 轨道，字幕选择与弹层互斥 | 760 × 500 验证无媒体提示、Esc、语言切换和自动隐藏开关。1280 × 720 验证选择关闭字幕后画面的变化、从播放列表切至设置、重新打开时默认进入常规页，以及通过 Esc 与关闭按钮退出 |
| 最终 AppImage + Linux Xvfb + 本地慢速 HTTP 镜像 | 自定义镜像、传输进度、暂停和续传 | 通过。暂停后暂存文件大小稳定，恢复请求使用 `Range: bytes=1867776-` |
| `cargo xtask package --target linux-x64` + AppImage 组装 | 原生桌面与独立 CLI 可启动，含许可证和校验 | 通过。AppImage 约 57.9 MiB，CLI 归档约 52.3 MiB，两份发行目录均验证 Sidecar 自检和 SHA-256 |
| Windows x64，锁定 SDK，WiX 5.0.2 | 成品与[任务 030](030-windows-runtime-layout.md)暂存树一致，命令行入口和 Worker 可运行 | MSI 44,578,322 字节，CLI ZIP 54,294,836 字节。各 977 个文件逐项 SHA-256 相同，桌面包 `--version` 与 CLI `models` 通过，两包的两个 Worker 共 4 次自检通过 |
| Windows 失败路径 | 错误输入和空包阻止交付，原有成品不变 | 拒绝 4 个非规范标签、缺暂存目录、模拟 WiX 返回 27、旧版空 MSI（管理解包返回 1603）。拒绝已占用目录且保留原 ZIP。两种暂存树的大小写别名和目录联接共 4 项均在创建输出前拒绝。在隔离脚本副本中于移入首份成品后注入中断，未生成最终目录，原脚本复用同一 MSI 重试成功 |
| macOS arm64 DMG | 解包后由原生 Runner 执行启动检查 | 已接入 Release 工作流，待实际 Runner 验收 |

## 结果与剩余项

播放列表、术语表编辑、外挂字幕与实时字幕选择已接入桌面。术语表支持全局、视频目录和单片作用域，并在新播放会话中发送给翻译 Worker。改变术语表会改变翻译缓存键。

SDK v0.1.3 仅返回默认音轨，未提供内嵌字幕或识别音轨选择接口。完成多轨验收需要发布带轨道探测和选择能力的 SDK，接入 Kit 安全封装，并让所选识别音轨参与预读和缓存键。当前轨道状态的显示范围见[媒体架构](../architecture/media/README.md#当前轨道与后端显示)。

模型中心支持查看硬件、推荐档位与缓存用量，切换下载源，暂停与续传，并清除闲置暂存。CUDA 归档仅在 Linux x64 提供，下载后校验锁定摘要，翻译 Worker 读取动态后端目录。实际 NVIDIA 加载待验收。

发布只拉取媒体和两份 Sidecar SDK 包，使用各 Sidecar 自带的 ggml 库。macOS 使用 `macos-26` arm64 Runner，安装包按所带 Mach-O 声明计算最低版本。SDK 版本更新及下限复验见 [014](014-update-aoidos-sdk-v0-1-4.md)。Windows 包内记录了锁定 SDK 需要的 Microsoft Visual C++ x64 运行时。

此前独立评审核对了轨道切换、模型下载和发行布局。复验覆盖了切换媒体时术语表作用域关闭、暂停时取消存活的下载子进程、Linux AppImage 入口及校验清单。Windows 构建已使用嵌入 CAB 的 MSI，macOS 版本解析只采集部署指令；二者原生安装仍待验收。

轨道页迁移评审确认旧抽屉重复维护遮罩、标题和关闭控件，弹层打开回调也分别维护互斥布尔值。现复用设置外壳、设置行和下拉框，并统一使用一个弹层状态。复验通过原生媒体测试、`echo-app` Clippy 和上述 Xvfb 场景。

### Windows 封装复验

原先 `Files` 在未被引用的 `Fragment` 内，构建成功仍可能得到空安装包。以 1,008 个文件的旧桌面树复现，Windows Installer 的 `File` 表有 0 行，MSI 仅 69,632 字节。按 [WiX Files 文档](https://docs.firegiant.com/wix/schema/wxs/files/)将收录规则放进 `Package` 后同一基线有 1,008 行。精简后的树另按[发行包验收](../standards/ci.md#windows-发行包验收)验证。仅在本机测试，未创建标签、上传产物或执行系统安装。

桌面包的 `--version` 走无头路径。官方锁定 SDK 在竖屏 H.264 样片上的失败和本机修正副本的验证见[任务 015](015-desktop-video-import-and-live-ai-subtitles.md#windows-本机复验)。本机修正副本的 MSI 与 CLI ZIP 各解出 982 个文件，分别与自己的暂存树一致。它们与官方基线分开验证，不进入发布工作流。

分领域检查由两名 `gpt-6.1-terra`（medium）只读核对工作流、WiX 与失败恢复，以及测试、文档与本机验证范围。两者均指出顺序复制可能留下单个成品，现改为同卷目录整体移交并验证中断和重试。根据验收范围评审补入解包后的 Worker 自检，区分命令行入口、实际桌面播放和安装验证。

补充复核发现自定义成品目录位于输入树时会把工作目录纳入打包。现展开已有目录联接，再按 Windows 路径规则拒绝重叠。测试便携版时还观测到实际播放器另起可见控制台。桌面启动器现在使用 `CREATE_NO_WINDOW` 启动实际程序，软件回退复用 `aoidos_platform::spawn_background` 并等待退出。独立 CLI 的控制台标志不变。两包重定向测试中 `--version` 和 `models` 正常写入 stdout，缺参 `sub` 返回 1 并写入 stderr。

本地复核还指出，工作流超时不能约束独立执行的脚本。为管理解包和每个自检增加了各自的时限。测试夹具用 2 秒限时启动挂起的父子进程，两者都被回收。另验证退出码 37 被报告，后续命令成功。调整后重跑两套包、旧空包拒绝、中断和重试均通过。

`cargo quality` 和 `cargo verify-changed --base main` 各 204 项通过、8 项按环境忽略，隔离快速 Miri 71 项通过。`actionlint`、PowerShell 与 WiX XML 解析均通过。模拟 GPU 初始化失败的 `desktop_automatic_fallback_smoke` 在 Windows 上验证软件子进程与调用进程均成功退出。

独立终审由 `gpt-6.2-sol`（medium）只读复核修订后的完整差异和日志，未发现阻断工作流的问题。终审新增的本地 WiX 时限与安装服务清理边界，前序检查未覆盖新增超时逻辑。已在[发行包验收](../standards/ci.md#windows-发行包验收)明确范围。父子进程夹具验证普通进程树，未覆盖系统服务。评审未自行运行构建、安装或测试。
