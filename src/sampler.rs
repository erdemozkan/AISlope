//! Reads disk and swap statistics using cheap syscalls (no shelling out).

use std::ffi::CString;

use objc2_foundation::{
    NSArray, NSNumber, NSString, NSURL, NSURLVolumeAvailableCapacityForImportantUsageKey,
    NSURLVolumeLocalizedNameKey,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pressure {
    #[default]
    Unknown,
    Normal,
    Warning,
    Critical,
}

impl Pressure {
    pub fn label(self) -> &'static str {
        match self {
            Pressure::Unknown => "Unknown",
            Pressure::Normal => "Normal",
            Pressure::Warning => "Warning",
            Pressure::Critical => "Critical",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    /// Total capacity of the boot volume's container, in bytes.
    pub total: u64,
    /// Space that is free right now (statvfs), in bytes.
    pub free: u64,
    /// Free + purgeable space, as Finder reports it, in bytes.
    pub available: u64,
    /// Total swap allocated (vm.swapusage), in bytes.
    pub swap_total: u64,
    /// Swap in use (vm.swapusage), in bytes.
    pub swap_used: u64,
    /// Number of swapfileN files in /System/Volumes/VM.
    pub swap_files: u32,
    /// Combined on-disk size of those swap files, in bytes.
    pub swap_files_bytes: u64,
    pub pressure: Pressure,
    pub mem: Memory,
}

/// RAM breakdown in bytes, using Activity Monitor's definitions.
#[derive(Clone, Copy, Debug, Default)]
pub struct Memory {
    pub total: u64,
    /// Anonymous memory owned by apps (internal − purgeable pages).
    pub app: u64,
    pub wired: u64,
    pub compressed: u64,
    /// File cache + purgeable: reclaimable on demand.
    pub cached: u64,
    /// Pages that are free right now.
    pub free: u64,
}

impl Memory {
    /// "Memory Used" in Activity Monitor: app + wired + compressed.
    pub fn used(&self) -> u64 {
        (self.app + self.wired + self.compressed).min(self.total)
    }
    /// What can be handed to apps without swapping: everything not used.
    pub fn available(&self) -> u64 {
        self.total.saturating_sub(self.used())
    }
}

impl Snapshot {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
    pub fn purgeable(&self) -> u64 {
        self.available.saturating_sub(self.free)
    }
}

const ROOT: &str = "/";
const VM_DIR: &str = "/System/Volumes/VM";

pub fn sample() -> Snapshot {
    let (total, free) = statvfs(ROOT).unwrap_or((0, 0));
    let available = important_available(ROOT).unwrap_or(free).max(free);
    let (swap_total, swap_used) = swap_usage().unwrap_or((0, 0));
    let (swap_files, swap_files_bytes) = swap_files();
    Snapshot {
        total,
        free,
        available,
        swap_total,
        swap_used,
        swap_files,
        swap_files_bytes,
        pressure: pressure(),
        mem: memory().unwrap_or_default(),
    }
}

/// Mirrors `struct vm_statistics64` from <mach/vm_statistics.h>.
#[repr(C, align(8))]
#[derive(Default)]
struct VmStatistics64 {
    free_count: u32,
    active_count: u32,
    inactive_count: u32,
    wire_count: u32,
    zero_fill_count: u64,
    reactivations: u64,
    pageins: u64,
    pageouts: u64,
    faults: u64,
    cow_faults: u64,
    lookups: u64,
    hits: u64,
    purges: u64,
    purgeable_count: u32,
    speculative_count: u32,
    decompressions: u64,
    compressions: u64,
    swapins: u64,
    swapouts: u64,
    compressor_page_count: u32,
    throttled_count: u32,
    external_page_count: u32,
    internal_page_count: u32,
    total_uncompressed_pages_in_compressor: u64,
}

const HOST_VM_INFO64: i32 = 4;

unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

fn memory() -> Option<Memory> {
    let total = sysctl::<u64>("hw.memsize")?;
    let page = sysctl::<u64>("hw.pagesize")?;
    let mut vm = VmStatistics64::default();
    let mut count = (std::mem::size_of::<VmStatistics64>() / std::mem::size_of::<i32>()) as u32;
    let kr = unsafe {
        host_statistics64(
            mach_host_self(),
            HOST_VM_INFO64,
            &mut vm as *mut VmStatistics64 as *mut i32,
            &mut count,
        )
    };
    if kr != 0 {
        return None;
    }
    let p = |pages: u32| pages as u64 * page;
    Some(Memory {
        total,
        app: p(vm.internal_page_count.saturating_sub(vm.purgeable_count)),
        wired: p(vm.wire_count),
        compressed: p(vm.compressor_page_count),
        cached: p(vm.external_page_count) + p(vm.purgeable_count),
        // free_count already includes speculative pages.
        free: p(vm.free_count),
    })
}

/// Returns (total, free-for-unprivileged-users) in bytes.
fn statvfs(path: &str) -> Option<(u64, u64)> {
    let c = CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let frsize = st.f_frsize as u64;
    Some((st.f_blocks as u64 * frsize, st.f_bavail as u64 * frsize))
}

/// Available capacity including purgeable space ("for important usage").
fn important_available(path: &str) -> Option<u64> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let key = unsafe { NSURLVolumeAvailableCapacityForImportantUsageKey };
    let values = url
        .resourceValuesForKeys_error(&NSArray::from_slice(&[key]))
        .ok()?;
    let num = values.objectForKey(key)?.downcast::<NSNumber>().ok()?;
    u64::try_from(num.longLongValue()).ok()
}

/// Localized name of the boot volume, e.g. "Macintosh HD".
pub fn volume_name() -> String {
    let url = NSURL::fileURLWithPath(&NSString::from_str(ROOT));
    let key = unsafe { NSURLVolumeLocalizedNameKey };
    url.resourceValuesForKeys_error(&NSArray::from_slice(&[key]))
        .ok()
        .and_then(|v| v.objectForKey(key))
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "Startup disk".into())
}

