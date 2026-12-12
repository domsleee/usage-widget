//! Native process counters. Run each benchmark in its own test process so the
//! peak belongs to that workload. No sampling thread or external tools.
use std::time::{Duration, Instant};

#[cfg(unix)]
fn counters() -> (Duration, u64) {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage writes the whole struct when it reports success.
    let usage = unsafe {
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()), 0);
        usage.assume_init()
    };
    let time = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    // Darwin reports bytes. Linux reports KiB.
    let scale = if cfg!(target_os = "macos") { 1 } else { 1024 };
    (
        time(usage.ru_utime) + time(usage.ru_stime),
        usage.ru_maxrss as u64 * scale,
    )
}

#[cfg(windows)]
fn counters() -> (Duration, u64) {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    let mut memory = PROCESS_MEMORY_COUNTERS::default();
    let size = size_of_val(&memory) as u32;
    // SAFETY: the current process pseudo-handle needs no close. All outputs
    // are valid, distinct writable structs with the size expected by Win32.
    unsafe {
        let process = GetCurrentProcess();
        assert_ne!(
            GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user),
            0
        );
        assert_ne!(K32GetProcessMemoryInfo(process, &mut memory, size), 0);
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (
        Duration::from_nanos((ticks(user) + ticks(kernel)) * 100),
        memory.PeakWorkingSetSize as u64,
    )
}

#[derive(Default)]
pub(super) struct Samples {
    elapsed: Vec<Duration>,
    cpu: Duration,
    peak: u64,
}

impl Samples {
    pub fn measure(&mut self, f: impl FnOnce()) {
        let (before, _) = counters();
        let start = Instant::now();
        f();
        self.elapsed.push(start.elapsed());
        let (after, peak) = counters();
        self.cpu += after - before;
        self.peak = peak;
    }

    pub fn report(mut self, name: &str) {
        self.elapsed.sort_unstable();
        let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
        let record = serde_json::json!({
            "name": name, "samples": self.elapsed.len(),
            "median_ms": ms(self.elapsed[self.elapsed.len() / 2]),
            "cpu_ms": ms(self.cpu), "peak_mib": self.peak as f64 / 1_048_576.0
        });
        println!("WIDGET_PERF {record}");
    }
}
