//! A fixed reading with the approved mockup's numbers (this PC, 2026-11-15), shown until the
//! window reads `sebwatch-core`.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::model::{App, Closed, DiskRate, Exited, Igpu, Part, Snapshot, Unreadable};
use sebwatch_core::model::Capabilities;

const K: f64 = 1024.0;
const M: f64 = K * K;
const G: f64 = M * K;

fn b(n: f64, unit: f64) -> u64 {
    (n * unit) as u64
}

#[allow(clippy::too_many_arguments)]
fn app(
    name: &str,
    detail: &str,
    icon: &str,
    ram: u64,
    swap: u64,
    cache: u64,
    cpu: f32,
    disk: u64,
) -> App {
    App {
        key: name.into(),
        name: name.into(),
        detail: detail.into(),
        icon: icon.into(),
        groups: Vec::new(),
        group_keys: vec![unit(&format!("app-{}.scope", name.replace(' ', "-")))],
        pids: Vec::new(),
        ram,
        zswap: None,
        swap,
        file_cache: cache,
        cpu,
        disk_per_s: Some(disk),
        net_per_s: Some((0, 0)),
        gpu_percent: None,
        igpu_percent: None,
        igpu_unreadable: false,
        igpu_memory: None,
        vram: None,
        parts: Vec::new(),
        unattributed_ram: 0,
        unattributed_swap: 0,
        over_charge: 0,
        unreadable: Vec::new(),
    }
}

/// A unit of this user's systemd, as End and Kill find it.
fn unit(leaf: &str) -> sebwatch_core::model::GroupKey {
    // This user's, so End and Kill on Linux take the sample's units for theirs; any number
    // elsewhere, as nothing there reads it.
    #[cfg(target_os = "linux")]
    let uid = crate::ending::System::new().uid;
    #[cfg(not(target_os = "linux"))]
    let uid = 1000;
    format!("user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{leaf}").into()
}

fn part(
    name: &str,
    pid: u32,
    about: crate::model::ProcessAbout,
    ram: u64,
    swap: u64,
    cpu: f32,
) -> Part {
    Part {
        group: None,
        name: name.into(),
        detail: pid.to_string(),
        start: 0,
        about,
        ram: Some(ram),
        swap: Some(swap),
        cpu,
        // Known per group only, as in `live`.
        disk_per_s: None,
        net_per_s: Some((0, 0)),
    }
}

fn about(owner: Option<&str>, started: &str, args: &str) -> crate::model::ProcessAbout {
    crate::model::ProcessAbout {
        owner: owner.map(Into::into),
        started: Some(started.into()),
        args: Some(args.into()),
    }
}

/// The fixture's clock: every sample is taken at this one instant, so a tile's graph holds only
/// the readings a test gives it (`minute`), however slowly the test runs (#135).
pub fn clock() -> Instant {
    static AT: LazyLock<Instant> = LazyLock::new(Instant::now);
    *AT
}

