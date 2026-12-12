#!/usr/bin/env bash
# 使用包含 libx264、libx265 与 libaom-av1 的 FFmpeg 生成原生播放测试样片。
set -euo pipefail
cd -- "$(dirname -- "$0")"

make_fixture() {
    local codec=$1 size=$2 color=$3 hz=$4
    shift 4
    ffmpeg -hide_banner -loglevel warning -y \
        -f lavfi -i "color=c=$color:s=$size:r=10:d=1.6" \
        -f lavfi -i "sine=frequency=$hz:sample_rate=8000:duration=0.525" \
        -map 0:v:0 -map 1:a:0 -map_metadata -1 \
        -c:a pcm_s16le -threads 1 -fflags +bitexact "$@" "$codec.mkv"
    printf '1\n00:00:00,000 --> 00:00:01,600\n%s fixture\n' "$codec" > "$codec.srt"
}

make_fixture h264 96x64 red 440 -c:v libx264 -pix_fmt yuv420p \
    -preset ultrafast -g 4 -bf 0
make_fixture hevc 80x64 blue 550 -c:v libx265 -pix_fmt yuv420p \
    -preset ultrafast -x265-params keyint=4:min-keyint=4:bframes=0:info=0:pools=none:frame-threads=1
make_fixture av1 64x48 green 660 -c:v libaom-av1 -pix_fmt yuv420p10le \
    -cpu-used 8 -g 4 -lag-in-frames 0
printf 'aoidos-echo invalid media fixture\n' > invalid.mkv
