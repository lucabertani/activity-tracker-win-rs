//! System-wide CPU load, computed from the per-processor time counters the
//! kernel keeps (`SystemProcessorPerformanceInformation`): between two
//! readings, the load is the busy time summed over every logical processor
//! divided by the elapsed time summed over them, i.e. the weighted sum of
//! the per-core loads. 100% means every core saturated, 50% half the total
//! capacity in use.
//!
//! This is the time-based `\Processor Information(_Total)\% Processor Time`
//! counter (Performance Monitor, `typeperf`), and the CPU % of Task Manager
//! since its 2025 "standard metrics" update. Older Task Manager builds showed
//! "% Processor Utility" instead (now the optional "CPU Utility" column):
//! scaled by the clock relative to the base frequency, it reads higher while
//! boosting.

use std::ffi::c_void;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessorPerformanceInformation,
};
use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION;

use crate::model::CpuUsage;

/// Shortest window between two readings. The counters advance with the
/// clock tick (~15.6 ms), so a shorter window would be mostly noise.
pub const MIN_WINDOW: Duration = Duration::from_millis(250);

/// Cumulative times of one logical processor, in 100 ns units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreTimes {
    pub idle: u64,
    /// Kernel + user time; the kernel time already includes the idle time.
    pub total: u64,
}

/// Remembers the previous reading: each [`refresh`](Self::refresh) reports
/// the load since the one before.
pub struct CpuUsageMonitor {
    previous: Option<(Instant, Vec<CoreTimes>)>,
}

impl Default for CpuUsageMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuUsageMonitor {
    pub fn new() -> Self {
        Self {
            previous: read_core_times().map(|times| (Instant::now(), times)),
        }
    }

    /// Load since the previous call (or since `new`). Sleeps when that was
    /// less than [`MIN_WINDOW`] ago (the very first tick, a manual refresh
    /// right after a tick), so call it off the UI thread. `None` when the
    /// counters cannot be read.
    pub fn refresh(&mut self) -> Option<CpuUsage> {
        let waited = match &self.previous {
            Some((at, _)) => at.elapsed(),
            None => {
                self.previous = read_core_times().map(|times| (Instant::now(), times));
                Duration::ZERO
            }
        };
        if waited < MIN_WINDOW {
            std::thread::sleep(MIN_WINDOW - waited);
        }

        let now = read_core_times()?;
        let (_, before) = self.previous.replace((Instant::now(), now.clone()))?;
        usage_between(&before, &now)
    }
}

/// Load between two readings of the per-processor counters. `None` when
/// they do not describe the same processors or no time elapsed.
pub fn usage_between(before: &[CoreTimes], after: &[CoreTimes]) -> Option<CpuUsage> {
    if before.is_empty() || before.len() != after.len() {
        return None;
    }

    let mut busy_sum = 0u64;
    let mut elapsed_sum = 0u64;
    let per_core_percent = before
        .iter()
        .zip(after)
        .map(|(old, new)| {
            let elapsed = new.total.saturating_sub(old.total);
            let idle = new.idle.saturating_sub(old.idle).min(elapsed);
            let busy = elapsed - idle;
            busy_sum += busy;
            elapsed_sum += elapsed;
            percent(busy, elapsed)
        })
        .collect();

    (elapsed_sum > 0).then(|| CpuUsage {
        total_percent: percent(busy_sum, elapsed_sum),
        per_core_percent,
    })
}

fn percent(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64 * 100.0) as f32
    }
}

/// Current counters of every logical processor of this process's group
/// (all of them below 64 logical processors).
fn read_core_times() -> Option<Vec<CoreTimes>> {
    // Room for every active processor: the call fails on a short buffer
    // and reports how much it filled otherwise.
    let capacity = (unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize).max(1);
    let mut buffer = vec![SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default(); capacity];
    let mut returned = 0u32;
    let status = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            buffer.as_mut_ptr() as *mut c_void,
            (buffer.len() * size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>()) as u32,
            &mut returned,
        )
    };
    if status < 0 {
        return None;
    }

    let count = returned as usize / size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>();
    buffer.truncate(count.min(capacity));
    if buffer.is_empty() {
        return None;
    }
    Some(
        buffer
            .iter()
            .map(|info| CoreTimes {
                idle: info.IdleTime.max(0) as u64,
                total: (info.KernelTime.max(0) as u64).saturating_add(info.UserTime.max(0) as u64),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(idle: u64, total: u64) -> CoreTimes {
        CoreTimes { idle, total }
    }

    #[test]
    fn all_cores_busy_is_100() {
        let before = [core(0, 0), core(0, 0)];
        let after = [core(0, 1000), core(0, 1000)];
        let usage = usage_between(&before, &after).unwrap();
        assert_eq!(usage.total_percent, 100.0);
        assert_eq!(usage.per_core_percent, vec![100.0, 100.0]);
    }

    #[test]
    fn half_the_cores_saturated_is_50() {
        let before = [core(0, 0); 4];
        let after = [
            core(0, 1000),
            core(0, 1000),
            core(1000, 1000),
            core(1000, 1000),
        ];
        let usage = usage_between(&before, &after).unwrap();
        assert_eq!(usage.total_percent, 50.0);
        assert_eq!(usage.busiest_core_percent(), Some(100.0));
    }

    #[test]
    fn every_core_at_half_is_50() {
        let before = [core(100, 200); 8];
        let after = [core(600, 1200); 8];
        let usage = usage_between(&before, &after).unwrap();
        assert_eq!(usage.total_percent, 50.0);
        assert!(usage.per_core_percent.iter().all(|p| *p == 50.0));
    }

    #[test]
    fn cores_are_weighted_by_their_elapsed_time() {
        // A core observed for longer counts more: (900 + 0) / (1000 + 500).
        let before = [core(0, 0), core(0, 0)];
        let after = [core(100, 1000), core(500, 500)];
        let usage = usage_between(&before, &after).unwrap();
        assert_eq!(usage.total_percent, 60.0);
    }

    #[test]
    fn idle_cpu_is_0() {
        let before = [core(0, 0); 2];
        let after = [core(1000, 1000); 2];
        assert_eq!(usage_between(&before, &after).unwrap().total_percent, 0.0);
    }

    #[test]
    fn no_elapsed_time_or_mismatched_readings_give_nothing() {
        let same = [core(10, 20); 2];
        assert_eq!(usage_between(&same, &same), None);
        assert_eq!(
            usage_between(&[core(0, 0)], &[core(0, 1), core(0, 1)]),
            None
        );
        assert_eq!(usage_between(&[], &[]), None);
    }

    #[test]
    fn counters_going_backwards_do_not_underflow() {
        let before = [core(500, 1000)];
        let after = [core(400, 900)];
        assert_eq!(usage_between(&before, &after), None);
        // Idle growing faster than the total (rounding in the kernel).
        let usage = usage_between(&[core(0, 0)], &[core(1100, 1000)]).unwrap();
        assert_eq!(usage.total_percent, 0.0);
    }

    #[test]
    fn reads_the_real_counters() {
        let mut monitor = CpuUsageMonitor::new();
        let usage = monitor.refresh().expect("processor counters");
        assert!(usage.logical_cores() >= 1);
        assert!((0.0..=100.0).contains(&usage.total_percent));
        assert!(
            usage
                .per_core_percent
                .iter()
                .all(|p| (0.0..=100.0).contains(p))
        );
    }
}
