//! 读取系统可见的显存容量，缺少可靠信息时使用轻量 CPU 档。

#[cfg(any(not(target_os = "macos"), target_arch = "aarch64"))]
use std::process::{Command, Stdio};

use super::HardwareProfile;

#[cfg(any(target_os = "linux", all(target_os = "macos", target_arch = "aarch64")))]
const MIB: u64 = 1024 * 1024;

/// 返回可用于模型档位选择的宿主硬件信息。
#[must_use]
pub fn detect_hardware_profile() -> HardwareProfile {
    let cuda_mib = nvidia_memory_mib();
    let vulkan_mib = discrete_memory_mib();
    let metal_memory = apple_memory_mib();
    HardwareProfile {
        vram_mb: cuda_mib.max(vulkan_mib),
        system_ram_mb: metal_memory,
        has_vulkan: vulkan_mib > 0,
        has_metal: metal_memory > 0,
        has_cuda: cuda_mib > 0,
    }
}

#[cfg(any(not(target_os = "macos"), target_arch = "aarch64"))]
fn probe_output(command: &mut Command) -> Option<String> {
    // 保持探测与终端隔离。工具缺失、执行失败或无法解析时回退到轻量档。
    aoidos_platform::spawn_background(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .and_then(|child| child.wait_with_output())
    .ok()
    .filter(|out| out.status.success())
    .and_then(|out| String::from_utf8(out.stdout).ok())
}

// nvidia-smi 每个设备输出一行，单个设备无法查询时仍可使用其余结果。
#[cfg(any(
    not(target_os = "macos"),
    all(test, unix, not(miri), target_arch = "aarch64")
))]
fn largest_memory_mib(command: &mut Command) -> u64 {
    probe_output(command)
        .and_then(|output| {
            output
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .max()
        })
        .unwrap_or_default()
}

fn nvidia_memory_mib() -> u64 {
    #[cfg(target_os = "macos")]
    return 0;

    #[cfg(not(target_os = "macos"))]
    largest_memory_mib(
        Command::new("nvidia-smi")
            .args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"]),
    )
}

fn discrete_memory_mib() -> u64 {
    #[cfg(not(target_os = "linux"))]
    return 0;

    #[cfg(target_os = "linux")]
    {
        use std::fs;
        fs::read_dir("/sys/class/drm")
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                fs::read_to_string(entry.path().join("device/mem_info_vram_total")).ok()
            })
            .filter_map(|size| size.trim().parse::<u64>().ok())
            .map(|size| size / MIB)
            .max()
            .unwrap_or_default()
    }
}

fn apple_memory_mib() -> u64 {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    return 0;

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        probe_output(Command::new("sysctl").args(["-n", "hw.memsize"]))
            .and_then(|output| output.trim().parse::<u64>().ok())
            .map_or(0, |bytes| bytes / MIB)
    }
}

#[cfg(all(
    test,
    unix,
    not(miri),
    any(not(target_os = "macos"), target_arch = "aarch64")
))]
#[test]
fn memory_probe_uses_largest_value_only_on_success() {
    let probe = |script: &str| largest_memory_mib(Command::new("/bin/sh").args(["-c", script]));
    assert_eq!(probe("printf '1024\nunknown\n4096\n'; echo 8192 >&2"), 4096);
    assert_eq!(probe("echo 4096; exit 1"), 0);
    assert_eq!(probe("echo unknown"), 0);
}
