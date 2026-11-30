//! Prints this Windows machine's CPU use over a few seconds as SebWatch reads it: the whole
//! system's, the busiest apps', and one process's with its app, for `scripts/test-windows-cpu.ps1`
//! to compare with Windows' own counters.
//! `cargo run -p sebwatch-core --example windows_cpu -- <seconds> [pid]`

#[cfg(windows)]
fn main() {
    use std::time::{Duration, Instant};

    use sebwatch_core::accounting;
    use sebwatch_core::host::{Host, Native};
    use sebwatch_core::model::GroupKey;

    let mut args = std::env::args().skip(1);
    let secs: f64 = args.next().map_or(3.0, |s| s.parse().expect("seconds"));
    let pid: Option<u32> = args.next().map(|s| s.parse().expect("pid"));

    let mut host = Native::new();
    let read = |host: &mut Native| {
        let m = host.memory().expect("memory");
        let mut keys: Vec<GroupKey> = m.apps.iter().flat_map(|a| a.groups.clone()).collect();
        keys.push(GroupKey::default());
        let group = pid.and_then(|pid| host.groups().get(&pid).cloned());
        let procs = group.map(|g| host.processes(&[g], &Default::default()));
        (
            Instant::now(),
            host.cpu_io(&keys),
            procs.unwrap_or_default(),
            m,
        )
    };
    let (t0, before, procs0, _) = read(&mut host);
    std::thread::sleep(Duration::from_secs_f64(secs));
    let (t1, after, procs1, m) = read(&mut host);
    let elapsed = t1 - t0;
    let rates = accounting::rates(&before, &after, elapsed);

    let whole = rates[&GroupKey::default()];
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!("whole {:.2} cores of {cores}", whole.cpu_cores);
    if let Some((read, write)) = whole.io {
        println!("disk {:.0} bytes/s", read + write);
    }
    let mut apps: Vec<_> = m
        .apps
        .iter()
        .map(|a| (a.groups.iter().map(|g| rates[g].cpu_cores).sum::<f64>(), a))
        .collect();
    println!(
        "apps {:.2} cores",
        apps.iter().map(|(cores, _)| cores).sum::<f64>()
    );
    apps.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (cores, app) in apps.iter().take(10) {
        let name = host.identify(&app.groups[0], None).name;
        println!("{cores:6.2}  {name}");
    }

    if let Some(pid) = pid {
        let drill = accounting::drill_down(0, &procs0, &procs1, elapsed);
        let group = &drill.groups[0];
        let row = group.processes.iter().find(|p| p.pid == pid).expect("pid");
        println!(
            "app {:.2} cores {}",
            rates[&group.group].cpu_cores,
            group.processes.len()
        );
        println!("process {pid} {:.2} cores", row.cpu_cores);
        println!("start {}", host.started_at(row).expect("start"));
        println!("about {}", row.args.join(" "));
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("windows_cpu runs on Windows only");
}