pub fn snapshot() -> Snapshot {
    let mut apps = vec![
        app(
            "Claude agents",
            "17 agents",
            "utilities-terminal",
            b(3.3, G),
            b(1.8, G),
            b(308.0, M),
            1.12,
            b(41.0, K),
        ),
        App {
            zswap: Some(b(461.0, M)),
            net_per_s: Some((b(1.2, M), b(45.0, K))),
            parts: vec![
                Part {
                    net_per_s: Some((b(1.1, M), b(40.0, K))),
                    ..part(
                        "qemu-system-x86_64",
                        4130176,
                        about(
                            None,
                            "09:12",
                            "~/Android/Sdk/emulator/qemu/linux-x86_64/qemu-system-x86_64 \
                     -netdelay none -netspeed full -avd guide35 -no-snapshot-load",
                        ),
                        b(1.5, G),
                        b(2.6, G),
                        0.85,
                    )
                },
                Part {
                    net_per_s: Some((b(12.0, K), b(3.0, K))),
                    ..part(
                        "netsimd",
                        4130291,
                        about(
                            None,
                            "09:12",
                            "~/Android/Sdk/emulator/netsimd -s {\"name\":\"guide35\"}",
                        ),
                        b(5.8, M),
                        b(4.2, M),
                        0.01,
                    )
                },
                part(
                    "crashpad_handler",
                    4130195,
                    about(
                        None,
                        "09:12",
                        "~/Android/Sdk/emulator/crashpad_handler \
                     --no-rate-limit --database=/tmp/emu-crash-35.2.10.db",
                    ),
                    b(102.0, K),
                    b(307.0, K),
                    0.0,
                ),
                // Runs as another user: its memory can't be read.
                Part {
                    ram: None,
                    swap: None,
                    ..part(
                        "adb",
                        4130302,
                        about(
                            Some("shell"),
                            "Nov 29 18:40",
                            "adb -L tcp:5037 fork-server server --reply-fd 4",
                        ),
                        0,
                        0,
                        0.0,
                    )
                },
            ],
            unattributed_ram: b(1.2, G),
            unattributed_swap: b(296.0, M),
            groups: vec!["emulator-guide35.service".into()],
            group_keys: vec![unit("emulator-guide35.service")],
            pids: vec![4130176, 4130195, 4130291, 4130302],
            unreadable: vec![Unreadable {
                name: "adb".into(),
                pid: 4130302,
                denied: true,
            }],
            ..app(
                "Android emulator",
                "· guide35",
                // As core names it: no desktop file, so the service icon.
                sebwatch_core::model::SERVICE_ICON,
                b(2.7, G),
                b(2.9, G),
                b(26.0, M),
                0.86,
                b(1.9, M),
            )
        },
        App {
            gpu_percent: Some(2.0),
            igpu_percent: Some(4.0),
            igpu_memory: Some(b(450.0, M)),
            vram: Some(b(118.0, M)),
            ..app(
                "Zen Browser",
                "",
                "app.zen_browser.zen",
                b(1.5, G),
                b(1.5, G),
                b(183.0, M),
                0.12,
                b(3.5, M),
            )
        },
        App {
            gpu_percent: Some(1.0),
            igpu_percent: Some(1.0),
            igpu_memory: Some(b(150.0, M)),
            vram: Some(b(64.0, M)),
            ..app(
                "T3 Code",
                "2 groups",
                "/home/s_sebb/.local/share/icons/com.t3tools.T3Code.desktop.png",
                b(1.3, G),
                b(654.0, M),
                b(544.0, M),
                0.20,
                b(3.5, M),
            )
        },
        App {
            igpu_percent: Some(0.0),
            igpu_memory: Some(b(40.0, M)),
            ..app(
                "Steam",
                "",
                "steam",
                b(441.0, M),
                b(1.6, G),
                b(74.0, M),
                0.24,
                0,
            )
        },
        app(
            "OpenCode agents",
            "",
            "utilities-terminal",
            b(410.0, M),
            b(249.0, M),
            b(80.0, M),
            0.01,
            0,
        ),
        App {
            igpu_percent: Some(3.0),
            igpu_memory: Some(b(240.0, M)),
            ..app(
                "Plasma Workspace",
                "",
                "plasmashell",
                b(293.0, M),
                b(379.0, M),
                b(6.0, M),
                0.0,
                0,
            )
        },
        App {
            igpu_percent: Some(1.0),
            igpu_memory: Some(b(96.0, M)),
            ..app(
                "WeChat",
                "",
                "/opt/wechat/icons/wechat.png",
                b(212.0, M),
                b(1.4, G),
                b(58.0, M),
                0.0,
                0,
            )
        },
        app(
            "Discord",
            "",
            "discord",
            b(190.0, M),
            b(642.0, M),
            b(68.0, M),
            0.0,
            b(10.0, K),
        ),
        app(
            "Zscaler",
            "",
            "/opt/zscaler/Images/ZscalerAppTop.png",
            b(161.0, M),
            b(126.0, M),
            b(11.0, M),
            0.02,
            0,
        ),
        App {
            gpu_percent: Some(1.0),
            // KWin's own GPU clients can't be read (`linux/drm.rs`).
            igpu_unreadable: true,
            vram: Some(b(11.0, M)),
            ..app(
                "KWin",
                "",
                "kwin",
                b(127.0, M),
                b(301.0, M),
                b(11.0, M),
                0.03,
                0,
            )
        },
        // The rest, under "7 more apps": 702 MB as in the mockup.
        app(
            "Dolphin",
            "",
            "system-file-manager",
            b(120.0, M),
            b(1.1, G),
            b(20.0, M),
            0.0,
            0,
        ),
        app(
            "Konsole",
            "",
            "utilities-terminal",
            b(110.0, M),
            b(0.9, G),
            b(12.0, M),
            0.0,
            0,
        ),
        app(
            "PipeWire",
            "",
            "audio-card",
            b(100.0, M),
            b(0.6, G),
            b(2.0, M),
            0.01,
            0,
        ),
        app(
            "Akonadi",
            "",
            "akonadi",
            b(98.0, M),
            b(0.5, G),
            b(9.0, M),
            0.0,
            0,
        ),
        app("Kate", "", "kate", b(95.0, M), b(0.3, G), b(4.0, M), 0.0, 0),
        app(
            "Spectacle",
            "",
            "spectacle",
            b(90.0, M),
            b(0.4, G),
            b(9.0, M),
            0.0,
            0,
        ),
        app(
            "Baloo",
            "",
            "baloo",
            b(89.0, M),
            b(0.25, G),
            b(30.0, M),
            0.0,
            0,
        ),
    ];
    // Kernel caches of file names and details: 244 MB of the apps', each by its share of RAM,
    // and 136 MB of the closed apps', count as file cache (#100).
    let (apps_caches, closed_caches) = (b(244.0, M), b(136.0, M));
    let before: u64 = apps.iter().map(|a| a.ram).sum();
    for app in &mut apps {
        let caches = (apps_caches as f64 * app.ram as f64 / before as f64) as u64;
        app.ram -= caches;
        app.file_cache += caches;
    }
    apps.sort_by_key(|a| std::cmp::Reverse(a.ram));
    // Received and sent per second, as in the approved mockup (#70).
    for (name, down, up) in [
        ("Claude agents", b(38.0, K), b(9.0, K)),
        ("Zen Browser", b(2.4, M), b(61.0, K)),
        ("T3 Code", b(4.1, K), b(2.0, K)),
        ("Discord", b(5.8, K), b(1.4, K)),
    ] {
        if let Some(app) = apps.iter_mut().find(|a| a.name == name) {
            app.net_per_s = Some((down, up));
        }
    }

    let ram_total = b(15.3, G);
    let (zswap_pool, free) = (b(50.0, M), b(868.0, M));
    let file_cache = b(2.1, G) + apps_caches + closed_caches;
    let apps_ram: u64 = apps.iter().map(|a| a.ram).sum();
    let closed = closed();
    Snapshot {
        taken: clock(),
        ram_total,
        swap: Some((
            b(32.0, G),
            apps.iter().map(|a| a.swap).sum::<u64>() + closed.swap,
        )),
        capabilities: Capabilities {
            splits_by_app: true,
            app_swap_and_cache: true,
            app_cpu: true,
            app_disk: true,
            processes: true,
        },
        commit: None,
        zswap_pool,
        file_cache,
        kernel_caches: apps_caches + closed_caches,
        // The remainder of total RAM.
        kernel: ram_total - apps_ram - closed.ram - zswap_pool - file_cache - free,
        kernel_parts: Vec::new(),
        free,
        apps,
        closed,
        cpu_used: Some(2.6),
        cpu_cores: 16,
        nvidia_name: Some("NVIDIA GeForce RTX 4060 Laptop GPU".into()),
        nvidia_percent: Some(0.0),
        igpu: Some(Igpu {
            vendor: "Intel".into(),
            name: Some("Intel Iris Xe Graphics".into()),
            percent: 14.0,
            whole_device: true,
            vram: false,
            memory_used: None,
            memory_total: Some(ram_total / 2),
        }),
        vram: Some((b(0.3, G), b(8.0, G))),
        gpu_asleep: false,
        nvidia_unavailable: false,
        disk_per_s: Some(b(9.0, M)),
        disks: vec![
            DiskRate {
                id: "nvme0n1".into(),
                label: "/".into(),
                bytes_per_s: b(7.6, M),
            },
            DiskRate {
                id: "nvme1n1".into(),
                label: "Storage".into(),
                bytes_per_s: b(1.4, M),
            },
        ],
        sys_net_per_s: Some((b(12.4, M), b(1.8, M))),
        net: Some("0.3.0".into()),
        pressure: Some(0.0),
        zswap: Some(sebwatch_core::model::Zswap {
            stored: b(6.1, G),
            pool: b(1.9, G),
        }),
        unsplit: false,
    }
}

