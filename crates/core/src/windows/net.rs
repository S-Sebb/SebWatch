//! The Windows side of the privileged ETW helper (`crates/net`): reads per-PID disk and
//! non-loopback network counters over `\\.\pipe\sebwatch-net`, maps them onto Windows
//! [`GroupKey`]s, and maintains monotonic per-group accumulators across process exits, PID reuse
//! and helper restarts.

use std::collections::{HashMap, HashSet};
use std::io;

use super::ntprocess::NtProcess;
use crate::model::GroupKey;
use crate::net::{Bytes, Counters};

/// The named pipe the Windows ETW helper serves counters on.
pub const PIPE: &str = r"\\.\pipe\sebwatch-net";

/// The Windows Service name the helper registers under (`StartServiceCtrlDispatcherW`).
/// The MSI installer (#122) registers `sebwatch-net.exe` under this service name.
pub const SERVICE_NAME: &str = "SebWatchHelper";

/// Aggregates per-PID ETW helper counters into Windows [`GroupKey`]s and tracks helper
/// availability for [`crate::model::Capabilities::app_disk`] and [`crate::host::Host::net`].
#[derive(Default)]
pub struct EtwTracker {
    /// True while the last helper read succeeded (`Capabilities::app_disk`).
    available: bool,
    /// Last helper `generation` observed; a change establishes a fresh baseline.
    generation: Option<u64>,
    /// Next non-zero `u64` id for [`crate::host::Host::net_id`].
    next_id: u64,
    /// Stable `net_id` per currently live group.
    group_ids: HashMap<GroupKey, u64>,
    /// Last raw helper net counters per live process `(pid, create_time)`.
    seen_net: HashMap<(u32, u64), Bytes>,
    /// Last raw helper disk counters per live process `(pid, create_time)`.
    seen_disk: HashMap<(u32, u64), Bytes>,
    /// Monotonic cumulative net counters per live group (never drops when a child exits).
    group_net: HashMap<GroupKey, Bytes>,
    /// Monotonic cumulative disk counters per live group (never drops on child exit or helper
    /// restart).
    group_disk: HashMap<GroupKey, Bytes>,
    /// Output generation emitted in [`Counters::generation`]; increments on every helper restart
    /// or reconnect so callers treat that answer as a new baseline.
    out_generation: u64,
    /// Last projected [`Counters`] ready for [`crate::host::Host::net`], or the last error.
    last_net: Option<Counters>,
}

impl EtwTracker {
    /// Whether the helper answered the last reading (`Capabilities::app_disk`).
    pub fn available(&self) -> bool {
        self.available
    }

    /// The `u64` group id `Counters::groups` and `Counters::processes` know `group` by.
    pub fn net_id(&self, group: &GroupKey) -> Option<u64> {
        self.available
            .then(|| self.group_ids.get(group).copied())
            .flatten()
    }

    /// The group's cumulative disk `(read, write)` bytes when the helper is running, `None`
    /// otherwise.
    pub fn disk(&self, group: &GroupKey) -> Option<Bytes> {
        self.available
            .then(|| self.group_disk.get(group).copied())
            .flatten()
    }

