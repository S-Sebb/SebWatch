//! Prints this Windows machine's memory as SebWatch splits it, and fails unless the parts sum to
//! total RAM and agree with what Windows reports apart from them. CI runs it on
//! `windows-latest`.
//! `cargo run -p sebwatch-core --example windows_memory`

#[cfg(windows)]
fn main() {
    use sebwatch_core::host::{Host, Native};

    let mib = |b: u64| b as f64 / 1048576.0;
    let mut host = Native::new();
    let start = std::time::Instant::now();
    let m = host.memory().expect("memory");
    let first = start.elapsed();
    let start = std::time::Instant::now();
    host.memory().expect("memory");
    println!("memory(): first {first:.1?}, then {:.1?}", start.elapsed());

    let apps: u64 = m.apps.iter().map(|a| a.ram).sum();
    for a in m.apps.iter().take(10) {
        let name = host.identify(&a.groups[0], None).name;
        println!("{:>10.1} MiB  {name}", mib(a.ram));
    }
    let rows = [
        ("Apps", apps),
        ("Compressed memory", m.zswap_pool),
        ("Kernel, drivers and unattributed", m.kernel_and_drivers),
        ("File cache", m.system_caches),
        ("Free", m.free),
    ];
    for (name, size) in rows {
        println!("{:>10.1} MiB  {name}", mib(size));
    }
    for (name, size) in &m.kernel_parts {
        println!("{:>10.1} MiB    {name}", mib(*size));
    }
    let sum: u64 = rows.iter().map(|r| r.1).sum();
    println!(
        "{:>10.1} MiB  sum, of total {:.1} MiB",
        mib(sum),
        mib(m.total)
    );
    println!("{:>10.1} MiB  available", mib(m.available));
    let (size, free) = host.swap().expect("page file");
    println!(
        "page file: {:.1} MiB used of {:.1} MiB",
        mib(size - free),
        mib(size)
    );
    if let Some((used, limit)) = host.commit() {
        println!("commit: {:.1} MiB of {:.1} MiB", mib(used), mib(limit));
    }

    // The remainder is what the rest leaves, so the sum holds by construction: these check the
    // parts against figures read apart from them.
    let mut failed = Vec::new();
    if sum != m.total {
        failed.push("the parts don't sum to total RAM");
    }
    if m.kernel_and_drivers == 0 {
        failed.push("no remainder: the parts claim more than there is");
    }
    let named: u64 = m.kernel_parts.iter().map(|(_, size)| size).sum();
    if named > m.kernel_and_drivers {
        failed.push("the pools and modified pages exceed the remainder they are part of");
    }
    if m.kernel_and_drivers >= m.total / 2 {
        failed.push("the remainder is half of RAM or more");
    }
    // Read moments apart: within 2% of RAM.
    if (m.free + m.system_caches).abs_diff(m.available) > m.total / 50 {
        failed.push("Free plus File cache is not what Windows calls available");
    }
    if apps == 0 || m.apps.len() < 10 {
        failed.push("too few apps");
    }
    for f in &failed {
        eprintln!("FAIL {f}");
    }
    std::process::exit(i32::from(!failed.is_empty()));
}

#[cfg(not(windows))]
fn main() {
    eprintln!("windows_memory runs on Windows only");
}
