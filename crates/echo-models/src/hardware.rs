//! 读取系统可见的显存容量，缺少可靠信息时使用轻量 CPU 档。

#[cfg(any(not(target_os = "macos"), target_arch = "aarch64"))]
use std::process::{Command, Stdio};

use super::HardwareProfile;

#[cfg(any(windows, test))]
mod vulkan;

#[cfg(any(
    windows,
    test,
    target_os = "linux",
    all(target_os = "macos", target_arch = "aarch64")
))]
const MIB: u64 = 1024 * 1024;

#[derive(Default)]
struct DetectedHardware {
    profile: HardwareProfile,
    vulkan_name: Option<String>,
}

static HARDWARE: std::sync::OnceLock<DetectedHardware> = std::sync::OnceLock::new();

/// 异步预热硬件结果。后台线程无法创建时保留轻量推荐，避免从界面线程执行诊断。
pub fn start_hardware_detection() -> std::io::Result<std::thread::JoinHandle<HardwareProfile>> {
    std::thread::Builder::new()
        .name("echo-hardware".into())
        .spawn(detect_hardware_profile)
        .inspect_err(|_| {
            let _ = HARDWARE.set(DetectedHardware::default());
        })
}

/// 设置页和推理共用同一次探测。重启应用后重新读取硬件信息。
#[must_use]
pub fn detect_hardware_profile() -> HardwareProfile {
    HARDWARE.get_or_init(probe_hardware).profile
}

/// 仅在报告给出所选独显的名称时返回，不保证推理进程实际选中此卡。
#[must_use]
pub fn detected_vulkan_device_name() -> Option<&'static str> {
    HARDWARE.get()?.vulkan_name.as_deref()
}

fn probe_hardware() -> DetectedHardware {
    let cuda_mib = nvidia_memory_mib();
    #[cfg(windows)]
    let (vulkan_mib, vulkan_name) = vulkan::probe().unwrap_or_default();
    #[cfg(not(windows))]
    let (vulkan_mib, vulkan_name) = (discrete_memory_mib(), None);
    let metal_memory = apple_memory_mib();
    DetectedHardware {
        profile: HardwareProfile {
            vram_mb: cuda_mib.max(vulkan_mib),
            system_ram_mb: metal_memory,
            has_vulkan: vulkan_mib > 0,
            has_metal: metal_memory > 0,
            has_cuda: cuda_mib > 0,
        },
        vulkan_name: vulkan_name.filter(|_| vulkan_mib >= cuda_mib),
    }
}

#[cfg(any(not(target_os = "macos"), target_arch = "aarch64"))]
fn run_probe(command: &mut Command, timeout: std::time::Duration) -> Option<()> {
    let started = std::time::Instant::now();
    let mut child =
        aoidos_platform::spawn_background(command.stdin(Stdio::null()).stderr(Stdio::null()))
            .ok()?;
    let status =
        match aoidos_platform::process::wait_child(&mut child, || Ok(started.elapsed() >= timeout))
        {
            Ok(status) => status?,
            Err(error) => {
                eprintln!("硬件探测进程回收异常，尝试再次终止：{error}");
                if child.kill().is_ok() {
                    let _ = child.try_wait();
                }
                return None;
            }
        };
    status.success().then_some(())
}

#[cfg(any(not(target_os = "macos"), target_arch = "aarch64"))]
fn read_report(input: impl std::io::Read, limit: u64) -> Option<String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    let count = input.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (count as u64 <= limit).then(|| String::from_utf8_lossy_owned(bytes))
}

#[cfg(any(not(target_os = "macos"), target_arch = "aarch64"))]
fn probe_output(command: &mut Command) -> Option<String> {
    use std::io::Seek as _;
    // 直接重定向，不让管道容量限制探测进程退出。只采纳完整且成功的输出。
    let mut output = tempfile::tempfile().ok()?;
    run_probe(
        command.stdout(output.try_clone().ok()?),
        std::time::Duration::from_secs(4),
    )?;
    output.rewind().ok()?;
    read_report(output, 64 * 1024)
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

#[cfg(not(windows))]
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

#[cfg(all(test, any(not(target_os = "macos"), target_arch = "aarch64")))]
#[test]
fn report_requires_a_complete_bounded_read() {
    assert_eq!(read_report(b"4096".as_slice(), 4).as_deref(), Some("4096"));
    assert_eq!(read_report(b"40960".as_slice(), 4), None);
}

#[cfg(all(
    test,
    not(miri),
    any(not(target_os = "macos"), target_arch = "aarch64")
))]
#[test]
fn startup_failure_deadline_and_bad_exit_do_not_publish_reports() -> std::io::Result<()> {
    let probe = |arg: &str, timeout| {
        let mut command = Command::new(std::env::current_exe()?);
        Ok::<_, std::io::Error>(run_probe(command.arg(arg).stdout(Stdio::null()), timeout))
    };
    assert_eq!(probe("--list", std::time::Duration::ZERO)?, None);
    assert_eq!(
        probe("--invalid-hardware-arg", std::time::Duration::from_secs(5))?,
        None
    );
    assert_eq!(
        probe("--list", std::time::Duration::from_secs(5))?,
        Some(())
    );
    let missing = std::env::current_exe()?.join("absent-tool");
    assert_eq!(probe_output(&mut Command::new(missing)), None);
    Ok(())
}
