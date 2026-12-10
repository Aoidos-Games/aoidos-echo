# 003 — 预读管线、双独立 Sidecar 合流与双形态 CLI

- 状态：`implemented`
- 依赖：[002 — 基础播放器：音画同步与 Slint/wgpu/libass 桥接](002-media-playback-and-render.md)

## 目标与范围

接入双解复用器（AI 预读超前 15–30 秒抽取 16kHz Mono `f32` PCM）与 `echo-ipc` 长度前缀二进制帧协议（`stdin`/`stdout` + `stderr` JSONL），启动并托管 `aoidos-asr-worker` 与 `aoidos-llm-worker` 两个独立 Sidecar 子进程，实现边播边生成双语字幕、Seek 实时抢占重置（`CancelJob` 帧 + 1–3 秒内恢复新位置字幕）、多音轨识别切换、Sidecar 异常降级重启、`BLAKE3` 指纹 + SQLite WAL 缓存、`.srt` 自动不覆盖落盘，以及双形态无头 CLI（`aoidos-echo sub` 与独立零 GUI `aoidos-echo-cli`）。

## 设计与实施

- 遵循[AI 推理管线、模型管理与持久化](../architecture/ai-pipeline/README.md)与[分层与双进程架构](../architecture/foundation/layering.md)。
- 每次 Seek 或音轨切换递增会话代际号，主进程丢弃旧代际迟到增量字幕。

## 验收与验证

- [ ] 播放时预读管线持续超前供给音频，字幕实时写入 `BTreeMap` 缓存并渲染至双语叠层。
- [ ] 连续快速 Seek 时无旧字幕串台，新位置字幕在目标时间内恢复。
- [ ] 模拟 Sidecar 进程崩溃时主进程不闪退并可降级重启。
- [ ] 导出的双语/单语 `.srt` 时间轴与文本编码合法。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality` | 格式、分层、`clippy -D warnings`、全部单测与 hook 构建通过 | 通过 |
| `cargo run -- sub demo.mkv --asr-worker ../aoidos-sdk/build/... --llm-worker ../aoidos-sdk/build/...` | Rust 主进程与实编 C++20 `aoidos-asr-worker` / `aoidos-llm-worker` 完成二进制帧握手、心跳、PCM 与批译往返 | 通过 |

## 结果与剩余项

已完成 `echo-ipc::SidecarClient`（Windows `CREATE_NO_WINDOW`、后台排空 `stderr` JSONL、RAII 回收与 Seek `CancelJob`）、`echo-core` 快速指纹/术语表/字幕缓存序列化、`echo-cli` 与 `echo-app` 联动，并实机跑通与 `aoidos-sdk` 双 C++20 Worker 的跨进程二进制帧 IPC；剩余项为待 `aoidos-sdk` 接入真实 Whisper/Llama 权重模型后进行端到端字幕推理联调。
