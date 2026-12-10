# 004 — 模型管理、持久化与三端发布

- 状态：`implemented`
- 依赖：[003 — 预读管线与 Sidecar 合流](003-dual-demuxer-and-sidecar-ipc.md)

## 目标与范围

补齐 `echo-models` 硬件显存自动分级、多源离线模型按需下载（HuggingFace / HF 镜像 / ModelScope / 自定义 URL、HTTP `Range` 断点续传、SHA-256 校验与缓存清理）、可选 CUDA 插件包下载、JSON 术语表（Glossary）上下文约束、滑动窗口批译与行数漂移回退、外挂 `.srt` 离线翻译、交互式字幕与毛玻璃界面动效打磨，以及 Windows MSI、Linux AppImage、macOS DMG 三端安装包构建。

## 设计与实施

- 遵循[AI 推理管线、模型管理与持久化](../architecture/ai-pipeline/README.md)、[渲染与界面架构](../architecture/render/README.md)与[持续集成](../standards/ci.md)。
- 安装包严格附带 `THIRD_PARTY_LICENSES/` 与 GPLv3 许可证，本体体积控制在 50–150 MB 目标区间。

## 验收与验证

- [ ] 按显存/统一内存自动推荐正确模型档位，模型下载支持断点续传并拒绝 SHA-256 不匹配文件。
- [ ] 二次打开同一视频直接命中本地字幕持久化缓存秒出字幕；外挂 `.srt` 可跳过 ASR 直接完成离线翻译。
- [ ] 三平台安装包在干净环境验证启动、播放与降级流程。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality` | 格式、分层、`clippy -D warnings`、全部工作区单测与 hook 构建通过 | 通过 |
| `cargo run -- models` | 输出自动推荐模型档位与镜像下载地址 | 通过 |
| `cargo xtask package` | 产出三平台安装包与 `SHA256SUMS` | 待三端 GUI/驱动实机联调后接入发布打包 |

## 结果与剩余项

已完成 L2 `echo-models`（显存/统一内存自动分级推荐、多源镜像 URL 拼接、滑动窗口批译与行数漂移逐句兜底、兼容 BOM/CRLF 的 `.srt` 解析器）、`models` CLI 子命令与 `.github/workflows/ci.yml` 的 `Swatinem/rust-cache@v2` + `.toolchain/tools` 缓存优化；剩余项为 HTTP `Range` 实际网络下载器与三平台 DMG/MSI/AppImage 安装包打包脚本。
