//! Read OS counters only when the device sends its fleet report. Units are bytes and the
//! one-minute load average. Missing OS facilities simply leave their fields absent.
use nypi_node_proto::MachineHealth;

/// Apple exposes 32-bit page counts and 64-bit byte counts under the same sysctl interface.
#[cfg(target_vendor = "apple")]
fn counter(name: &std::ffi::CStr) -> Option<u64> {
    let mut bytes = [0u8; 8];
    let mut len = bytes.len();
    // SAFETY: the kernel receives the actual buffer capacity. No value is being set.
    if unsafe { libc::sysctlbyname(name.as_ptr(), bytes.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    match len {
        4 => Some(u32::from_ne_bytes(bytes[..4].try_into().ok()?) as u64),
        8 => Some(u64::from_ne_bytes(bytes)),
        _ => None,
    }
}

pub(super) fn sample() -> MachineHealth {
    let mut sample = MachineHealth::default();
    #[cfg(unix)]
    {
        // SAFETY: statvfs writes one initialized result on success; "." is NUL terminated.
        let mut disk = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::statvfs(c".".as_ptr(), disk.as_mut_ptr()) } == 0 {
            let disk = unsafe { disk.assume_init() };
            #[allow(clippy::unnecessary_cast)]
            {
                sample.free_disk = (disk.f_bavail as u64).checked_mul(disk.f_frsize as u64);
            }
        }
    }
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    {
        let mut load = 0.0;
        // SAFETY: one output slot is supplied.
        if unsafe { libc::getloadavg(&mut load, 1) } == 1 {
            sample.load_one = Some(load);
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Ok(info) = std::fs::read_to_string("/proc/meminfo") {
        let bytes = |field: &str| {
            info.lines()
                .find_map(|l| l.strip_prefix(field))?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        };
        sample.memory_bytes = bytes("MemTotal:");
        sample.available_memory = bytes("MemAvailable:");
    }
    #[cfg(target_vendor = "apple")]
    {
        sample.memory_bytes = counter(c"hw.memsize");
        // Immediately available pages. Linux instead reports its kernel's MemAvailable estimate.
        sample.available_memory = counter(c"vm.page_free_count")
            .zip(counter(c"hw.pagesize"))
            .and_then(|(count, size)| count.checked_mul(size));
    }
    sample
}
