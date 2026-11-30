//! Prints this Windows machine's apps as SebWatch groups them: key, name, detail, icon and
//! processes. `--record <file>` also writes the raw process table, the parser's test fixture.
//! `cargo run -p sebwatch-core --example windows_apps [-- --record table.bin]`

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::collections::BTreeMap;

    use sebwatch_core::host::{Host, Native};
    use sebwatch_core::windows::{naming, ntprocess};

    let args: Vec<String> = std::env::args().collect();
    if let Some(file) = args
        .iter()
        .position(|a| a == "--record")
        .map(|i| &args[i + 1])
    {
        // The buffer's address first: its names point into it.
        let (buf, base) = ntprocess::read_raw()?;
        std::fs::write(file, [&base.to_le_bytes()[..], &buf].concat())?;
    }

    let mut host = Native::new();
    let start = std::time::Instant::now();
    host.refresh()?;
    let first = start.elapsed();
    let start = std::time::Instant::now();
    host.refresh()?;
    println!("refresh: first {first:.1?}, then {:.1?}", start.elapsed());

    let mut apps: BTreeMap<_, (u64, Vec<String>)> = BTreeMap::new();
    for p in host.table() {
        let Some(group) = host.groups().get(&p.pid) else {
            println!("kernel: {} {}", p.pid, p.name);
            continue;
        };
        let app = apps.entry(group.clone()).or_default();
        app.0 += p.private_working_set;
        app.1.push(format!("{} {}", p.name, p.pid));
    }
    let mut apps: Vec<_> = apps.into_iter().collect();
    apps.sort_by_key(|(_, (ram, _))| std::cmp::Reverse(*ram));
    for (group, (ram, processes)) in apps {
        let named = host.identify(&group, None);
        // A program's icon at the row's size: its pixels and how many show.
        let icon = match naming::exe_icon(&named.icon, 22) {
            Some((w, h, rgba)) => {
                let shown = rgba.chunks(4).filter(|p| p[3] > 0).count();
                format!("{} ({w}x{h}, {shown} px shown)", named.icon)
            }
            None => named.icon.clone(),
        };
        println!(
            "{:>8.1} MiB  {}{}  [{}]  icon {}\n            {}",
            ram as f64 / 1048576.0,
            named.name,
            named.detail.map(|d| format!(" {d}")).unwrap_or_default(),
            group.as_os_str().display(),
            icon,
            processes.join(", ")
        );
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("windows_apps runs on Windows only");
}