    /// The projected network (and per-process disk) counters from the last reading, or an error
    /// when the helper isn't running.
    pub fn net(&self) -> io::Result<Counters> {
        self.last_net.clone().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "Windows ETW helper is not running",
            )
        })
    }

    /// Applies one helper reading against the current process `table` and `groups`.
    pub fn update(
        &mut self,
        reading: io::Result<Counters>,
        table: &[NtProcess],
        groups: &HashMap<u32, GroupKey>,
    ) {
        let Ok(raw) = reading else {
            self.clear();
            return;
        };

        let restarted = !self.available || self.generation != raw.generation;
        self.available = true;
        self.generation = raw.generation;
        if restarted {
            self.out_generation = self.out_generation.wrapping_add(1).max(1);
            self.seen_net.clear();
            self.seen_disk.clear();
            self.group_net.clear();
        }

        let mut next_seen_net = HashMap::with_capacity(table.len());
        let mut next_seen_disk = HashMap::with_capacity(table.len());
        let mut live_groups: HashSet<GroupKey> = HashSet::new();
        let mut out_processes: HashMap<(u64, u32), Bytes> = HashMap::new();
        let mut out_disk: HashMap<u32, Bytes> = HashMap::new();

        for p in table {
            let key = (p.pid, p.create_time);
            let cur_net = raw_net_for_pid(&raw, p.pid);
            let cur_disk = raw_disk_for_pid(&raw, p.pid);

            if let Some(group) = groups.get(&p.pid) {
                live_groups.insert(group.clone());
                let group_id = self.ensure_group_id(group);
                // Ensure every live group has an entry so idle apps show "0" rather than "n/a".
                let g_net = self.group_net.entry(group.clone()).or_default();
                let g_disk = self.group_disk.entry(group.clone()).or_default();

                if !restarted {
                    let prev_net = self.seen_net.get(&key).copied().unwrap_or_default();
                    g_net.0 = g_net.0.saturating_add(cur_net.0.saturating_sub(prev_net.0));
                    g_net.1 = g_net.1.saturating_add(cur_net.1.saturating_sub(prev_net.1));

                    let prev_disk = self.seen_disk.get(&key).copied().unwrap_or_default();
                    g_disk.0 = g_disk
                        .0
                        .saturating_add(cur_disk.0.saturating_sub(prev_disk.0));
                    g_disk.1 = g_disk
                        .1
                        .saturating_add(cur_disk.1.saturating_sub(prev_disk.1));
                }

                if cur_net != (0, 0) {
                    out_processes.insert((group_id, p.pid), cur_net);
                }
                if cur_disk != (0, 0) {
                    out_disk.insert(p.pid, cur_disk);
                }
            }

            next_seen_net.insert(key, cur_net);
            next_seen_disk.insert(key, cur_disk);
        }

        self.seen_net = next_seen_net;
        self.seen_disk = next_seen_disk;
        self.group_ids.retain(|g, _| live_groups.contains(g));
        self.group_net.retain(|g, _| live_groups.contains(g));
        self.group_disk.retain(|g, _| live_groups.contains(g));

        let out_groups: HashMap<u64, Bytes> = self
            .group_ids
            .iter()
            .filter_map(|(g, &id)| Some((id, *self.group_net.get(g)?)))
            .collect();

        self.last_net = Some(Counters {
            version: raw.version,
            generation: Some(self.out_generation),
            groups: out_groups,
            processes: out_processes,
            disk: Some(out_disk),
        });
    }

    fn ensure_group_id(&mut self, group: &GroupKey) -> u64 {
        if let Some(&id) = self.group_ids.get(group) {
            return id;
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.group_ids.insert(group.clone(), id);
        id
    }

    fn clear(&mut self) {
        self.available = false;
        self.generation = None;
        self.group_ids.clear();
        self.seen_net.clear();
        self.seen_disk.clear();
        self.group_net.clear();
        self.group_disk.clear();
        self.last_net = None;
    }
}

fn raw_net_for_pid(raw: &Counters, pid: u32) -> Bytes {
    raw.processes.get(&(0, pid)).copied().unwrap_or_default()
}

fn raw_disk_for_pid(raw: &Counters, pid: u32) -> Bytes {
    raw.disk
        .as_ref()
        .and_then(|d| d.get(&pid).copied())
        .unwrap_or_default()
}

#[cfg(windows)]
pub use native::read;

#[cfg(windows)]
mod native {
    use std::io;
    use std::ptr;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_BUSY,
        GENERIC_READ, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, SECURITY_ANONYMOUS,
        SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    use crate::net::Counters;

    /// Total time allowed to connect and read one snapshot from the helper.
    const TIMEOUT: Duration = Duration::from_secs(1);
    /// Sanity cap on a single helper snapshot (16 MiB).
    const MAX_REPLY: usize = 16 << 20;

