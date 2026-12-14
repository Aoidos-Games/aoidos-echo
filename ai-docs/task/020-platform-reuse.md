# 020 — 复用 Kit 的后台启动与文件锁

- 状态：`implemented`
- 依赖：[019](019-sdk-v1-and-layered-tests.md)

## 目标与范围

在现有 Kit 锁定版本上复用 `aoidos-platform`，移除 Echo 内重复的 Windows 隐窗标志、文件锁释放和打包路径逻辑。保留[进程隔离](../architecture/foundation/layering.md)和[本地存储](../architecture/foundation/storage.md)契约。

## 设计与实施

- Worker、模型下载 curl 和硬件查询共用 `spawn_background`。Echo 继续管理管道、取消、重试和回收。缺失程序保留启动错误，探测失败沿用轻量档。
- 设置、术语表与模型下载使用零等待 `FileLock`。争锁时保留原数据，模型下载继续返回 `Busy`，锁路径仍需为普通文件。最近播放的重试受动态退出期限控制，保留专用循环。设置等文件继续用原有临时文件权限与替换流程。
- SRT 使用 `normalize_line_endings`，纯 LF 输入可借用原文。打包已要求目标等于宿主，统一复用可执行后缀、Unix 权限和清单路径展示。Unix 文件名中的字面反斜杠不再被替换成目录分隔符。

## 验收与验证

| 环境或命令 | 实际结果 |
| --- | --- |
| `cargo verify-changed` | L1 四包、L2 三包，118 次通过，4 次忽略 |
| `cargo quality` | 165 次通过，6 次忽略，含锁竞争与重试、后台进程失败、换行、启动器和校验清单回归 |
| `bash .github/ci/native-sdk-smoke.sh macos-arm64` | 两个 Worker 自检和 IPC 生命周期通过。含应用库、原生播放共 39 次通过，4 次忽略 |
| `cargo ub-check` | Miri 50 项通过 |
| `git diff HEAD --check` | 通过 |

## 结果与剩余项

打包与桌面锁分别委派实施，进程与模型、持久化与打包分领域只读检查均未发现阻断问题。终审发现前序同范围检查遗漏了系统超时与锁竞争的提示区别，已在设置和术语表保留原始系统错误。按包 Clippy、桌面测试、全仓质量检查及独立复核通过。实施、检查与独立终审使用宿主模型，具体型号和推理强度未知。Windows 隐窗行为、Linux 显卡实机查询和正式发行包仍待对应平台验收。
