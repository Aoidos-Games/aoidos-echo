# 007 — SQLite WAL 持久化缓存、BLAKE3 指纹与稳定性加固

- 状态：`done`
- 依赖：[006 — AI 离线模型体系、多源下载器与双 Sidecar 真实推理](006-ai-models-and-sidecar-inference.md)

## 目标与范围

将桌面和无头字幕管线接入 BLAKE3 快速指纹与 SQLite WAL，实现断点恢复。补齐双 Sidecar 的响应期限和重启退避，在自动恢复失败时保持桌面播放可用。

实际存放目录和覆盖方式统一见[本地数据存放位置](../architecture/foundation/storage.md)。

## 设计与实施

- **`BLAKE3` 快速指纹**：接入 `blake3` 替换轻量 FNV 哈希，保持“头 64KB + 尾 64KB + 文件大小”毫秒级计算契约。
- **SQLite WAL 持久化（`rusqlite`）**：`echo-inference` 封装 SQLite 连接。已完成的 ASR 闭区间（含静音）和字幕行原子提交，翻译逐批保存。模型、输入及翻译配置共同决定缓存身份。全片就绪后沿用 `.srt` 原子无覆盖发布规则。
- **Sidecar 守护与崩溃日志**：同一 IPC 期限覆盖写入和应答。握手后的 Ping/Pong 和推理请求可检测 Worker 无响应。桌面与 CLI 复用有限的指数退避，桌面达到上限后提示 AI 受限。桌面原生崩溃日志沿用既有 `aoidos-platform/crash-reporting` 初始化。

## 验收与验证

- [x] 本机二次打开已识别视频在 50ms 内命中 SQLite WAL 缓存并恢复双语字幕。
- [x] 模拟 `asr-worker` / `llm-worker` 异常退出时自动重启并完成剩余进度。
- [x] `cargo dependency-audit` 通过 `blake3` 与 `rusqlite`（bundled）的 GPLv3 许可兼容性核验。

| 环境或命令 | 预期 | 实际结果 |
| --- | --- | --- |
| `cargo quality`、`cargo dependency-audit`、`cargo ub-check` | 格式、分层、Clippy、单测、许可、RustSec 与 Miri | Linux 本机通过。SQLite 和真实子进程用例由原生测试负责 |
| Linux 本机 145 秒 AV1/AAC 样片，SDK v0.1.3 | 首次双语识别、完整缓存重开和 SRT 无覆盖导出 | 首次约 29.5 秒，15 个完成区间和 9 条双语字幕。将两个 Worker 路径设为不存在后重开约 19 毫秒，两份 SRT 字节一致 |
| 本机样片注入两种 Worker 异常退出 | ASR 与 LLM 重启后继续，媒体目录只读仍保存结果 | 两个 Worker 各在首次启动退出，重启后完成。只读副本从数据库恢复，无 SRT 写入 |
| 本机样片桌面原生测试 | 冷启动连续 Seek 及后台缓存恢复 | 冷启动通过，使用 CLI 缓存且 Worker 不存在时，连续 Seek 后显示双语字幕的测试约 40 毫秒通过 |
| 桌面顺序读取样片的 12 秒截取 | 连续读到音轨末尾后自动无覆盖发布 | 通过，生成同目录语言后缀 SRT |
| SQLite 缓存回归 | 原子区间、并发写、持锁期间读取和路径配置隔离 | 现有库在另一连接持有写事务时仍可开库读取。重开并加载 2,000 条字幕约 1.9 毫秒 |

## 结果与剩余项

三项任务验收均已通过。本机测试媒体、临时数据库和生成字幕均放在仓库外。样片的推理、恢复与计时证据来自 Linux。
