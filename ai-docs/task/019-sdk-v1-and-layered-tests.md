# 019 — SDK v1 组件安装与 Kit 分级测试

- 状态：`implemented`
- 依赖：001、018

## 目标与范围

接入 [SDK v1.0.0](https://github.com/Aoidos-Games/aoidos-sdk/releases/tag/v1.0.0) 与 [Kit 3f53336](https://github.com/Aoidos-Games/aoidos-kit/commit/3f533369b355716f67163d22db8f3137b558adc5)，保留媒体与双 Worker 安装入口。Echo 发布继续由[任务 014](014-update-aoidos-sdk-v0-1-4.md)跟踪。

## 设计与实施

- [依赖管理](../standards/dependencies.md)记录 37 个运行时归档的选择依据。下载复用 Kit 的互斥、超时和摘要校验。每组独立暂存，文件冲突、错误归档根目录或替换失败保留旧安装。托管开发启动和打包拒绝过期锁快照。解压、发行自检复用 Kit 的进程树超时管理，发行目录用 Staging 发布前再次核对归属。回退需成组还原适配代码和两个锁文件，再重装三个运行目录。
- [缓存契约](../architecture/ai-pipeline/README.md)隔离旧绝对时间字幕与完成区间，保留外挂 SRT 身份。macOS 直接调用工具链 Cargo，避免 Shell 包装器清空动态库路径。
- [CI](../standards/ci.md)复用 Kit 的四个共享 Action。本地和 CI 都按锁定元数据选择 feature。按包验证和分级规划见[工具链](../standards/toolchain.md)。

## 验收与验证

| 环境或命令 | 实际结果 |
| --- | --- |
| 正式 manifest、SHA256SUMS、GitHub 资产摘要 | ABI 1，37 条锁与三方一致。macOS arm64 正式归档实测安装，覆盖本地目录和缓存复用 |
| `cargo quality` | 沙箱拒绝回环监听，放行后通过。含追加 feature 的测试共 160 次通过、6 次忽略 |
| `bash .github/ci/native-sdk-smoke.sh macos-arm64` | macOS 27.2.1，双 Worker 自检及握手、取消、重启通过。应用库 32 项通过、4 项忽略，原生播放 6 项通过。40 个 SDK Mach-O 文件均声明 14.0 |
| `cargo echo sub --help`、`actionlint`、Shell 语法、`git diff HEAD --check` | 通过 |
| `cargo verify-changed`、`cargo test-plan --json` | 跨层改动回退全量，通过。单包、局部和空变更范围另有回归测试 |
| `cargo ub-check` | 8 个库共 50 项通过，保持 Miri 隔离开启 |
| `cargo dependency-audit` | 公告、禁用项、许可和来源均通过，存在重复版本警告 |
| CLI 集成测试 | IPC 直接包、传递消费者、文档、外部 hook、非法参数和全量回退通过 |

## 结果与剩余项

CI 实施、CI 与依赖检查、SDK 与缓存检查、独立终审均使用宿主模型，具体模型与推理强度未知。分领域评审后修复时间基准迁移、下载源和缓存校验，补充多组件合并、冲突、回滚与锁快照回归，复跑全仓和原生测试。首轮终审发现新增锁快照与缓存身份之间的遗漏，默认开发入口仍可能使用旧媒体桥。已补齐校验。追加 Kit 调度优化后，两领域复查通过，补齐本地分级验证说明。Miri 隔离检查发现模型路径测试调用 mkdir，排查另一个目录统计用例后，将两项与专用辅助函数限制在常规测试中，两项分别复跑通过。独立终审复核最终 31 个文件，未发现未决问题。

尚未执行远端工作流、Linux 与 Windows 原生运行、最低版本 macOS、真实模型推理和发行打包。本次只更新 Echo。
