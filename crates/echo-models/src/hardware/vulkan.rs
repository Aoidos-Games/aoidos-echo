//! Windows 系统 Vulkan 诊断报告中的独显设备本地堆。

use super::MIB;

#[cfg(windows)]
pub(super) fn probe() -> Option<(u64, Option<String>)> {
    use std::process::{Command, Stdio};
    let root = std::path::PathBuf::from(std::env::var_os("SystemRoot")?);
    if !root.is_absolute() {
        return None;
    }
    let program = root.join("System32/vulkaninfo.exe");
    if !program.is_file() {
        return None;
    }
    // Windows 版 vulkaninfo 直接输出文本会等待控制台。相对文件名同时避开窄字符路径。
    let scratch = tempfile::tempdir().ok()?;
    let mut command = Command::new(program);
    command
        .current_dir(scratch.path())
        .args(["--text", "--output", "gpu.txt"])
        .stdout(Stdio::null());
    super::run_probe(&mut command, std::time::Duration::from_secs(6))?;
    let report = super::read_report(
        std::fs::File::open(scratch.path().join("gpu.txt")).ok()?,
        2 * 1024 * 1024,
    )?;
    let (size, name) = discrete_device(&report)?;
    Some((size, name.map(str::to_owned)))
}

fn field<'a>(section: &'a str, name: &str) -> Option<&'a str> {
    section.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == name).then(|| value.trim())
    })
}

fn discrete_device(report: &str) -> Option<(u64, Option<&str>)> {
    // 核显的 DEVICE_LOCAL 堆可以大于独显显存。先按设备类型过滤，再取单个最大堆，
    // 避免合并多卡容量，或将共享系统内存、瞬时 budget 当成专用显存。
    report
        .split("VkPhysicalDeviceProperties:")
        .skip(1)
        .filter_map(|device| {
            let (properties, memory) = device.split_once("VkPhysicalDeviceMemoryProperties:")?;
            if !matches!(
                field(properties, "deviceType")?,
                "PHYSICAL_DEVICE_TYPE_DISCRETE_GPU" | "VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU"
            ) {
                return None;
            }
            let (heaps, _) = memory.split_once("memoryTypes:")?;
            let bytes = heaps
                .split("memoryHeaps[")
                .skip(1)
                .filter(|heap| {
                    heap.lines().any(|line| {
                        matches!(
                            line.trim(),
                            "MEMORY_HEAP_DEVICE_LOCAL_BIT" | "VK_MEMORY_HEAP_DEVICE_LOCAL_BIT"
                        )
                    })
                })
                .filter_map(|heap| {
                    field(heap, "size")?
                        .split_ascii_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()
                })
                .max()?;
            let memory = bytes / MIB;
            let name = field(properties, "deviceName").filter(|name| !name.is_empty());
            (memory > 0).then_some((memory, name))
        })
        .max_by_key(|(memory, _)| *memory)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discrete_memory_mib(report: &str) -> u64 {
        discrete_device(report).map_or(0, |(size, _)| size)
    }

    const MIXED: &str = "GPU0:
VkPhysicalDeviceProperties:
    deviceType = PHYSICAL_DEVICE_TYPE_DISCRETE_GPU
    deviceName = AMD Radeon RX 9070 XT
VkPhysicalDeviceMemoryProperties:
memoryHeaps: count = 2
    memoryHeaps[0]:
        size = 33454620672 (31.16 GiB)
        flags: None
    memoryHeaps[1]:
        size   = 17095983104 (15.92 GiB)
        budget = 16168480768
        flags: count = 2
            MEMORY_HEAP_DEVICE_LOCAL_BIT
            MEMORY_HEAP_MULTI_INSTANCE_BIT
memoryTypes: count = 16
GPU1:
VkPhysicalDeviceProperties:
    deviceType = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
VkPhysicalDeviceMemoryProperties:
memoryHeaps: count = 1
    memoryHeaps[0]:
        size = 22482059264
        flags: count = 1
            MEMORY_HEAP_DEVICE_LOCAL_BIT
memoryTypes: count = 8";

    #[test]
    fn larger_shared_heaps_and_integrated_gpus_do_not_change_the_tier() {
        assert_eq!(
            discrete_device(MIXED),
            Some((16_304, Some("AMD Radeon RX 9070 XT")))
        );
        let Some((discrete, integrated)) = MIXED.split_once("GPU1:") else {
            panic!("双显卡夹具缺少第二个设备");
        };
        let reversed = format!("GPU1:{integrated}\n{discrete}");
        assert_eq!(discrete_memory_mib(&reversed), 16_304);
        let multi = MIXED.replace("INTEGRATED_GPU", "DISCRETE_GPU");
        assert_eq!(discrete_device(&multi), Some((21_440, None)));
        assert_eq!(discrete_device(integrated), None);
        assert_eq!(
            discrete_device(&MIXED.replacen("VkPhysicalDeviceMemoryProperties:", "missing:", 1)),
            None
        );
    }

    #[test]
    fn prefixed_flags_and_windows_line_endings_preserve_capacity() {
        let report = MIXED
            .replace("PHYSICAL_DEVICE_TYPE_", "VK_PHYSICAL_DEVICE_TYPE_")
            .replace("MEMORY_HEAP_", "VK_MEMORY_HEAP_")
            .replace('\n', "\r\n");
        assert_eq!(discrete_memory_mib(&report), 16_304);
    }

    #[test]
    fn incomplete_unknown_and_invalid_reports_do_not_promote_cpu() {
        assert_eq!(discrete_memory_mib(""), 0);
        assert_eq!(
            discrete_memory_mib(&MIXED.replace("DISCRETE_GPU", "CPU")),
            0
        );
        assert_eq!(
            discrete_memory_mib(&MIXED.replace("17095983104", "unknown")),
            0
        );
        assert_eq!(
            discrete_memory_mib(&MIXED.replace(
                "MEMORY_HEAP_DEVICE_LOCAL_BIT",
                "MEMORY_PROPERTY_DEVICE_LOCAL_BIT"
            )),
            0
        );
        assert_eq!(
            discrete_memory_mib(&MIXED.replace("memoryTypes:", "missing:")),
            0
        );
    }
}