/// Three apps that exited, as in the approved mockups (`closed-light.png`, #100).
fn closed() -> Closed {
    let exited: Vec<Exited> = [
        ("Okular", 140.0, 12.0, 279.0),
        ("Firefox", 98.0, 9.0, 201.0),
        ("dnf makecache", 38.0, 0.0, 54.0),
    ]
    .into_iter()
    .map(|(name, ram, swap, cache)| Exited {
        name: name.into(),
        ram: b(ram, M),
        swap: b(swap, M),
        file_cache: b(cache, M),
    })
    .collect();
    Closed {
        ram: exited.iter().map(|e| e.ram).sum(),
        shmem: b(96.0, M),
        kernel: b(168.0, M),
        zswap: 0,
        swap: exited.iter().map(|e| e.swap).sum(),
        file_cache: exited.iter().map(|e| e.file_cache).sum(),
        exited,
    }
}

/// The same reading with the NVIDIA GPU asleep, as `live.rs` gives it: the busy figure 0%, and
/// no VRAM or per-app NVIDIA figures, as reading them would wake it.
pub fn asleep() -> Snapshot {
    let mut s = snapshot();
    s.nvidia_percent = Some(0.0);
    s.vram = None;
    s.gpu_asleep = true;
    for app in &mut s.apps {
        app.gpu_percent = None;
        app.vram = None;
    }
    s
}

