//! 读取系统可见的显存容量，缺少可靠信息时使用轻量 CPU 档。

#[cfg(any(not(target_os = "macos"), target_arch = "aarch64"))]
use std::process::Command;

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

fn nvidia_memory_mib() -> u64 {
    #[cfg(target_os = "macos")]
    return 0;

    #[cfg(not(target_os = "macos"))]
    {
        let mut command = Command::new("nvidia-smi");
        command.args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x0800_0000);
        }
        command
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| {
                std::str::from_utf8(&out.stdout)
                    .ok()?
                    .lines()
                    .filter_map(|line| line.trim().parse().ok())
                    .max()
            })
            .unwrap_or_default()
    }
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
        Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| {
                std::str::from_utf8(&out.stdout)
                    .ok()?
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .map_or(0, |bytes| bytes / MIB)
    }
}
