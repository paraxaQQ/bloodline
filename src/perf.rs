use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    pub cpu_percent: f32,
    pub mem_bytes: u64,
}

pub struct PerfCounter {
    last: Option<(Instant, f64)>,
    shown: Option<Usage>,
}

impl PerfCounter {
    pub fn new() -> Self {
        Self {
            last: None,
            shown: None,
        }
    }

    pub fn sample(&mut self) -> Option<Usage> {
        let cpu_secs = process_cpu_seconds()?;
        let mem_bytes = process_memory_bytes()?;
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Some(self.update(Instant::now(), cpu_secs, mem_bytes, cores))
    }

    fn update(&mut self, now: Instant, cpu_secs: f64, mem_bytes: u64, cores: usize) -> Usage {
        const MIN_STEP: Duration = Duration::from_millis(400);
        let cpu_percent = match self.last {
            Some((prev_at, prev_cpu)) if now.saturating_duration_since(prev_at) >= MIN_STEP => {
                let elapsed = now.duration_since(prev_at).as_secs_f64();
                let pct = ((cpu_secs - prev_cpu).max(0.0) / elapsed / cores as f64 * 100.0) as f32;
                self.last = Some((now, cpu_secs));
                pct
            }
            Some(_) => self.shown.map(|u| u.cpu_percent).unwrap_or(0.0),
            None => {
                self.last = Some((now, cpu_secs));
                0.0
            }
        };
        let usage = Usage {
            cpu_percent,
            mem_bytes,
        };
        self.shown = Some(usage);
        usage
    }
}

pub fn format_usage(u: Usage) -> String {
    let mem = if u.mem_bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", u.mem_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{} MB", u.mem_bytes / (1024 * 1024))
    };
    format!("cpu {:.1}% | mem {}", u.cpu_percent, mem)
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;

    type Handle = *mut c_void;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn secs(&self) -> f64 {
            (((self.high as u64) << 32) | self.low as u64) as f64 * 1e-7
        }
    }

    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn GetProcessTimes(
            process: Handle,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    #[link(name = "psapi")]
    unsafe extern "system" {
        fn GetProcessMemoryInfo(
            process: Handle,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    pub fn cpu_seconds() -> Option<f64> {
        let mut creation = FileTime { low: 0, high: 0 };
        let mut exit = FileTime { low: 0, high: 0 };
        let mut kernel = FileTime { low: 0, high: 0 };
        let mut user = FileTime { low: 0, high: 0 };
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        (ok != 0).then(|| kernel.secs() + user.secs())
    }

    pub fn memory_bytes() -> Option<u64> {
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<ProcessMemoryCounters>() as u32,
            )
        };
        (ok != 0).then_some(counters.working_set_size as u64)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    fn read_stat() -> Option<Vec<String>> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let end = stat.rfind(')')?;
        Some(
            stat[end + 1..]
                .split_whitespace()
                .map(str::to_string)
                .collect(),
        )
    }

    pub fn cpu_seconds() -> Option<f64> {
        let fields = read_stat()?;
        let utime: f64 = fields.get(11)?.parse().ok()?;
        let stime: f64 = fields.get(12)?.parse().ok()?;
        Some((utime + stime) / 100.0)
    }

    pub fn memory_bytes() -> Option<u64> {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        Some(resident_pages * 4096)
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    pub fn cpu_seconds() -> Option<f64> {
        None
    }

    pub fn memory_bytes() -> Option<u64> {
        None
    }
}

fn process_cpu_seconds() -> Option<f64> {
    platform::cpu_seconds()
}

fn process_memory_bytes() -> Option<u64> {
    platform::memory_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_normalizes_by_elapsed_time_and_cores() {
        let mut counter = PerfCounter::new();
        let t0 = Instant::now();
        let first = counter.update(t0, 10.0, 100 * 1024 * 1024, 4);
        assert_eq!(first.cpu_percent, 0.0);
        let second = counter.update(t0 + Duration::from_secs(1), 10.5, 100 * 1024 * 1024, 4);
        assert!((second.cpu_percent - 12.5).abs() < 0.01);
        let too_soon = counter.update(t0 + Duration::from_millis(1200), 11.5, 101 * 1024 * 1024, 4);
        assert!((too_soon.cpu_percent - 12.5).abs() < 0.01);
        assert_eq!(too_soon.mem_bytes, 101 * 1024 * 1024);
    }

    #[test]
    fn format_usage_shows_cpu_and_memory() {
        let mb = Usage {
            cpu_percent: 3.25,
            mem_bytes: 122 * 1024 * 1024,
        };
        assert_eq!(format_usage(mb), "cpu 3.2% | mem 122 MB");
        let gb = Usage {
            cpu_percent: 0.0,
            mem_bytes: 2 * 1024 * 1024 * 1024,
        };
        assert_eq!(format_usage(gb), "cpu 0.0% | mem 2.00 GB");
    }
}
