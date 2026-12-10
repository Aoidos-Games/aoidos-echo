# 注释、契约与源码署名

第一方 Rust、Slint 与 WGSL 的解释性注释、文档注释与示例说明统一使用中文。命令名、字段、API、类型和路径使用原有标识符。

## 文件与公开 API

- Rust 遵循 rustdoc 写法：模块头使用 `//!`，公共 API 使用 `///`，普通实现注释用 `//`。公共 API 写明必要的 `# Errors`、`# Panics`、`# Safety`。
- 允许豁免 `unsafe_code` 的 FFI 边界，每处 `unsafe` 块必须写 `// SAFETY:`，逐条说明指针有效性、生命周期、线程安全与对齐前提。
- 线程归属、音频实时线程约束、会话代际有效期、显存资源释放顺序与 IPC 协议版本契约写在拥有该契约的接口附近，调用方链接原处，避免逐层复述。
- Slint（`.slint`）与 WGSL（`.wgsl`）在文件头说明视觉/着色器输入输出格式（如 `NV12` / `P010` 平面布局与 BT.709/BT.2020 矩阵）。

## 待办和兼容标记

计划中的工作用 `TODO(task NNN): 原因，完成条件`，编号必须已登记在[任务索引](../task-index.md)。临时兼容用 `COMPAT(task NNN; remove-task MMM): 适用范围和原因`，记录触发版本与删除条件。

## 源码署名与移植来源

- 本仓库采用 [GNU General Public License v3.0](../../LICENSE)，Cargo workspace 使用 SPDX 标识符 `GPL-3.0-only`，版权归属为 `Copyright (C) 2026 Aoidos Games`（根目录 `LICENSE` 保持 FSF GPLv3 原文不作改动）。
- 复用组织内自有仓库（`aoidos-kit`、`aoidos-sdk`）的公开接口时遵守各自 Apache-2.0 协议与归属要求；严禁将本仓库的 GPLv3 源码直接反向复制到 `aoidos-kit` 或 `aoidos-sdk`。
- 移植或改写第三方文件时，保留适用的许可证和原版权声明，在来源块登记原仓库 URL、文件路径、固定提交、许可与实质修改，并确认与 `GPL-3.0-only` 兼容。第三方字体、图标和着色器素材各自记录适用许可与归属。
