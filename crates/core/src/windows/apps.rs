//! Which app each process belongs to, from the process table alone: Windows has no cgroups.
//! The first rule that matches a process gives its group:
//!
//! 1. a process the service manager runs services in: `svc:<service name>`, the first of its
//!    services by name;
//! 2. a process of a Store package: `pkg:<package family>`;
//! 3. else its parent's group, so a browser's renderers join the browser and a build started
//!    in an app's terminal counts under that app;
//! 4. else, where the parent is a shell (Explorer, the service host, the session starters), has
//!    exited (even if a handle still keeps it listed) or is the kernel, or where the parent
//!    is a command shell (cmd, PowerShell, a console host) and the process is a windowed
//!    program (Chrome or Notepad started from cmd, unlike a compiler), its own image:
//!    `exe:<lowercased image path>`, or the process's name where its path can't be read. That merges every such process of one program into
//!    one app (two Chrome windows, Chrome's re-parented children).
//!
//! The kernel's own entries (the idle process, System, Registry, Memory Compression, Secure
//! System) belong to no app.

use std::collections::HashMap;

use super::ntprocess::NtProcess;
use crate::model::GroupKey;

/// What the table doesn't say about a process.
#[derive(Debug, Clone, Default)]
pub struct Extra {
    /// The services running in it (their names).
    pub services: Vec<String>,
    /// Its Store package's family name.
    pub package: Option<String>,
    /// Its image's full path.
    pub path: Option<String>,
    /// Its image is a windowed program rather than a console one.
    pub windowed: bool,
}

/// Programs that start other programs for the user rather than as part of themselves: what
/// they start is an app of its own.
const SHELLS: [&str; 7] = [
    "explorer.exe",
    "svchost.exe",
    "services.exe",
    "wininit.exe",
    "winlogon.exe",
    "userinit.exe",
    "smss.exe",
];

/// Command shells: a windowed program they start is an app of its own, a console program (a
/// compiler, a script) part of the shell's.
const COMMAND_SHELLS: [&str; 7] = [
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "conhost.exe",
    "openconsole.exe",
    "windowsterminal.exe",
    "bash.exe",
];

/// System's PID.
const SYSTEM: u32 = 4;

/// What System starts that isn't a program.
const KERNEL: [&str; 3] = ["Registry", "Memory Compression", "Secure System"];

/// The group of every process in `table` but the kernel's, by PID.
pub fn group(table: &[NtProcess], extra: &HashMap<u32, Extra>) -> HashMap<u32, GroupKey> {
    let by_pid: HashMap<u32, &NtProcess> = table.iter().map(|p| (p.pid, p)).collect();
    let mut groups = HashMap::new();
    for p in table {
        resolve(p, &by_pid, extra, &mut groups);
    }
    groups
        .into_iter()
        .filter_map(|(pid, g)| Some((pid, g?)))
        .collect()
}

/// `p`'s group (None for the kernel's), memoised in `groups`.
fn resolve(
    p: &NtProcess,
    by_pid: &HashMap<u32, &NtProcess>,
    extra: &HashMap<u32, Extra>,
    groups: &mut HashMap<u32, Option<GroupKey>>,
) -> Option<GroupKey> {
    if let Some(g) = groups.get(&p.pid) {
        return g.clone();
    }
    // Marked first: a parent loop (possible with reused PIDs) ends here as the kernel's.
    groups.insert(p.pid, None);
    let none = Extra::default();
    let x = extra.get(&p.pid).unwrap_or(&none);
    let group = if kernel(p) {
        None
    } else if let Some(service) = x.services.iter().min() {
        Some(GroupKey::from(format!("svc:{service}")))
    } else if let Some(family) = &x.package {
        Some(GroupKey::from(format!("pkg:{family}")))
    } else {
        // A windowed program a command shell started, but not the shell's own console window.
        let own_app = x.windowed && !COMMAND_SHELLS.contains(&lower(&p.name).as_str());
        // A parent created after the child is another process under a reused PID.
        let parent = by_pid
            .get(&p.parent)
            .filter(|parent| {
                parent.pid != p.pid && parent.create_time <= p.create_time && !parent.exited
            })
            .filter(|parent| {
                let name = lower(&parent.name);
                !kernel(parent)
                    && !SHELLS.contains(&name.as_str())
                    && !(own_app && COMMAND_SHELLS.contains(&name.as_str()))
            });
        parent
            .and_then(|parent| resolve(parent, by_pid, extra, groups))
            .or_else(|| {
                let image = x.path.as_deref().unwrap_or(&p.name);
                Some(GroupKey::from(format!("exe:{}", lower(image))))
            })
    };
    groups.insert(p.pid, group.clone());
    group
}

/// The idle process, System, and what System starts that isn't a program. Not WSL's and
/// Hyper-V's `vmmem`, which System starts too but stand for a virtual machine's memory.
fn kernel(p: &NtProcess) -> bool {
    p.pid == 0 || p.pid == SYSTEM || (p.parent == SYSTEM && KERNEL.contains(&p.name.as_str()))
}

