#!/usr/bin/env bash
# 安装当前平台锁定的 SDK，再执行 Worker 和原生媒体测试。
set -euo pipefail

target="${1:?需要 SDK 目标平台}"
sdk_root="$PWD/.toolchain/sdk/$target"
media_dir="$sdk_root/aoidos-sdk-media-$target"

packages=(media ggml asr-worker llm-worker)
case "$target" in
  linux-x64) worker_ext=""; packages+=(ggml-cuda) ;;
  macos-arm64) worker_ext="" ;;
  win-x64) worker_ext=".exe" ;;
  *) echo "不支持的 SDK 目标平台：$target" >&2; exit 1 ;;
esac
for package in "${packages[@]}"; do
  cargo run --locked --quiet -p xtask -- fetch-sdk --target "$target" --package "$package" --cache-dir .toolchain/sdk-archives
done

# 先验证 Worker 能从各自的组件安装目录独立启动。
export AOIDOS_TEST_ASR_WORKER="$sdk_root/aoidos-sdk-asr-worker-$target/bin/aoidos-asr-worker$worker_ext"
export AOIDOS_TEST_LLM_WORKER="$sdk_root/aoidos-sdk-llm-worker-$target/bin/aoidos-llm-worker$worker_ext"
"$AOIDOS_TEST_ASR_WORKER" --self-test
"$AOIDOS_TEST_LLM_WORKER" --self-test

export AOIDOS_SDK_DIR="$sdk_root"
export AOIDOS_SDK_MEDIA_LIB_DIR="$media_dir/lib"
cargo_bin=cargo
case "$target" in
  linux-x64)
    export LD_LIBRARY_PATH="$AOIDOS_SDK_MEDIA_LIB_DIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    ;;
  macos-arm64)
    # 直接调用工具链二进制，避免系统 Shell 包装脚本清除 DYLD_*。
    cargo_bin="$(rustup which cargo)"
    export DYLD_LIBRARY_PATH="$AOIDOS_SDK_MEDIA_LIB_DIR${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}"
    ;;
  win-x64)
    # 原生 Cargo/MSVC 读取 Windows 路径。Git Bash 将 PATH 转为 Windows 搜索列表。
    AOIDOS_SDK_DIR=$(cygpath -aw "$sdk_root")
    AOIDOS_SDK_MEDIA_LIB_DIR=$(cygpath -aw "$media_dir/lib")
    AOIDOS_TEST_ASR_WORKER=$(cygpath -aw "$AOIDOS_TEST_ASR_WORKER")
    AOIDOS_TEST_LLM_WORKER=$(cygpath -aw "$AOIDOS_TEST_LLM_WORKER")
    export PATH="$media_dir/bin:$PATH"
    ;;
esac

"$cargo_bin" test --locked -p echo-ipc --test sdk_workers -- --ignored --test-threads=1
"$cargo_bin" test --locked -p echo-app --lib --test native_playback --features native-media -- --test-threads=1
