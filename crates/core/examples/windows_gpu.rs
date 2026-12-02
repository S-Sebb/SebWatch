//! Prints this Windows machine's GPUs as SebWatch reads them, and what reading them costs: the
//! first read (DXGI and building the PDH query), then the CPU time of each later read.
//! `cargo run -p sebwatch-core --example windows_gpu [reads]`
//!
//! Output lines are `key value…` for `scripts/test-windows-gpu.ps1` to check against Windows' own
//! counters.

#[cfg(windows)]
fn main() {
    use std::time::{Duration, Instant};

    use sebwatch_core::host::{Host, Native};
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

    let reads: u32 = std::env::args()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or(30);
    let cpu = || {
        let (mut a, mut b, mut kernel, mut user) = Default::default();
        // SAFETY: the current thread's pseudo-handle; the four times are written.
        unsafe { GetThreadTimes(GetCurrentThread(), &mut a, &mut b, &mut kernel, &mut user) };
        let t = |f: windows_sys::Win32::Foundation::FILETIME| {
            u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)
        };
        Duration::from_nanos((t(kernel) + t(user)) * 100)
    };
    let mib = |b: u64| b as f64 / 1048576.0;
    let private = || {
        use windows_sys::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: `c` is the size `cb` says.
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
        c.PrivateUsage as u64
    };

    let mut host = Native::new();
    // The groups the GPU figures are keyed by.
    host.memory().expect("memory");
    let private0 = private();
    let (start, cpu0) = (Instant::now(), cpu());
    let mut nvidia = host.nvidia(Duration::from_secs(2));
    let mut other = host.igpu();
    println!(
        "first {:.1} ms wall, {:.1} ms cpu",
        start.elapsed().as_secs_f64() * 1e3,
        (cpu() - cpu0).as_secs_f64() * 1e3
    );
    let (mut wall, mut used) = (Duration::ZERO, Duration::ZERO);
    for _ in 0..reads {
        // The reading is kept for half a second: a refresh is 2 s apart.
        std::thread::sleep(Duration::from_millis(600));
        let (start, cpu0) = (Instant::now(), cpu());
        nvidia = host.nvidia(Duration::from_secs(2));
        other = host.igpu();
        wall += start.elapsed();
        used += cpu() - cpu0;
    }
    println!(
        "private bytes +{:.1} MiB",
        mib(private().saturating_sub(private0))
    );
    println!(
        "read {:.2} ms wall, {:.2} ms cpu (mean of {reads})",
        wall.as_secs_f64() * 1e3 / f64::from(reads),
        used.as_secs_f64() * 1e3 / f64::from(reads)
    );

    if let Some(sebwatch_core::model::Nvidia::Awake(g)) = &nvidia {
        println!(
            "nvidia busy {} used_mib {:.1} total_mib {:.1} apps {}",
            g.utilization_percent.unwrap_or(0),
            mib(g.vram_used_bytes),
            mib(g.vram_total_bytes),
            g.apps.len()
        );
        let apps_vram: u64 = g.apps.values().map(|u| u.vram_bytes).sum();
        println!("nvidia_apps_mib {:.1}", mib(apps_vram));
        let mut apps: Vec<_> = g.apps.iter().collect();
        apps.sort_by_key(|(_, u)| std::cmp::Reverse(u.vram_bytes));
        for (group, u) in apps.iter().take(8) {
            println!(
                "nvidia_app {:.1} MiB {:.1}% {}",
                mib(u.vram_bytes),
                u.sm_percent,
                host.identify(group, None).name
            );
        }
    }
    if let Some(i) = &other {
        let vram = i.vram.map_or("none".into(), |(u, t)| {
            format!("{:.1}/{:.1}", mib(u), mib(t))
        });
        let mem = i.memory_total.map_or("none".into(), |t| {
            let u = i
                .memory_used
                .unwrap_or_else(|| i.usage.apps.values().map(|a| a.memory_bytes).sum());
            format!("{:.1}/{:.1}", mib(u), mib(t))
        });
        println!(
            "other {} busy {:.1} vram_mib {vram} mem_mib {mem} apps {}",
            i.vendor,
            i.usage.busy_percent,
            i.usage.apps.len()
        );
        let mut apps: Vec<_> = i.usage.apps.iter().collect();
        apps.sort_by_key(|(_, u)| std::cmp::Reverse(u.memory_bytes));
        for (group, u) in apps.iter().take(8) {
            println!(
                "other_app {:.1} MiB {:.1}% {}",
                mib(u.memory_bytes),
                u.busy_percent,
                host.identify(group, None).name
            );
        }
    }
    if nvidia.is_none() && other.is_none() {
        println!("no gpu");
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("windows_gpu runs on Windows only");
}
