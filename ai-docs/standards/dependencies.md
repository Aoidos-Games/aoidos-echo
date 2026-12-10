# 依赖管理

## 依赖基线与外部边界

日常工具链遵循 Aoidos-Games 统一设计（`rust-toolchain.toml` 固定稳定版 Rust `1.100.1`、`rustfmt` 与 `clippy`，workspace 使用 Rust 2024 与 `resolver = "3"`）。

| 领域 | 当前 / 规划依赖 | 约束与用途 |
| --- | --- | --- |
| 组织跨平台基础 | `aoidos-platform`（来自 `aoidos-kit`，已接入） | 默认纯标准库，提供可移植路径、目录包含边界、换行规范化与系统标准目录；按需为 `echo-models` 开启 `file-publication`（模型与 `.srt` 原子无覆盖发布），为 `echo-app` 开启 `crash-reporting`（原生崩溃处理器与 `crash-reports/` 落盘）。 |
| UI 与桌面交互 | `slint` + `slint-build`（`default-features = false`，仅启用 `compat-1-2`、`backend-winit`、`renderer-femtovg`、`std`，已接入） | 仅 `echo-app` 使用，显式避开 Skia 与移动端后端以控制包体与构建复杂度；Linux 编译期需系统 `libfontconfig1-dev` 与 `libxkbcommon-dev`。 |
| 媒体与特效字幕 | `aoidos-media`（来自 `aoidos-kit`，已接入） | 仅 `echo-media` 使用；所有 FFmpeg（LGPL）与 `libass`（ISC）的纯 C FFI 与 `unsafe` 封装收敛在 `aoidos-kit`（预生成 `bindgen` / 薄 `extern "C"`，不使用 `cxx`），`aoidos-echo` 保持纯安全 Rust 且无需本机 `libclang`/C++ 编译器。 |
| 音频输出 | `cpal`、`ringbuf`（规划，待任务 005 补齐硬件输出） | 仅 `echo-audio` 使用，维护音频主同步时钟；Linux 启用 `cpal` 前需确认 `alsa-lib-devel` / `libasound2-dev`。 |
| GPU 渲染 | `wgpu`（规划，待任务 005/008 接入零拷贝纹理桥接） | 仅 `echo-render` 使用，承载 NV12/P010 WGSL 管线与纹理上传。 |
| 协议、指纹与持久化 | `blake3`、`rusqlite`（WAL）、HTTP 下载器（规划，见任务 006–007） | 仅在快速文件指纹、SQLite 字幕区间缓存与模型 HTTP `Range` 断点续传使用；二进制帧协议与 SHA-256 校验当前由纯标准库实现。 |
| 依赖审计 | `cargo-deny`（已接入） | 通过 `deny.toml` 核对 RustSec 公告、许可证（GPL-3.0-only 兼容集合，含 `MIT`、`Apache-2.0`、`BSD-2-Clause`、`BSD-3-Clause`、`ISC`、`Zlib`、`BSL-1.0`、`Unicode-3.0` 等）与来源。 |

## `aoidos-sdk` 预编译产物消费约定

- `aoidos-echo` 不在主仓库内从源码编译 FFmpeg、`ggml`、`whisper.cpp` 或 `llama.cpp`。
- 开发者与 CI 在仓库根目录维护 `sdk-lock.toml`（锁定 Release 版本、ABI 主版本与各平台 SHA-256），通过 `cargo xtask fetch-sdk` 拉取并校验 `aoidos-sdk-media-<target>`、`aoidos-sdk-ggml-<target>`、`aoidos-sdk-asr-worker-<target>` 与 `aoidos-sdk-llm-worker-<target>`。
- SDK 产物解压至仓库本地 `.toolchain/sdk/`（已被 `.gitignore` 忽略），不在 Git 中提交二进制大文件。

## 依赖准入原则

- 先检查标准库、`aoidos-platform` 与已引入依赖能否覆盖需求；新增依赖须登记实际消费者、许可证、MSRV、平台/本机库影响、启用 feature 与验收用例。
- 首次引入重型依赖或调整 feature 时，核对 `cargo tree --locked -e normal,build` 变化，确保无意外引入 Skia、静态 `ggml` 或不兼容许可证。
- 第三方库类型严格留在对应 L2 适配器内，不向 `echo-core` 或公开错误枚举泄漏。
