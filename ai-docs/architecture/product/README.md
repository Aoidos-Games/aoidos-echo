# 产品定位与功能契约

## 三仓解耦定位

本项目隶属于 **Aoidos-Games** 组织，采用“应用主仓库 + 跨项目原生 SDK 仓库 + 组织级纯 Rust 基础库”的三仓解耦模式，兼顾桌面端性能、内存、包体体积与 UI 质感，以及底层能力的跨项目复用。

| 仓库 | 开源协议 | 核心定位与职责 | 产物形态 |
| --- | --- | --- | --- |
| `Aoidos-Games/aoidos-echo` | **GPLv3**（`GPL-3.0-only`） | 播放器主应用、Slint UI、音视频与 `libass` 管线编排、混合字幕调度与双形态 CLI。 | 桌面端安装包（`aoidos-echo`）+ 独立无头工具（`aoidos-echo-cli`） |
| `Aoidos-Games/aoidos-sdk` | **Apache-2.0**（FFmpeg LGPL / `libass` ISC） | 跨平台原生多媒体（FFmpeg + `libass`）、`ggml` 动态后端与双独立 AI Worker（`aoidos-asr-worker`、`aoidos-llm-worker`）预编译分发。 | GitHub Release 模块化压缩包 + `manifest.json` + `SHA256SUMS` |
| `Aoidos-Games/aoidos-kit` | **Apache-2.0** | 组织级纯 Rust 公共基础设施（当前已提供 `aoidos-platform`、`aoidos-foundation`、`aoidos-xtask`；硬件探测、SDK 管理、IPC 与模型下载待成熟后按需迁入）。 | Cargo Workspace（`aoidos-*` crate） |

### 版本联动与防破坏机制

- **`aoidos-echo` -> `aoidos-kit`**：通过固定 Git Tag 或锁定提交引入，避免主干开发期互相破坏。
- **`aoidos-echo` -> `aoidos-sdk`**：在主仓根目录维护 `sdk-lock.toml`，锁定 `aoidos-sdk` 的 Release 版本号、ABI 主版本号及各平台压缩包 SHA-256 哈希；开发与 CI 阶段通过 `cargo xtask fetch-sdk` 自动拉取并校验。

## 完整功能清单（规划）

- **基础播放能力**：本地主流封装格式播放、硬件加速自动探测与 CPU 软解兜底、精确 Seek 与快捷键控制、倍速播放、音量控制、播放列表管理。
- **多轨、特效与外挂支持**：读取视频内嵌多音轨并手动切换 AI 识别音轨；一期内置 `libass` 完整还原内嵌/外挂 ASS/SSA 特效字幕；支持外挂 `.srt` / WebVTT 字幕及仅对外挂原文 `.srt` 调用本地模型离线翻译。
- **混合 AI 双语字幕（边播边算 + 全片/队列批处理）**：默认边播边算优先覆盖 `[PTS, PTS + 30s]`，Seek 实时抢占重置；RTF 持续 > 0.85 时轻提示切换全片批处理（关闭视频解码与 `wgpu`，全量显存让渡给 AI Worker）。
- **SQLite 缓存与同目录 `.srt` 自动落盘**：基于 `BLAKE3` 快速文件指纹与 SQLite WAL 按有序闭区间记录进度，支持断点续算；全片就绪后自动原子写出 `<视频名>.<语言>.srt`（严禁覆盖用户原有 `.srt`，冲突时追加 `.aoidos` 后缀；只读挂载静默保留在 SQLite）。
- **翻译质量保障与术语表**：滑动窗口批译（3–6 句原文 + 前 3 句定稿译文上下文）与编号行数防漂移校验（异常自动回退单句重译）；支持单片/整季自定义 JSON 术语表（Glossary）。
- **交互式字幕与桌面质感**：悬浮控制栏与侧边栏字幕列表，结合系统原生毛玻璃（Windows Mica/Acrylic、macOS Vibrancy）；Slint 双语字幕叠层支持字号/配色/描边/半透明背景自定义、悬停暂停、点击跳转、拖拽微调。
- **双形态无头 CLI**：`aoidos-echo sub ...` 在初始化 GUI 前直接分发批处理；另提供零 GUI 依赖的独立 `aoidos-echo-cli` 二进制，适用于 Linux 服务器、Docker 与 NAS。
- **轻量化安装包与多源离线模型管理**：安装包本体约 50–150 MB；内置多源下载器（HuggingFace 官方、HF 镜像、ModelScope 与自定义 URL），支持 HTTP `Range` 断点续传与 SHA-256 强制校验。