/// The same reading with the NVIDIA driver not answering and no `io.stat` (the io controller
/// off): GPU, VRAM and disk figures unavailable.
pub fn unavailable() -> Snapshot {
    let mut s = snapshot();
    s.nvidia_percent = None;
    s.vram = None;
    s.nvidia_unavailable = true;
    s.disk_per_s = None;
    s.disks.clear();
    s.sys_net_per_s = None;
    for app in &mut s.apps {
        app.gpu_percent = None;
        app.vram = None;
        app.disk_per_s = None;
    }
    s
}

/// The same machine without cgroup v2 memory accounting or a systemd user session: totals only.
pub fn unsplit() -> Snapshot {
    let s = snapshot();
    let used: u64 = s.ram_total - s.free - s.file_cache - s.zswap_pool;
    Snapshot {
        kernel: used,
        apps: Vec::new(),
        closed: Default::default(),
        unsplit: true,
        capabilities: Capabilities {
            splits_by_app: false,
            ..s.capabilities
        },
        ..s
    }
}

/// The same machine as Windows reads it: no swap, file cache or disk by app, no closed apps or
/// pressure, the page file's use and the commit charge, the kernel's pools named. Every process
/// is read and an app's RAM is its processes' sum.
pub fn windows() -> Snapshot {
    let mut s = snapshot();
    for app in &mut s.apps {
        app.swap = 0;
        app.file_cache = 0;
        app.zswap = None;
        app.disk_per_s = None;
        app.parts.retain(|p| p.ram.is_some());
        for part in &mut app.parts {
            part.swap = None;
            part.disk_per_s = None;
        }
        if !app.parts.is_empty() {
            app.ram = app.parts.iter().filter_map(|p| p.ram).sum();
        }
        app.unattributed_ram = 0;
        app.unattributed_swap = 0;
        app.over_charge = 0;
        app.unreadable.clear();
    }
    let apps_ram: u64 = s.apps.iter().map(|a| a.ram).sum();
    Snapshot {
        kernel: s.ram_total - apps_ram - s.zswap_pool - s.file_cache - s.free,
        kernel_parts: vec![
            ("Nonpaged pool", b(880.0, M)),
            ("Paged pool", b(604.0, M)),
            ("Modified pages", 0),
        ],
        closed: Default::default(),
        swap: Some((b(9.5, G), b(3.4, G))),
        capabilities: Capabilities {
            app_swap_and_cache: false,
            app_disk: false,
            ..s.capabilities
        },
        commit: Some((b(18.2, G), b(25.2, G))),
        disks: vec![
            DiskRate {
                id: "0 C:".into(),
                label: "C:".into(),
                bytes_per_s: b(7.6, M),
            },
            DiskRate {
                id: "1 D:".into(),
                label: "D:".into(),
                bytes_per_s: b(1.4, M),
            },
        ],
        pressure: None,
        zswap: None,
        ..s
    }
}

