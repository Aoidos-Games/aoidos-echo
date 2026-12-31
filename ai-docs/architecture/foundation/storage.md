# 本地数据存放位置

Echo 使用应用目录名 `aoidos-echo`。配置根、缓存根与数据根由锁定版本的 `aoidos-platform::dirs` 解析。

| 平台 | 配置根 | 缓存根 | 数据根 |
| --- | --- | --- | --- |
| Linux | `$XDG_CONFIG_HOME/aoidos-echo`，默认 `~/.config/aoidos-echo` | `$XDG_CACHE_HOME/aoidos-echo`，默认 `~/.cache/aoidos-echo` | `$XDG_DATA_HOME/aoidos-echo`，默认 `~/.local/share/aoidos-echo` |
| macOS | `~/Library/Application Support/aoidos-echo` | `~/Library/Caches/aoidos-echo` | `~/Library/Application Support/aoidos-echo` |
| Windows | `%APPDATA%\aoidos-echo` | `%LOCALAPPDATA%\aoidos-echo\Cache` | `%LOCALAPPDATA%\aoidos-echo` |

Linux 仅接受绝对路径的 XDG 目录变量。未设置或设置为相对路径时使用用户主目录下的默认位置。

| 数据 | 位置 | 内容与覆盖规则 |
| --- | --- | --- |
| 离线字幕缓存 | 缓存根下的 `subtitles.sqlite3` | 记录文件和任务指纹、已识别时间区间、原文及译文。SQLite 可在同目录创建 `subtitles.sqlite3-wal` 和 `subtitles.sqlite3-shm`。备份时关闭正在使用缓存的 Echo 进程，或使用 SQLite 备份接口。 |
| 模型与未完成下载 | 缓存根下的 `models/` | 下载暂存和锁在模型目录的 `.downloads/` 中。设置 `AOIDOS_MODELS_DIR` 可覆盖默认模型目录。下载命令的 `--dir` 优先。 |
| 桌面设置 | 配置根下的 `settings.json` 及 `settings.lock` | 持锁合并改动并原子替换，保存界面语言、播控显隐偏好、字幕原声与翻译目标语言及选定的内置 ASR 和翻译模型 ID。模型文件仍由模型目录管理。损坏或不兼容的设置使用默认值。 |
| 播放列表 | 缓存根下的 `playlist.json` | 原子替换保存媒体路径和队列顺序。启动和查看列表时移除已不存在的文件路径。多个实例分别维护各自的队列，重启后恢复最近一次成功保存的队列。 |
| 最近播放 | 数据根下的 `recent-media.json` 及 `recent-media.lock` | 保存最多五个媒体路径，后台写入使用独立锁文件。 |
| 原生崩溃日志 | 缓存根下的 `crash-logs/aoidos-echo-crash-<pid>.log` | 桌面进程崩溃时由 Kit 写入本地文件。Sidecar 日志经 `stderr` 传回宿主，IPC 层保留最近的日志行供诊断。 |
| 生成的 SRT | 输入视频的同级目录 | CLI 默认输出与[桌面整片手动导出](../ai-pipeline/README.md#桌面整片翻译导出)使用 `<视频名>.srt`。桌面实时字幕连续处理完音轨后自动发布为 `<视频名>.<语言>.srt`。重名时在 `.srt` 前依次加 `.aoidos`、`.aoidos.2` 等后缀。目录无法写入时，已提交的字幕仍可从数据库恢复。 |
| 开发用 SDK | 工作区的 `.toolchain/sdk/<target>/` | `cargo xtask fetch-sdk` 校验并解压锁定产物。运行时可用 `AOIDOS_SDK_DIR` 指定 SDK 目录，或用 `AOIDOS_ASR_WORKER`、`AOIDOS_LLM_WORKER` 指定单个 Worker。 |

测试媒体和临时缓存位于仓库外。Linux 本地测试可通过 `XDG_CONFIG_HOME`、`XDG_CACHE_HOME` 和 `XDG_DATA_HOME` 使用独立目录。