    /// Reads one snapshot of counters from the Windows ETW helper at `pipe`.
    pub fn read(pipe: &str) -> io::Result<Counters> {
        let deadline = Instant::now() + TIMEOUT;
        let handle = open_pipe(pipe, deadline)?;
        let bytes = read_all(handle.0, deadline)?;
        let text =
            String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Counters::parse_complete(&text)
    }

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: valid handle owned by this wrapper.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn open_pipe(pipe: &str, deadline: Instant) -> io::Result<OwnedHandle> {
        let wide: Vec<u16> = pipe.encode_utf16().chain([0]).collect();
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS;
        loop {
            // SAFETY: null-terminated pipe path, read-only open with anonymous SQOS (no token
            // impersonation exposed to the server).
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    flags,
                    ptr::null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE {
                return Ok(OwnedHandle(h));
            }
            // SAFETY: reading thread-local error immediately after failure.
            let err = unsafe { GetLastError() };
            if err != ERROR_PIPE_BUSY {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for helper pipe",
                ));
            };
            let wait_ms = remaining.as_millis().clamp(1, 1_000) as u32;
            // SAFETY: null-terminated pipe path.
            if unsafe { WaitNamedPipeW(wide.as_ptr(), wait_ms) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }

    fn read_all(pipe: HANDLE, deadline: Instant) -> io::Result<Vec<u8>> {
        // SAFETY: manual-reset unnamed event.
        let ev = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if ev.is_null() {
            return Err(io::Error::last_os_error());
        }
        let event = OwnedHandle(ev);

        let mut out = Vec::with_capacity(8192);
        let mut chunk = [0u8; 16_384];
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out reading helper reply",
                ));
            };
            let timeout_ms = remaining.as_millis().clamp(1, 1_000) as u32;
            // SAFETY: valid event handle.
            unsafe {
                ResetEvent(event.0);
            }
            let mut overlapped = OVERLAPPED {
                hEvent: event.0,
                ..Default::default()
            };
            let mut got = 0u32;
            // SAFETY: `pipe` was opened with `FILE_FLAG_OVERLAPPED`, `chunk` and `overlapped`
            // live until completion or cancellation below.
            let ok = unsafe {
                ReadFile(
                    pipe,
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    &mut got,
                    &mut overlapped,
                )
            };
            if ok == 0 {
                // SAFETY: thread-local error immediately after ReadFile.
                let err = unsafe { GetLastError() };
                match err {
                    ERROR_BROKEN_PIPE => break,
                    ERROR_MORE_DATA => {}
                    ERROR_IO_PENDING => {
                        // SAFETY: valid event handle.
                        let wait = unsafe { WaitForSingleObject(event.0, timeout_ms) };
                        if wait != WAIT_OBJECT_0 {
                            let mut ignored = 0u32;
                            // SAFETY: cancel and wait so kernel is done with `chunk`/`overlapped`.
                            unsafe {
                                CancelIoEx(pipe, &overlapped);
                                GetOverlappedResult(pipe, &overlapped, &mut ignored, 1);
                            }
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "timed out reading helper reply",
                            ));
                        }
                        // SAFETY: overlapped read signalled completion.
                        if unsafe { GetOverlappedResult(pipe, &overlapped, &mut got, 1) } == 0 {
                            // SAFETY: thread-local error after GetOverlappedResult.
                            let err = unsafe { GetLastError() };
                            if err == ERROR_BROKEN_PIPE {
                                break;
                            }
                            if err != ERROR_MORE_DATA {
                                return Err(io::Error::from_raw_os_error(err as i32));
                            }
                        }
                    }
                    _ => return Err(io::Error::from_raw_os_error(err as i32)),
                }
            }
            if got == 0 {
                break;
            }
            if out.len() + got as usize > MAX_REPLY {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "helper reply exceeded limit",
                ));
            }
            out.extend_from_slice(&chunk[..got as usize]);
            if out.ends_with(b"\nend\n") || out.ends_with(b"\r\nend\r\n") {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::accounting;
    use crate::model::{CpuIo, CpuIoSample};
    use crate::net;

    fn proc_entry(pid: u32, start: u64) -> NtProcess {
        NtProcess {
            pid,
            parent: 1,
            session: 1,
            create_time: start,
            threads: 1,
            exited: false,
            name: format!("p{pid}.exe"),
            private_working_set: 0,
            working_set: 0,
            private_bytes: 0,
            cpu_time: 0,
            read_bytes: 0,
            write_bytes: 0,
            other_bytes: 0,
        }
    }

    fn helper_reply(
        generation: u64,
        net_pids: &[(u32, Bytes)],
        disk_pids: &[(u32, Bytes)],
    ) -> Counters {
        Counters {
            version: "0.3.0".into(),
            generation: Some(generation),
            groups: HashMap::new(),
            processes: net_pids.iter().map(|&(pid, b)| ((0, pid), b)).collect(),
            disk: Some(disk_pids.iter().copied().collect()),
        }
    }

    #[test]
    fn aggregates_pids_into_groups_and_survives_child_exit_and_pid_reuse() {
        let app = GroupKey::from("exe:app.exe");
        let idle = GroupKey::from("exe:idle.exe");
        let mut tracker = EtwTracker::default();
        assert!(!tracker.available());
        assert!(tracker.net().is_err());

        let groups = HashMap::from([(10, app.clone()), (11, app.clone()), (20, idle.clone())]);

        // Tick 1: baseline (helper already has cumulative bytes for PID 10).
        let t1 = [proc_entry(10, 1), proc_entry(20, 2)];
        tracker.update(
            Ok(helper_reply(
                100,
                &[(10, (5_000, 1_000))],
                &[(10, (40_000, 10_000))],
            )),
            &t1,
            &groups,
        );
        assert!(tracker.available());
        let id_app = tracker.net_id(&app).unwrap();
        let id_idle = tracker.net_id(&idle).unwrap();
        assert_ne!(id_app, id_idle);
        // Idle app still has Some((0, 0)) for disk (shows "0", not "n/a").
        assert_eq!(tracker.disk(&idle), Some((0, 0)));
        let n1 = tracker.net().unwrap();
        let d1 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);

        // Tick 2 (1 s): PID 10 grows, new child PID 11 starts with activity.
        let t2 = [proc_entry(10, 1), proc_entry(11, 3), proc_entry(20, 2)];
        tracker.update(
            Ok(helper_reply(
                100,
                &[(10, (7_000, 1_500)), (11, (500, 250))],
                &[(10, (48_000, 12_000)), (11, (2_000, 1_000))],
            )),
            &t2,
            &groups,
        );
        let n2 = tracker.net().unwrap();
        assert_eq!(n2.generation, n1.generation);
        let net_group_rates = net::rates(&n1.groups, &n2.groups, 1.0);
        // PID 10 (+2000, +500) + PID 11 (+500, +250) = (2500, 750).
        assert_eq!(net_group_rates[&id_app], (2_500.0, 750.0));
        let net_proc_rates = net::rates(&n1.processes, &n2.processes, 1.0);
        assert_eq!(net_proc_rates[&(id_app, 10)], (2_000.0, 500.0));
        assert_eq!(net_proc_rates[&(id_app, 11)], (500.0, 250.0));
        let d2 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        let disk_rates = accounting::rates(&d1, &d2, Duration::from_secs(1));
        // PID 10 (+8000, +2000) + PID 11 (+2000, +1000) = (10000, 3000).
        assert_eq!(disk_rates[&app].io, Some((10_000.0, 3_000.0)));

        // Tick 3 (1 s): PID 10 exits, PID 11 keeps working, PID 20 is reused with new create_time
        // (helper reset PID 20 on ProcessStart and new PID 20 did 600 B disk write).
        let t3 = [proc_entry(11, 3), proc_entry(20, 99)];
        tracker.update(
            Ok(helper_reply(
                100,
                &[(11, (800, 350))],
                &[(11, (3_500, 1_500)), (20, (0, 600))],
            )),
            &t3,
            &groups,
        );
        let n3 = tracker.net().unwrap();
        let net_group_rates = net::rates(&n2.groups, &n3.groups, 1.0);
        // Group total didn't drop when PID 10 exited: PID 11's (+300, +100) still counts.
        assert_eq!(net_group_rates[&id_app], (300.0, 100.0));
        let d3 = CpuIoSample::from([
            (
                app.clone(),
                CpuIo {
                    usage_usec: 0,
                    io: tracker.disk(&app),
                },
            ),
            (
                idle.clone(),
                CpuIo {
                    usage_usec: 0,
                    io: tracker.disk(&idle),
                },
            ),
        ]);
        let disk_rates = accounting::rates(&d2, &d3, Duration::from_secs(1));
        assert_eq!(disk_rates[&app].io, Some((1_500.0, 500.0)));
        assert_eq!(tracker.disk(&idle), Some((0, 600)));
    }

    #[test]
    fn helper_restart_resets_baselines_without_spikes_or_drops() {
        let app = GroupKey::from("exe:app.exe");
        let groups = HashMap::from([(10, app.clone())]);
        let table = [proc_entry(10, 1)];
        let mut tracker = EtwTracker::default();

        tracker.update(
            Ok(helper_reply(1, &[(10, (1000, 0))], &[(10, (2000, 0))])),
            &table,
            &groups,
        );
        let d1 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        let n1 = tracker.net().unwrap();

        tracker.update(
            Ok(helper_reply(1, &[(10, (5000, 0))], &[(10, (6000, 0))])),
            &table,
            &groups,
        );
        let d2 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        let n2 = tracker.net().unwrap();
        assert_eq!(
            accounting::rates(&d1, &d2, Duration::from_secs(1))[&app].io,
            Some((4000.0, 0.0))
        );

        // Helper restarts with generation 2 and small counters from the new session.
        tracker.update(
            Ok(helper_reply(2, &[(10, (250, 0))], &[(10, (500, 0))])),
            &table,
            &groups,
        );
        let d3 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        let n3 = tracker.net().unwrap();
        // Outgoing generation changed so callers treat n3 as a fresh baseline.
        assert_ne!(n3.generation, n2.generation);
        assert_ne!(n3.generation, n1.generation);
        // Group disk stayed monotonic: zero rate on the restart tick, no drop and no spike.
        assert_eq!(
            accounting::rates(&d2, &d3, Duration::from_secs(1))[&app].io,
            Some((0.0, 0.0))
        );

        // Next tick under generation 2 resumes counting deltas cleanly.
        tracker.update(
            Ok(helper_reply(2, &[(10, (750, 100))], &[(10, (2500, 500))])),
            &table,
            &groups,
        );
        let d4 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        let n4 = tracker.net().unwrap();
        let id = tracker.net_id(&app).unwrap();
        assert_eq!(n4.generation, n3.generation);
        assert_eq!(net::rates(&n3.groups, &n4.groups, 1.0)[&id], (500.0, 100.0));
        assert_eq!(
            accounting::rates(&d3, &d4, Duration::from_secs(1))[&app].io,
            Some((2000.0, 500.0))
        );
    }

    #[test]
    fn unavailability_toggles_app_disk_capability_and_recovers_cleanly() {
        let app = GroupKey::from("exe:app.exe");
        let groups = HashMap::from([(10, app.clone())]);
        let table = [proc_entry(10, 1)];
        let mut tracker = EtwTracker::default();

        // Absent at startup (e.g. portable zip).
        tracker.update(
            Err(io::Error::new(io::ErrorKind::NotFound, "no pipe")),
            &table,
            &groups,
        );
        assert!(!tracker.available());
        assert_eq!(tracker.disk(&app), None);
        assert_eq!(tracker.net_id(&app), None);
        assert!(tracker.net().is_err());

        // Helper starts: app_disk turns on and net() answers.
        tracker.update(
            Ok(helper_reply(1, &[(10, (100, 200))], &[(10, (300, 400))])),
            &table,
            &groups,
        );
        assert!(tracker.available());
        assert!(tracker.disk(&app).is_some());
        assert!(tracker.net_id(&app).is_some());
        let first_gen = tracker.net().unwrap().generation;

        // Helper stops: app_disk turns off again.
        tracker.update(
            Err(io::Error::new(io::ErrorKind::NotFound, "gone")),
            &table,
            &groups,
        );
        assert!(!tracker.available());
        assert_eq!(tracker.disk(&app), None);
        assert_eq!(tracker.net_id(&app), None);
        assert!(tracker.net().is_err());

        // Helper returns: fresh generation, no stale state.
        tracker.update(
            Ok(helper_reply(1, &[(10, (100, 200))], &[(10, (300, 400))])),
            &table,
            &groups,
        );
        assert!(tracker.available());
        assert_ne!(tracker.net().unwrap().generation, first_gen);
    }
}
