# 001 — Workspace 骨架与 `xtask fetch-sdk`

- 状态：`implemented`
- 依赖：无（与 `aoidos-sdk` 阶段一产物清单对齐）

## 目标与范围

搭建 `aoidos-echo` 的 Cargo Workspace（Rust 2024、`resolver = "3"`、`GPL-3.0-only`）、工具链锁定、依赖审计（`deny.toml`）、分层依赖静态检查（`cargo lint layering --check`）以及 `cargo xtask fetch-sdk` 命令，确保后续阶段可在受控 SDK 与 CI 门禁下推进。

## 设计与实施

- 遵循[分层与双进程架构](../architecture/foundation/layering.md)、[分级依赖规范](../standards/layering.md)与[Cargo 工具链](../standards/toolchain.md)。
- 接入 `aoidos-kit` 中的 `aoidos-platform`、`aoidos-media`（零裸 FFI）与 `aoidos-xtask`（复用分层检查、Miri、覆盖率与 Git hooks 内核）。
- `xtask fetch-sdk` 解析 `sdk-lock.toml`（含 `abi_major`），从 `aoidos-sdk` Release 下载并校验 `SHA256SUMS`，原子解压至 `.toolchain/sdk/`。

## 验收与验证

- [ ] `cargo quality` 在空骨架工作区通过（格式、分层检查、Clippy、单元测试）。
- [ ] `cargo lint layering --check` 拒绝 L2 同级依赖与主进程引入 `ggml` 依赖。
- [ ] `cargo xtask fetch-sdk` 对篡改 SHA-256 的归档返回可读错误且不污染已有缓存。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality` | 退出码 0（格式、分层、`clippy -D warnings`、10 项单测与 `echo-git-hook` 构建） | 通过 |
| `cargo xtask fetch-sdk` | 解析并校验 `sdk-lock.toml` 与 `abi_major` | 通过 |
| `cargo run --quiet -p echo-cli-bin -- --version` | 输出无头 CLI 版本与双 Sidecar 名称 | 通过 |
| `cargo dependency-audit` | 通过 `GPL-3.0-only` 许可与公告检查 | 随 GitHub Actions CI 验收 |

## 结果与剩余项

已完成 `aoidos-echo` Cargo Workspace 骨架（`echo-core`、`echo-ipc`、`echo-media`、`echo-cli`、`echo-cli-bin`、`xtask`）、零 `unsafe` / 零裸 FFI 约束、`sdk-lock.toml`、`deny.toml`、`.githooks/hooks.rs` 与 `.github/workflows/ci.yml`；剩余项为待 `aoidos-sdk` 正式发版媒体包后接入实际归档下载解压与 SHA-256 校验落盘。
