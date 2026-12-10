# 测试规范

## 目录与隔离（规划）

```text
crates/<crate>/src/   # 单元测试优先放在独立的 module/tests.rs 或 tests.rs；小型单文件模块可用内联 #[cfg(test)]
tests/
├── rust/             # Rust 公共 API、IPC 协议与字幕缓存黑盒测试
└── fixtures/         # 小型可复现媒体片段与 .srt 夹具（禁止提交大体积视频）
```

- 独立用例拥有自己的临时目录和状态；涉及临时目录或 Sidecar 子进程的测试必须使用 RAII `Drop` 守卫与唯一计数命名，避免提前返回或 panic 残留脏目录或孤儿进程。
- **Miri 隔离门控**：`echo-core`、`echo-ipc` 与 `xtask` 规划纳入 `cargo ub-check`（Miri）。凡触发宿主 syscall（`Path::canonicalize`、子进程、真实文件锁、环境变量写入）的单测须标注 `#[cfg(not(miri))]`，并同步门控仅由其使用的 `use` 导入。

## 断言质量与行为覆盖

- 同时覆盖正常、边界、拒绝与降级恢复场景（如硬解失败回退软解、Sidecar 崩溃重启、Seek 抢占丢弃旧代际字幕、模型 SHA-256 校验失败回退）。
- **禁止弱断言与 Assertion Roulette**：拒绝仅用裸 `.is_err()` 验证错误分支，以及将多个布尔条件塞进无上下文复合 `assert!`。优先使用 `assert_eq!` 精确比对错误变体或使用 `#[track_caller]` 具名辅助函数。
- 避免依赖固定墙钟 `sleep`：音画同步、字幕查询与 Seek 抢占逻辑通过可控时钟与确定性通道验证。

## 覆盖率基准

- `echo-core` 与 `echo-ipc` 等纯 Rust 核心 crate 规划采用 **85% 行覆盖率**作为基线参考，排除独立测试文件、构建生成物与第三方代码。
- 硬件解码、GPU 渲染与原生音频设备路径通过受控冒烟与三平台 CI/本机实测补充验证，并在任务文档中分别记录。