fn sysctl<T: Default>(name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    let mut value = T::default();
    let mut size = std::mem::size_of::<T>();
    let r = unsafe {
        libc::sysctlbyname(
            c.as_ptr(),
            &mut value as *mut T as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (r == 0).then_some(value)
}

/// Mirrors `struct xsw_usage` from <sys/sysctl.h>.
#[repr(C)]
#[derive(Default)]
struct XswUsage {
    total: u64,
    avail: u64,
    used: u64,
    pagesize: u32,
    encrypted: i32,
}

fn swap_usage() -> Option<(u64, u64)> {
    sysctl::<XswUsage>("vm.swapusage").map(|x| (x.total, x.used))
}

fn swap_files() -> (u32, u64) {
    let Ok(dir) = std::fs::read_dir(VM_DIR) else {
        return (0, 0);
    };
    dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("swapfile"))
        .fold((0, 0), |(n, bytes), e| {
            (n + 1, bytes + e.metadata().map(|m| m.len()).unwrap_or(0))
        })
}

fn pressure() -> Pressure {
    match sysctl::<i32>("kern.memorystatus_vm_pressure_level") {
        Some(1) => Pressure::Normal,
        Some(2) => Pressure::Warning,
        Some(4) => Pressure::Critical,
        _ => Pressure::Unknown,
    }
}

/// Decimal gigabytes, matching Finder.
pub fn gb(bytes: u64) -> f64 {
    bytes as f64 / 1e9
}

/// Binary gigabytes (GiB), which is how macOS reports RAM and swap.
pub fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// RAM/swap amount, labelled "GB" like Activity Monitor does.
pub fn fmt_mem(bytes: u64) -> String {
    format!("{:.1} GB", gib(bytes))
}

pub fn fmt_gb(bytes: u64) -> String {
    let g = gb(bytes);
    if g >= 1000.0 {
        format!("{:.2} TB", g / 1000.0)
    } else {
        format!("{:.1} GB", g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_is_sane() {
        let s = sample();
        assert!(s.total > 0);
        assert!(s.free <= s.total);
        assert!(s.available >= s.free);
        assert!(s.swap_used <= s.swap_total);
        assert!(s.mem.total > 0);
        assert!(s.mem.used() <= s.mem.total);
        assert!(s.mem.free <= s.mem.total);
    }

    #[test]
    fn formats() {
        assert_eq!(fmt_gb(34_200_000_000), "34.2 GB");
        assert_eq!(fmt_gb(1_500_000_000_000), "1.50 TB");
    }
}
