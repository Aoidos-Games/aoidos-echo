# 原生播放测试样片

合成画面来自 FFmpeg `color` 滤镜，音轨来自 `sine` 滤镜。样片、字幕和生成脚本使用仓库许可证。

| 文件 | 视频 | 画面 |
| --- | --- | --- |
| `h264.mkv` | 96 × 64 H.264 8 位 | 红 |
| `hevc.mkv` | 80 × 64 HEVC 8 位 | 蓝 |
| `av1.mkv` | 64 × 48 AV1 10 位 | 绿 |

每段视频有 16 帧，帧率为 10 fps，从 PTS 0 开始。16 位 PCM 音轨为 8 kHz 单声道，长度为 525 ms，覆盖音轨用尽后软时钟在同次刷新继续推进的情形。同名 SRT 让控制器使用已有字幕。 `invalid.mkv` 是用于验证打开错误的纯文本。

使用带 `libx264`、`libx265` 和 `libaom-av1` 的 FFmpeg 运行以下命令即可重新生成。已在 Ubuntu 24.04 的 FFmpeg 6.1.1 上验证。

```bash
bash crates/echo-app/tests/fixtures/generate.sh
```