/// A minute of readings at 2 s ending in `last`: CPU with a short burst, the GPU near idle,
/// multi-disk throughput with spikes, and network download/upload waves.
pub fn minute(last: fn() -> Snapshot, start: Instant) -> Vec<Snapshot> {
    let wave = |base: f32, swing: f32, seed: f32, i: usize| {
        let t = i as f32 + seed;
        (base + swing * ((t * 0.7).sin() * 0.6 + (t * 2.3).sin() * 0.4)).max(0.0)
    };
    (0..30)
        .map(|i| {
            let mut s = last();
            s.taken = start + Duration::from_secs(2 * i as u64);
            if i < 29 {
                let cpu = match i {
                    21 => 48.0,
                    22 => 37.0,
                    _ => wave(15.0, 6.0, 0.0, i),
                };
                s.cpu_used = Some(cpu / 100.0 * s.cpu_cores as f32);
                if let Some(igpu) = &mut s.igpu {
                    igpu.percent = wave(12.0, 6.0, 5.0, i);
                }
                if !s.gpu_asleep {
                    s.nvidia_percent = s.nvidia_percent.map(|_| wave(2.0, 2.0, 3.0, i));
                }
                let disk0 = match i {
                    8 => 12.0,
                    _ => wave(3.0, 2.5, 1.0, i),
                };
                let disk1 = match i {
                    16 => 6.0,
                    _ => wave(1.0, 1.0, 4.0, i),
                };
                s.disk_per_s = Some(b((disk0 + disk1) as f64, M));
                if let Some(d0) = s.disks.get_mut(0) {
                    d0.bytes_per_s = b(disk0 as f64, M);
                }
                if let Some(d1) = s.disks.get_mut(1) {
                    d1.bytes_per_s = b(disk1 as f64, M);
                }
                if s.sys_net_per_s.is_some() {
                    let down = match i {
                        12 => 24.0,
                        13 => 19.0,
                        _ => wave(9.0, 5.0, 2.0, i),
                    };
                    let up = wave(1.8, 1.2, 7.0, i);
                    s.sys_net_per_s = Some((b(down as f64, M), b(up as f64, M)));
                }
            }
            s
        })
        .collect()
}
