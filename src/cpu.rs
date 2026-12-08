//! Per-core CPU usage from Mach `host_processor_info`, measured as the change
//! in tick counters between two samples.

use std::ffi::CString;
use std::time::{Duration, Instant};

/// A core counts as "active" when it is busier than this (percent).
pub const ACTIVE_THRESHOLD: f64 = 20.0;

/// Samples closer together than this reuse the previous result, so an extra
/// refresh (e.g. opening the popover) doesn't produce a noisy reading.
const MIN_GAP: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Default)]
pub struct CpuStats {
    /// Average across all cores, 0–100.
    pub total: f64,
    /// Each core's usage, 0–100, in kernel order.
    pub per_core: Vec<f64>,
    /// Cores busier than ACTIVE_THRESHOLD.
    pub active: usize,
    /// Performance / efficiency core counts on Apple silicon (0 if unknown).
    pub p_cores: usize,
    pub e_cores: usize,
}

pub struct CpuSampler {
    prev: Option<(Instant, Vec<[u32; 4]>)>,
    last: Option<CpuStats>,
    p_cores: usize,
    e_cores: usize,
}

impl CpuSampler {
    pub fn new() -> Self {
        let mut s = Self {
            prev: None,
            last: None,
            p_cores: sysctl_u32("hw.perflevel0.logicalcpu").unwrap_or(0) as usize,
            e_cores: sysctl_u32("hw.perflevel1.logicalcpu").unwrap_or(0) as usize,
        };
        // Take a baseline so the first real sample has something to diff against.
        s.prev = read_ticks().map(|t| (Instant::now(), t));
        s
    }

    /// Returns usage since the previous sample (None until a baseline exists).
    pub fn sample(&mut self) -> Option<CpuStats> {
        let now = Instant::now();
        if let Some((t, _)) = &self.prev {
            if now.duration_since(*t) < MIN_GAP && self.last.is_some() {
                return self.last.clone();
            }
        }
        let ticks = read_ticks()?;
        let stats = self.prev.as_ref().and_then(|(_, prev)| {
            (prev.len() == ticks.len()).then(|| self.compute(prev, &ticks))
        });
        self.prev = Some((now, ticks));
        if stats.is_some() {
            self.last = stats;
        }
        self.last.clone()
    }

    fn compute(&self, prev: &[[u32; 4]], cur: &[[u32; 4]]) -> CpuStats {
        let per_core: Vec<f64> = prev.iter().zip(cur).map(|(a, b)| core_usage(a, b)).collect();
        let total = per_core.iter().sum::<f64>() / per_core.len().max(1) as f64;
        let active = per_core.iter().filter(|&&u| u > ACTIVE_THRESHOLD).count();
        CpuStats {
            total,
            per_core,
            active,
            p_cores: self.p_cores,
            e_cores: self.e_cores,
        }
    }
}

/// Ticks are [user, system, idle, nice]; counters may wrap, hence wrapping_sub.
fn core_usage(prev: &[u32; 4], cur: &[u32; 4]) -> f64 {
    let d: Vec<u64> = (0..4).map(|i| cur[i].wrapping_sub(prev[i]) as u64).collect();
    let busy = d[0] + d[1] + d[3];
    let all = busy + d[2];
    if all == 0 {
        0.0
    } else {
        busy as f64 / all as f64 * 100.0
    }
}

// ---------------------------------------------------------------- Mach FFI

type MachPort = u32;
type KernReturn = i32;
const PROCESSOR_CPU_LOAD_INFO: i32 = 2;
const CPU_STATE_MAX: usize = 4;

unsafe extern "C" {
    fn mach_host_self() -> MachPort;
    static mach_task_self_: MachPort;
    fn host_processor_info(
        host: MachPort,
        flavor: i32,
        out_processor_count: *mut u32,
        out_processor_info: *mut *mut i32,
        out_processor_info_cnt: *mut u32,
    ) -> KernReturn;
    fn vm_deallocate(target_task: MachPort, address: usize, size: usize) -> KernReturn;
}

fn read_ticks() -> Option<Vec<[u32; 4]>> {
    let mut count: u32 = 0;
    let mut info: *mut i32 = std::ptr::null_mut();
    let mut info_cnt: u32 = 0;
    let kr = unsafe {
        host_processor_info(
            mach_host_self(),
            PROCESSOR_CPU_LOAD_INFO,
            &mut count,
            &mut info,
            &mut info_cnt,
        )
    };
    if kr != 0 || info.is_null() {
        return None;
    }
    let raw = unsafe { std::slice::from_raw_parts(info, info_cnt as usize) };
    let ticks = raw
        .chunks_exact(CPU_STATE_MAX)
        .take(count as usize)
        .map(|c| [c[0] as u32, c[1] as u32, c[2] as u32, c[3] as u32])
        .collect();
    // The kernel allocated this buffer in our address space; give it back.
    unsafe {
        vm_deallocate(
            mach_task_self_,
            info as usize,
            info_cnt as usize * std::mem::size_of::<i32>(),
        );
    }
    Some(ticks)
}

fn sysctl_u32(name: &str) -> Option<u32> {
    let c = CString::new(name).ok()?;
    let mut v: u32 = 0;
    let mut size = std::mem::size_of::<u32>();
    let r = unsafe {
        libc::sysctlbyname(
            c.as_ptr(),
            &mut v as *mut u32 as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (r == 0).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_math() {
        // 30 user + 10 system + 60 idle + 0 nice => 40% busy.
        assert_eq!(core_usage(&[0, 0, 0, 0], &[30, 10, 60, 0]), 40.0);
        assert_eq!(core_usage(&[5, 5, 5, 5], &[5, 5, 5, 5]), 0.0);
        // Counter wrap-around.
        assert_eq!(core_usage(&[u32::MAX, 0, 0, 0], &[9, 0, 10, 0]), 50.0);
    }

    #[test]
    fn reads_all_cores() {
        let mut s = CpuSampler::new();
        std::thread::sleep(Duration::from_millis(600));
        let stats = s.sample().expect("cpu stats");
        assert!(!stats.per_core.is_empty());
        assert!((0.0..=100.0).contains(&stats.total));
        assert!(stats.active <= stats.per_core.len());
    }
}
