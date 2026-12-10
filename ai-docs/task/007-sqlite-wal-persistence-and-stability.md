# 007 — SQLite WAL 持久化缓存、BLAKE3 指纹与稳定性加固

- 状态：`planned`
- 依赖：[006 — AI 离线模型体系、多源下载器与双 Sidecar 真实推理](006-ai-models-and-sidecar-inference.md)

## 目标与范围

将 `echo-core` 当前的内存/TSV 缓存升级为生产级 **BLAKE3 快速指纹 + SQLite WAL 持久化存储**，补齐双 Sidecar 守护自动重启退避策略与桌面端原生崩溃日志采集，确保长时间播放与批量转码稳定可靠。

## 设计与实施

- **`BLAKE3` 快速指纹**：接入 `blake3` 替换轻量 FNV 哈希，保持“头 64KB + 尾 64KB + 文件大小”毫秒级计算契约。
- **SQLite WAL 持久化（`rusqlite`）**：建立 `media_fingerprints`、`subtitle_jobs`、`subtitle_segments` 三表与时间区间索引，支持二次打开同视频秒级加载历史字幕、离线批处理中断续译与自动定期落盘 `.srt`（冲突自动加 `.aoidos` 后缀）。
- **Sidecar 守护与崩溃日志**：在 `echo-ipc` 增加心跳超时检测与指数退避重启（上限后降级为纯播放模式并通知 UI）；在 `echo-app` 启用 `aoidos-platform` 的 `crash-reporting` feature 记录原生崩溃栈。

## 验收与验证

- [ ] 二次打开已识别视频在 50ms 内命中 SQLite WAL 缓存并恢复双语字幕。
- [ ] 模拟 `asr-worker` / `llm-worker` 异常退出时守护层自动重启并恢复后续区间识别。
- [ ] `cargo dependency-audit` 通过 `blake3` 与 `rusqlite`（bundled）的 GPLv3 许可兼容性核验。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality` + `cargo dependency-audit` | 全量通过 | 未执行 |

## 结果与剩余项

待 006 完成后启动（后端收口任务）。