/// Whether a program file is windowed (the GUI subsystem), from its PE header's first bytes;
/// None for what isn't a PE image.
pub fn windowed(head: &[u8]) -> Option<bool> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(head.get(o..o + 2)?.try_into().ok()?));
    if head.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(head.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if head.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    // The optional header follows the 20-byte file header; its subsystem is at 68 in both
    // PE32 and PE32+.
    const GUI: u16 = 2;
    Some(u16_at(pe + 24 + 68)? == GUI)
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use std::collections::HashMap;

    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW,
        SC_ENUM_PROCESS_INFO, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_ACTIVE, SERVICE_WIN32,
    };

    /// A running service: its name, and the name the system shows.
    #[derive(Debug, Clone)]
    pub struct Service {
        pub name: String,
        pub display_name: String,
    }

    /// The running services of each process, by PID; empty where the service manager doesn't
    /// answer.
    pub fn services() -> HashMap<u32, Vec<Service>> {
        let mut by_pid: HashMap<u32, Vec<Service>> = HashMap::new();
        // SAFETY: the local service manager, for listing only; closed below.
        let scm = unsafe {
            OpenSCManagerW(
                std::ptr::null(),
                std::ptr::null(),
                SC_MANAGER_ENUMERATE_SERVICE,
            )
        };
        if scm.is_null() {
            return by_pid;
        }
        // 8-byte aligned for the entries; grown to what the call asks.
        let mut buf = vec![0u64; 16 * 1024];
        let mut resume = 0u32;
        loop {
            let (mut needed, mut count) = (0u32, 0u32);
            // SAFETY: the buffer holds the size given; the entries it gets point into it.
            let ok = unsafe {
                EnumServicesStatusExW(
                    scm,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_ACTIVE,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    &mut needed,
                    &mut count,
                    &mut resume,
                    std::ptr::null(),
                )
            };
            // SAFETY: `count` entries were written at the start of the buffer.
            let entries = unsafe {
                std::slice::from_raw_parts(
                    buf.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                    count as usize,
                )
            };
            for e in entries {
                by_pid
                    .entry(e.ServiceStatusProcess.dwProcessId)
                    .or_default()
                    .push(Service {
                        name: from_wide(e.lpServiceName),
                        display_name: from_wide(e.lpDisplayName),
                    });
            }
            // More than fits: ERROR_MORE_DATA, with `resume` where to go on.
            if ok != 0 || needed == 0 {
                break;
            }
            if count == 0 {
                buf.resize(buf.len().max(needed as usize / 8 + 1) * 2, 0);
            }
        }
        // SAFETY: opened above.
        unsafe { CloseServiceHandle(scm) };
        by_pid
    }

    fn from_wide(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: a NUL-terminated string the service manager wrote.
        let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32, name: &str, create_time: u64) -> NtProcess {
        NtProcess {
            pid,
            parent,
            session: 1,
            create_time,
            threads: 1,
            exited: false,
            name: name.into(),
            private_working_set: 0,
            working_set: 0,
            private_bytes: 0,
            cpu_time: 0,
            read_bytes: 0,
            write_bytes: 0,
            other_bytes: 0,
        }
    }

    fn path(p: &str) -> Extra {
        Extra {
            path: Some(p.into()),
            ..Extra::default()
        }
    }

    fn windowed(p: &str) -> Extra {
        Extra {
            windowed: true,
            ..path(p)
        }
    }

    #[test]
    fn tells_windowed_programs_from_console_ones() {
        let mut image = vec![0u8; 0x200];
        image[..2].copy_from_slice(b"MZ");
        image[0x3c] = 0x80;
        image[0x80..0x84].copy_from_slice(b"PE\0\0");
        image[0x80 + 24 + 68] = 2;
        assert_eq!(super::windowed(&image), Some(true));
        image[0x80 + 24 + 68] = 3;
        assert_eq!(super::windowed(&image), Some(false));
        assert_eq!(super::windowed(b"#!/bin/sh"), None);
        assert_eq!(super::windowed(&image[..0x90]), None);
    }

    #[test]
    fn groups_services_packages_and_process_trees() {
        let table = [
            process(0, 0, "", 0),
            process(4, 0, "System", 1),
            process(100, 4, "Registry", 2),
            process(104, 4, "smss.exe", 2),
            process(600, 500, "wininit.exe", 3),
            process(700, 600, "services.exe", 4),
            process(800, 700, "svchost.exe", 5),
            process(810, 700, "svchost.exe", 5),
            process(820, 700, "MsMpEng.exe", 5),
            process(830, 820, "MpCmdRun.exe", 6),
            process(900, 9999, "explorer.exe", 7),
            // VS Code from the Start menu; its terminal runs a build.
            process(1000, 900, "Code.exe", 10),
            process(1001, 1000, "Code.exe", 11),
            process(1002, 1000, "pwsh.exe", 12),
            process(1003, 1002, "cargo.exe", 13),
            process(1004, 1003, "rustc.exe", 14),
            // Chrome, and a renderer whose parent exited, then a PID reused by a later process.
            process(2000, 900, "chrome.exe", 20),
            process(2001, 2000, "chrome.exe", 21),
            process(2002, 3333, "chrome.exe", 22),
            process(2003, 4444, "notepad.exe", 23),
            process(4444, 900, "chrome.exe", 30),
            // Teams, a Store app, and its WebView2.
            process(3000, 810, "ms-teams.exe", 30),
            process(3001, 3000, "msedgewebview2.exe", 31),
            // WSL's memory, which System starts.
            process(5000, 4, "vmmemWSL", 40),
            // Chrome and a build from cmd: Chrome is its own app, the build cmd's.
            process(6000, 900, "cmd.exe", 50),
            process(6001, 6000, "chrome.exe", 51),
            process(6002, 6000, "cargo.exe", 52),
            process(6004, 6000, "conhost.exe", 54),
            // Chrome from VS Code's terminal.
            process(6003, 1002, "chrome.exe", 53),
        ];
        let mut extra = HashMap::new();
        extra.insert(
            800,
            Extra {
                services: vec!["wuauserv".into(), "BITS".into()],
                ..path(r"C:\Windows\System32\svchost.exe")
            },
        );
        extra.insert(
            810,
            Extra {
                services: vec!["DcomLaunch".into()],
                ..path(r"C:\Windows\System32\svchost.exe")
            },
        );
        extra.insert(
            820,
            Extra {
                services: vec!["WinDefend".into()],
                ..Extra::default()
            },
        );
        extra.insert(
            1000,
            path(r"C:\Users\Seb\AppData\Local\Programs\Code\Code.exe"),
        );
        extra.insert(
            1001,
            path(r"C:\Users\Seb\AppData\Local\Programs\Code\Code.exe"),
        );
        for pid in [2000, 2001, 2002, 4444, 6001, 6003] {
            extra.insert(pid, windowed(r"C:\Program Files\Google\Chrome\chrome.exe"));
        }
        extra.insert(6000, path(r"C:\Windows\System32\cmd.exe"));
        extra.insert(6004, windowed(r"C:\Windows\System32\conhost.exe"));
        extra.insert(
            3000,
            Extra {
                package: Some("MSTeams_8wekyb3d8bbwe".into()),
                ..Extra::default()
            },
        );

        let groups = group(&table, &extra);
        let of = |pid| groups.get(&pid).map(|g| g.as_os_str().to_str().unwrap());

        for pid in [0, 4, 100] {
            assert_eq!(of(pid), None, "{pid}");
        }
        assert_eq!(of(104), Some("exe:smss.exe"));
        assert_eq!(of(800), Some("svc:BITS"));
        assert_eq!(of(810), Some("svc:DcomLaunch"));
        assert_eq!(of(830), Some("svc:WinDefend"));
        assert_eq!(of(900), Some("exe:explorer.exe"));
        let code = r"exe:c:\users\seb\appdata\local\programs\code\code.exe";
        for pid in [1000, 1001, 1002, 1003, 1004] {
            assert_eq!(of(pid), Some(code), "{pid}");
        }
        let chrome = r"exe:c:\program files\google\chrome\chrome.exe";
        for pid in [2000, 2001, 2002, 4444, 6001, 6003] {
            assert_eq!(of(pid), Some(chrome), "{pid}");
        }
        assert_eq!(of(2003), Some("exe:notepad.exe"));
        assert_eq!(of(5000), Some("exe:vmmemwsl"));
        let cmd = r"exe:c:\windows\system32\cmd.exe";
        for pid in [6000, 6002, 6004] {
            assert_eq!(of(pid), Some(cmd), "{pid}");
        }
        assert_eq!(of(3000), Some("pkg:MSTeams_8wekyb3d8bbwe"));
        assert_eq!(of(3001), Some("pkg:MSTeams_8wekyb3d8bbwe"));
    }

    #[test]
    fn an_exited_parent_still_listed_is_none() {
        // A launcher a build started, gone after starting its app, which a handle someone
        // still holds keeps in the table; and a live parent without threads.
        let mut launcher = process(11, 10, "launcher.exe", 6);
        launcher.threads = 0;
        launcher.exited = true;
        let mut live = process(20, 1, "host.exe", 8);
        live.threads = 0;
        let table = [
            process(10, 1, "cargo.exe", 5),
            launcher,
            process(12, 11, "app.exe", 7),
            live,
            process(21, 20, "child.exe", 9),
        ];
        let groups = group(&table, &HashMap::new());
        let of = |pid| groups[&pid].as_os_str().to_str().unwrap();
        assert_eq!(of(11), "exe:cargo.exe");
        assert_eq!(of(12), "exe:app.exe");
        assert_eq!(of(21), "exe:host.exe");
    }

    #[test]
    fn a_parent_loop_ends() {
        let table = [process(10, 11, "a.exe", 5), process(11, 10, "b.exe", 5)];
        let groups = group(&table, &HashMap::new());
        assert_eq!(groups.len(), 2);
    }
}
