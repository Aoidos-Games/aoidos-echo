# 依赖管理

## 依赖基线与外部边界

稳定版和工作区约定见[工具链](toolchain.md)。[根清单](../../Cargo.toml) 按完整提交锁定两个 Apache-2.0 Kit，两者的最低 Rust 版本均为 1.100。`deny.toml` 只允许这两个 Git 源，并要求按 `rev` 选择版本。

| 领域 | 当前 / 规划依赖 | 约束与用途 |
| --- | --- | --- |
| 组织跨平台基础 | `aoidos-platform`（来自 `aoidos-kit`，已接入） | 复用 `yuki-platform`，提供可移植路径、目录包含边界、换行规范化与系统标准目录。为 `echo-models` 开启 `file-publication`，支持模型与 `.srt` 原子无覆盖发布。为 `echo-app` 开启 `crash-reporting`，日志目录见[本地数据存放位置](../architecture/foundation/storage.md)。 |
| UI 与桌面交互 | [`slint` 与 `slint-build` 1.19.1](https://github.com/slint-ui/slint/releases/tag/v1.19.1) | `echo-app` 使用 winit、FemtoVG 和软件渲染后端。`gpu-rendering` 通过 Slint 1.19 的 `unstable-wgpu-30` 导入同一设备的纹理，因此版本范围限制在 1.19.x。Linux 系统依赖由 [CI APT 清单](../../.github/ci/linux-apt-packages.txt) 管理。 |
| 渲染验证 | `yuki-perf`、[`pollster` 1.0.3](https://docs.rs/pollster/1.0.3/pollster/) | 仅作 `echo-app` 开发依赖。基准复用同一 `yuki-kit` 修订的 `yuki-perf`（Apache-2.0）。离屏测试用锁文件已有的 `pollster` 等待适配器和设备（MIT 或 Apache-2.0，MSRV 1.69），不增加运行时异步框架。 |
| 系统窗口与文件选择 | [`rfd` 0.18.0](https://docs.rs/rfd/0.18.0/rfd/) | `echo-app` 使用 `slint/unstable-winit-030` 与已锁定的 `raw-window-handle` 0.6 检测窗口环境。`rfd`（MIT，MSRV 1.92）提供异步系统文件选择器。Linux 使用默认 `xdg-portal` 与 `wayland` feature，运行时使用桌面门户与动态 D-Bus，也可回退到 `zenity`。 |
| 最近播放与硬件探测 | `serde_json`、[`tempfile` 3.27.0](https://docs.rs/tempfile/3.27.0/tempfile/) | `echo-app` 复用工作区锁定版本，持久化有界历史列表。`tempfile` 在同目录安全创建和替换文件，采用 MIT 或 Apache-2.0，MSRV 1.63。`echo-models` 复用同版本和默认 feature，安全地暂存系统工具的输出和 Windows Vulkan 诊断报告，不新增系统依赖。 |
| 媒体与特效字幕 | `aoidos-media`（来自 `aoidos-kit`，已接入） | `echo-media` 独占 `native-ffmpeg` 和 `native-libass` 的启用权。渲染、桌面和工程工具复用帧、位图与 SDK 类型。所有 FFmpeg（LGPL）与 `libass`（ISC）的纯 C FFI 与 `unsafe` 封装收敛在 `aoidos-kit`（预生成 `bindgen` / 薄 `extern "C"`，不使用 `cxx`），`aoidos-echo` 保持纯安全 Rust 且无需本机 `libclang`/C++ 编译器。 |
| 音频输出 | [`cpal` 0.18.2](https://docs.rs/cpal/0.18.2/cpal/)、[`ringbuf` 0.6.1](https://docs.rs/ringbuf/0.6.1/ringbuf/) | `echo-audio` 的 `device-output` 适配器独占这两项依赖，通过安全 SPSC 队列向设备回调传递 PCM。两者采用 MIT 或 Apache-2.0。CPAL 的 ALSA 构建最低支持 Rust 1.85，Linux 编译需 `alsa-lib-devel` 或 `libasound2-dev`。 |
| GPU 渲染 | [`wgpu` 30](https://docs.rs/wgpu/30.0.2/wgpu/) | `echo-app` 在 Slint 桌面适配器内执行 WGSL 合成并导入输出纹理，与 Slint 共用 wgpu 30 版本和设备。`echo-render` 提供软件合成与帧同步逻辑。wgpu 支持 Vulkan、Metal、DX12，采用 MIT 或 Apache-2.0。 |
| 归档与模型下载 | 系统 `curl`、`aoidos-platform::FileLock`、[`sha2` 0.11.3](https://docs.rs/crate/sha2/0.11.3) | SDK 下载复用 Kit 的文件锁。模型下载在释放句柄前显式解锁，以支持并行启动进程时的无等待重试。`xtask` 通过 `yuki-xtask` 的 `download` feature 校验 SDK 归档，与 `echo-models` 使用同一版本的 `sha2`。关闭 `sha2` 默认 feature，无额外原生链接库，上游 MSRV 为 Rust 1.88，采用 MIT 或 Apache-2.0。归档和模型的校验、模型断线续传均有回归覆盖。 |
| 推理文本帧与术语表 | `serde`、`serde_json` | `echo-inference` 使用工作区已锁定版本，将 JSON 帧转换成字幕与翻译请求类型。两者采用 MIT 或 Apache-2.0，无原生库链接。 |
| 工程工具 | `yuki-xtask`、`toml`、`serde_json` | `xtask` 启用 `download`，复用锁定的 TOML 与 JSON 解析器读取 SDK 清单及 Cargo 元数据。共享 Actions 与 `yuki-xtask` 使用同一提交。不会向产品添加运行库。 |
| 指纹与持久化 | [`blake3` 1.8.9](https://docs.rs/crate/blake3/1.8.9)、[`rusqlite` 0.44.0](https://docs.rs/crate/rusqlite/0.44.0) | `echo-core` 和 `echo-inference` 以 BLAKE3 的 `pure` feature 计算媒体与推理配置指纹，按 Apache-2.0 使用。`echo-inference` 使用 MIT 许可的 `rusqlite`（MSRV 1.89）及 `bundled` SQLite，随产物链接 SQLite，目标环境无需系统版 SQLite。 |
| 依赖审计 | `cargo-deny`（已接入） | 通过 `deny.toml` 核对 RustSec 公告、许可证（GPL-3.0-only 兼容集合，含 `MIT`、`Apache-2.0`、`BSD-2-Clause`、`BSD-3-Clause`、`ISC`、`Zlib`、`BSL-1.0`、`Unicode-3.0` 等）与来源。 |

## `aoidos-sdk` 预编译产物消费约定

- `aoidos-echo` 不在主仓库内从源码编译 FFmpeg、`ggml`、`whisper.cpp` 或 `llama.cpp`。
- [SDK v1.0.0](https://github.com/Aoidos-Games/aoidos-sdk/releases/tag/v1.0.0) 的 ABI 主版本为 1。`sdk-lock.toml` 按平台锁定运行时归档名与 SHA-256。更新时核对 `manifest.json` 中的依赖、`SHA256SUMS` 与归档。更新 Git 依赖时核对发行目录中两个 Kit 对应提交的许可证。
- `cargo xtask fetch-sdk --package media` 合并 FFmpeg（内含 dav1d）、media-bridge、libass、HarfBuzz、FreeType 和 FriBidi。`asr-worker` 同时安装 whisper-cpp、silero-vad，`llm-worker` 同时安装 llama-cpp。每组在暂存目录完成校验与合并后替换相应的 `aoidos-sdk-<组名>-<target>`。冲突或校验失败保留现有安装。
- 两种引擎需要不同 ABI 的 ggml，各自随引擎安装。独立 `ggml` 用于单独验证，发行包中不重复收录。`ggml-cuda` 是 Linux x64 翻译引擎的可选插件。打包前检查三个运行目录的锁文件快照，锁变更后需重新安装。
- SDK 产物解压至仓库本地 `.toolchain/sdk/`（已被 `.gitignore` 忽略），不在 Git 中提交二进制大文件。

## 依赖准入原则

- 先检查标准库、`aoidos-platform` 与已引入依赖能否覆盖需求；新增依赖须登记实际消费者、许可证、MSRV、平台/本机库影响、启用 feature 与验收用例。
- 首次引入重型依赖或调整 feature 时，核对 `cargo tree --locked -e normal,build` 变化，确保无意外引入 Skia、静态 `ggml` 或不兼容许可证。
- 第三方库类型严格留在对应 L2 适配器内，不向 `echo-core` 或公开错误枚举泄漏。
