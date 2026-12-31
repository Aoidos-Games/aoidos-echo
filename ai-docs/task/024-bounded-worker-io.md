# 024 — 限制 Worker 日志和请求分配，统一语音窗口边界

- 状态：`implemented`
- 依赖：[023](023-shared-package-runtime.md)

## 目标与范围

在不改变[双 Sidecar 帧协议](../architecture/ai-pipeline/README.md)和[预读职责](../architecture/media/README.md)的前提下，避免诊断流异常时日志无限分配、已知超限请求先复制再拒绝，以及音频预读和实际聚合使用不同的阈值。

## 设计与实施

[客户端](../../crates/echo-ipc/src/client.rs)逐行受限读取 `stderr`，跳过超长或无效行后继续读取。心跳、翻译和 PCM 经过[统一的字节数检查](../../crates/echo-ipc/src/lib.rs)后再分配。文本应答用 `String::from_utf8_lossy_owned` 接管已读缓冲区，保留无效字节替换行为。用 `Vec::into_flattened` 展平小端字节数组，避免逐样本扩展字节向量。

[语音窗口](../../crates/echo-media/src/lib.rs)复用 Kit 的采样率。[后台预读](../../crates/echo-media/src/asr_prefetch.rs)从有效的已重采样包中裁去 Seek 之前的前缀，最多暂存一个待处理包。预读与追加以同一函数计算样本差，裁剪负时间戳和 Seek 前缀用无符号向上取整。帧类型、超时、进程隔离、重启与字幕缓存身份保持不变。

## 验收与验证

- 回归覆盖 16 MiB 帧边界与损坏帧头、PCM 位模式、日志上限和 CRLF、坏行恢复、128 行淘汰、负时间戳及正反方向 120 ms 边界。SDK 测试检查两个客户端在本地拒绝超限请求后仍可与实际 Worker 心跳。
- Windows x64，Rust 1.101.0，`rustc -O` 编译修改前后的编码函数。16 万个样本由序号乘 `0x87654321` 取低 32 位后按位解释为 `f32`，两版与逐字节参考结果一致。每轮交替 31 组，每组 100 次并用 `black_box` 保留输入输出。三轮每次编码的中位数为旧版 51.65、47.47、48.02 µs，新版 8.43、7.55、8.44 µs。仅计编码，不含管道和推理。

| Windows x64 复验 | 结果 |
| --- | --- |
| `cargo quality` | 171 项通过，6 项按门控忽略 |
| `cargo verify-changed --base main` | L1 选择 `echo-ipc` 和 `echo-media`。L2 选择 `echo-inference`、`echo-app`、`echo-cli` 和 `echo-cli-bin`。96 项通过，4 项按门控忽略 |
| `cargo ub-check --isolated --quick --packages=echo-ipc,echo-media,echo-inference,echo-cli` | 35 项通过，包括 16 MiB 整帧往返 |
| `git diff HEAD --check` 与文档相对链接 | 通过 |

## 结果与剩余项

IPC 初版由 `gpt-6-luna`（medium）协助实施，主代理负责标准库 API 更新、帧编码、音频窗口、原生测试与集成。

两名 `gpt-6.1-terra`（medium）分别检查帧与日志、音频与预读。根据检查补齐恰好 16 MiB 帧往返和超限写入前拒绝的回归。预读曾按未裁剪的原始包判断时间断点，空包可能触发不必要的提前交付。首次修复在预读范围之外先过滤空包，复查时发现这会继续向后解码。最终保留原始包的截止屏障，空包只等待目标推进，非空且无需裁剪的包才预览断点。追加时统一裁去负时间和 Seek 之前的样本。测试解码器逐包记录读取位置，覆盖跨零点音频、连续两个越界空包、推进后继续交付与 EOF。

首轮 `cargo quality` 暴露独立的最近播放持久化问题。并行负载下，退出期限内未完成所有写入，`merges_instances_and_recovers_from_a_damaged_history` 只读回第 1、0 项。该模块在本批未改动，将单独跟踪修复。

`gpt-6.2-sol`（medium）独立终审发现，预检可能改变已关闭会话收到超大请求时的错误优先级，属于前序同范围遗漏。现在先检查会话，准备完载荷后入队前再确认会话仍存活。SDK 回归同时检查普通和超限心跳均返回 `BrokenPipe`。在前序预读修复后的新代码里，终审还发现负亚毫秒时间戳会被截断，以及第二个空包可能漏检。预览和裁剪现在共用微秒差值，并在每次推进预读前断言无提前交付。非空原始包的格式仍在目标推进后由 Kit 校验。

终审复核更新后的完整差异，三项发现已关闭。按顺序复跑质量、增量、快速 Miri 和 `bash .github/ci/native-sdk-smoke.sh win-x64`。原生 SDK 检查 29 项通过、4 项按门控忽略，覆盖双 Worker 超限、取消、关闭后错误与替换进程，以及原生播放。未在这一步验证真实权重的识别与翻译。
