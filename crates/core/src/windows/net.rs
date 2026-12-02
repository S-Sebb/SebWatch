//! The Windows side of the privileged ETW helper (`crates/net`): reads per-PID disk and
//! non-loopback network counters over `\\.\pipe\sebwatch-net` (verifying the pipe is owned by
//! `LocalSystem` or `Administrators`), maps them onto Windows [`GroupKey`]s, and maintains
//! identity-aware monotonic accumulators across process exits, PID reuse, transient pipe errors
//! and helper restarts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

use super::ntprocess::NtProcess;
use crate::model::GroupKey;
use crate::net::{Bytes, Counters};

/// The named pipe the Windows ETW helper serves counters on.
pub const PIPE: &str = r"\\.\pipe\sebwatch-net";

/// The Windows Service name the helper registers under (`StartServiceCtrlDispatcherW`).
/// The MSI installer (#122) registers `sebwatch-net.exe` under this service name.
pub const SERVICE_NAME: &str = "SebWatchHelper";

/// Consecutive helper read failures tolerated before dropping state and hiding columns.
const MAX_TRANSIENT_FAILURES: u8 = 3;

/// Aggregates per-PID ETW helper counters into Windows [`GroupKey`]s and tracks helper
/// availability for [`crate::model::Capabilities::app_disk`] and [`crate::host::Host::net`].
#[derive(Default)]
pub struct EtwTracker {
    /// True while the helper is considered available (`Capabilities::app_disk`).
    available: bool,
    /// Consecutive read failures since the last good reading while `available` was true.
    consecutive_failures: u8,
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
    /// Last helper `pid_gen` observed for each live process `(pid, create_time)`: detects PID
    /// reuse that happened in the helper between the process-table read and the pipe snapshot.
    seen_pid_gen: HashMap<(u32, u64), u64>,
    /// Last `(create_time, pid_gen)` observed per PID (retained while live or still present in
    /// the helper snapshot): detects the reverse race where the NT process table sees a reused
    /// PID before ETW delivers its `ProcessStart` (helper still holds the exited process's
    /// counters under the old `pid_gen`).
    last_pid_identity: HashMap<u32, (u64, u64)>,
    /// Last group of each live process `(pid, create_time)` so a child exiting between refreshes
    /// has its final retained delta folded into its surviving app once.
    seen_group: HashMap<(u32, u64), GroupKey>,
    /// Monotonic cumulative net counters per live group (never drops when a child exits).
    group_net: HashMap<GroupKey, Bytes>,
    /// Monotonic cumulative disk counters per live group (never drops on child exit or helper
    /// restart).
    group_disk: HashMap<GroupKey, Bytes>,
    /// Monotonic per-process net counters keyed by `(group_id, pid)`, fed only by
    /// `(pid, create_time, pid_gen)`-verified deltas so PID reuse never subtracts an exited
    /// process's higher counter.
    proc_net: HashMap<(u64, u32), Bytes>,
    /// Monotonic per-process disk counters keyed by `pid`, fed only by
    /// `(pid, create_time, pid_gen)`-verified deltas so PID reuse never subtracts an exited
    /// process's higher counter.
    proc_disk: HashMap<u32, Bytes>,
    /// Output generation emitted in [`Counters::generation`]; increments on every helper restart
    /// or reconnect so callers treat that answer as a new baseline.
    out_generation: u64,
    /// Last projected [`Counters`] ready for [`crate::host::Host::net`].
    last_net: Option<Counters>,
}

impl EtwTracker {
    /// Whether the helper is available (`Capabilities::app_disk`).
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
        let valid = match reading {
            Ok(raw) if !raw.version.trim().is_empty() && raw.disk.is_some() => Ok(raw),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "helper reply missing version or disk counters",
            )),
            Err(e) => Err(e),
        };
        let Ok(raw) = valid else {
            if self.available {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                if self.consecutive_failures < MAX_TRANSIENT_FAILURES {
                    if let Some(last) = &mut self.last_net {
                        last.cached = true;
                    }
                    return;
                }
            }
            self.clear();
            return;
        };

        self.consecutive_failures = 0;
        let restarted = !self.available || self.generation != raw.generation;
        self.available = true;
        self.generation = raw.generation;
        if restarted {
            self.out_generation = self.out_generation.wrapping_add(1).max(1);
            self.seen_net.clear();
            self.seen_disk.clear();
            self.seen_pid_gen.clear();
            self.last_pid_identity.clear();
            self.seen_group.clear();
            self.group_net.clear();
            self.proc_net.clear();
            self.proc_disk.clear();
        }

        let mut next_seen_net = HashMap::with_capacity(table.len());
        let mut next_seen_disk = HashMap::with_capacity(table.len());
        let mut next_seen_pid_gen = HashMap::with_capacity(table.len());
        let mut next_seen_group = HashMap::with_capacity(table.len());
        let mut live_keys: HashSet<(u32, u64)> = HashSet::with_capacity(table.len());
        let mut live_pids: HashSet<u32> = HashSet::with_capacity(table.len());
        let mut live_groups: HashSet<GroupKey> = HashSet::new();
        let mut live_proc_net_keys: HashSet<(u64, u32)> = HashSet::new();
        let mut live_proc_disk_keys: HashSet<u32> = HashSet::new();

        for p in table {
            let key = (p.pid, p.create_time);
            live_keys.insert(key);
            live_pids.insert(p.pid);
            let cur_net = raw_net_for_pid(&raw, p.pid);
            let cur_disk = raw_disk_for_pid(&raw, p.pid);
            let cur_gen = raw_pid_gen(&raw, p.pid);

            // Reverse race: NT table already shows a new process (`create_time` changed) on a
            // reused PID before ETW has delivered `ProcessStart` (`pid_gen` still equals the
            // exited process's). Do not credit the exited process's counters to the replacement
            // until `pid_gen` advances.
            let awaiting_etw_start = !restarted
                && self
                    .last_pid_identity
                    .get(&p.pid)
                    .is_some_and(|&(prev_ct, prev_gen)| {
                        prev_ct != p.create_time && cur_gen == prev_gen
                    });

            // Forward race: `pid_gen` changed for an existing `(pid, create_time)`, meaning the
            // helper already saw `ProcessStart` for a new occupant of `pid` between our table
            // read and pipe read. Skip delta so the new process's bytes are not credited to the
            // old one.
            let recycled_mid_read = !restarted
                && self
                    .seen_pid_gen
                    .get(&key)
                    .is_some_and(|&prev_gen| prev_gen != cur_gen);

            if let Some(group) = groups.get(&p.pid) {
                live_groups.insert(group.clone());
                next_seen_group.insert(key, group.clone());
                let group_id = self.ensure_group_id(group);
                live_proc_net_keys.insert((group_id, p.pid));
                live_proc_disk_keys.insert(p.pid);

                // Ensure every live group has an entry so idle apps show "0" rather than "n/a".
                let g_net = self.group_net.entry(group.clone()).or_default();
                let g_disk = self.group_disk.entry(group.clone()).or_default();

                if !restarted && !recycled_mid_read && !awaiting_etw_start {
                    let prev_net = self.seen_net.get(&key).copied().unwrap_or_default();
                    let dn = (
                        cur_net.0.saturating_sub(prev_net.0),
                        cur_net.1.saturating_sub(prev_net.1),
                    );
                    g_net.0 = g_net.0.saturating_add(dn.0);
                    g_net.1 = g_net.1.saturating_add(dn.1);
                    if dn != (0, 0) {
                        let pn = self.proc_net.entry((group_id, p.pid)).or_default();
                        pn.0 = pn.0.saturating_add(dn.0);
                        pn.1 = pn.1.saturating_add(dn.1);
                    }

                    let prev_disk = self.seen_disk.get(&key).copied().unwrap_or_default();
                    let dd = (
                        cur_disk.0.saturating_sub(prev_disk.0),
                        cur_disk.1.saturating_sub(prev_disk.1),
                    );
                    g_disk.0 = g_disk.0.saturating_add(dd.0);
                    g_disk.1 = g_disk.1.saturating_add(dd.1);
                    if dd != (0, 0) {
                        let pd = self.proc_disk.entry(p.pid).or_default();
                        pd.0 = pd.0.saturating_add(dd.0);
                        pd.1 = pd.1.saturating_add(dd.1);
                    }
                }
            }

            if !awaiting_etw_start && !recycled_mid_read {
                next_seen_net.insert(key, cur_net);
                next_seen_disk.insert(key, cur_disk);
                next_seen_pid_gen.insert(key, cur_gen);
                self.last_pid_identity
                    .insert(p.pid, (p.create_time, cur_gen));
            } else if recycled_mid_read {
                // Keep the old generation on the stale `(pid, create_time)` entry and leave
                // `last_pid_identity` pointing at the old process so the next tick's new
                // `create_time` sees `cur_gen != prev_gen` and credits cleanly.
                next_seen_net.insert(key, cur_net);
                next_seen_disk.insert(key, cur_disk);
                if let Some(&prev_gen) = self.seen_pid_gen.get(&key) {
                    next_seen_pid_gen.insert(key, prev_gen);
                }
            }
        }

        // Fold final deltas from recently exited children whose PIDs are still inside the
        // helper's exit-retention window (and whose `pid_gen` proves the PID has not been reused)
        // into their surviving app once.
        if !restarted {
            for (key @ (pid, _), group) in &self.seen_group {
                if live_keys.contains(key)
                    || live_pids.contains(pid)
                    || !live_groups.contains(group)
                {
                    continue;
                }
                let prev_gen = self.seen_pid_gen.get(key).copied().unwrap_or(0);
                if raw_pid_gen(&raw, *pid) != prev_gen {
                    continue;
                }
                let prev_net = self.seen_net.get(key).copied().unwrap_or_default();
                let cur_net = raw_net_for_pid(&raw, *pid);
                if let Some(g_net) = self.group_net.get_mut(group) {
                    g_net.0 = g_net.0.saturating_add(cur_net.0.saturating_sub(prev_net.0));
                    g_net.1 = g_net.1.saturating_add(cur_net.1.saturating_sub(prev_net.1));
                }
                let prev_disk = self.seen_disk.get(key).copied().unwrap_or_default();
                let cur_disk = raw_disk_for_pid(&raw, *pid);
                if let Some(g_disk) = self.group_disk.get_mut(group) {
                    g_disk.0 = g_disk
                        .0
                        .saturating_add(cur_disk.0.saturating_sub(prev_disk.0));
                    g_disk.1 = g_disk
                        .1
                        .saturating_add(cur_disk.1.saturating_sub(prev_disk.1));
                }
            }
        }

        let raw_net_pids: HashSet<u32> = raw.processes.keys().map(|&(_, pid)| pid).collect();
        self.last_pid_identity.retain(|pid, _| {
            live_pids.contains(pid)
                || raw.pid_gen.contains_key(pid)
                || raw.disk.as_ref().is_some_and(|d| d.contains_key(pid))
                || raw_net_pids.contains(pid)
        });

        self.seen_net = next_seen_net;
        self.seen_disk = next_seen_disk;
        self.seen_pid_gen = next_seen_pid_gen;
        self.seen_group = next_seen_group;
        self.group_ids.retain(|g, _| live_groups.contains(g));
        self.group_net.retain(|g, _| live_groups.contains(g));
        self.group_disk.retain(|g, _| live_groups.contains(g));
        self.proc_net.retain(|k, _| live_proc_net_keys.contains(k));
        self.proc_disk
            .retain(|k, _| live_proc_disk_keys.contains(k));

        let out_groups: HashMap<u64, Bytes> = self
            .group_ids
            .iter()
            .filter_map(|(g, &id)| Some((id, *self.group_net.get(g)?)))
            .collect();

        self.last_net = Some(Counters {
            version: raw.version,
            generation: Some(self.out_generation),
            groups: out_groups,
            processes: self.proc_net.clone(),
            disk: Some(self.proc_disk.clone()),
            pid_gen: HashMap::new(),
            cached: false,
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
        self.consecutive_failures = 0;
        self.generation = None;
        self.group_ids.clear();
        self.seen_net.clear();
        self.seen_disk.clear();
        self.seen_pid_gen.clear();
        self.last_pid_identity.clear();
        self.seen_group.clear();
        self.group_net.clear();
        self.group_disk.clear();
        self.proc_net.clear();
        self.proc_disk.clear();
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

fn raw_pid_gen(raw: &Counters, pid: u32) -> u64 {
    raw.pid_gen.get(&pid).copied().unwrap_or(0)
}

/// Summary of one `MIB_IF_ROW2` entry for cross-platform filtering and unit tests.
#[derive(Debug, Clone, Copy)]
pub struct IfRowSummary {
    pub luid: u64,
    pub hardware: bool,
    pub filter: bool,
    pub oper_up: bool,
    pub loopback: bool,
    pub in_octets: u64,
    pub out_octets: u64,
}

/// Collects per-interface `(in_octets, out_octets)` keyed by `InterfaceLuid` over active,
/// non-loopback, non-filter hardware interfaces, matching Windows Task Manager's Network totals.
pub fn collect_hardware_interfaces(rows: &[IfRowSummary]) -> BTreeMap<String, (u64, u64)> {
    rows.iter()
        .filter(|r| r.hardware && !r.filter && r.oper_up && !r.loopback)
        .map(|r| (format!("{:#x}", r.luid), (r.in_octets, r.out_octets)))
        .collect()
}

#[cfg(windows)]
pub use native::{read, system_net};

#[cfg(windows)]
mod native {
    use std::collections::BTreeMap;
    use std::io;
    use std::ptr;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_BUSY,
        ERROR_SUCCESS, GENERIC_READ, GetLastError, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_ROW2, MIB_IF_TABLE2,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, EqualSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_MAX_SID_SIZE, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, SECURITY_ANONYMOUS,
        SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    use super::{IfRowSummary, collect_hardware_interfaces};
    use crate::net::Counters;

    /// Per-interface cumulative `(rx_bytes, tx_bytes)` across active non-filter hardware
    /// interfaces via `GetIfTable2`, without requiring the privileged helper.
    pub fn system_net() -> Option<BTreeMap<String, (u64, u64)>> {
        let mut table: *mut MIB_IF_TABLE2 = ptr::null_mut();
        // SAFETY: `GetIfTable2` allocates `table` on success; freed with `FreeMibTable` below.
        let status = unsafe { GetIfTable2(&mut table) };
        if status != ERROR_SUCCESS || table.is_null() {
            return None;
        }
        // SAFETY: `table` is non-null and initialized by `GetIfTable2`.
        let count = unsafe { (*table).NumEntries as usize };
        if count == 0 {
            // SAFETY: `table` was allocated by `GetIfTable2`.
            unsafe { FreeMibTable(table.cast()) };
            return Some(BTreeMap::new());
        }
        // SAFETY: derive the element pointer via `addr_of!` rather than borrowing the `[_; 1]`
        // flexible-array field so provenance covers all `count` contiguous `MIB_IF_ROW2` entries.
        let rows = unsafe {
            let base = ptr::addr_of!((*table).Table).cast::<MIB_IF_ROW2>();
            std::slice::from_raw_parts(base, count)
        };
        let summaries: Vec<IfRowSummary> = rows
            .iter()
            .map(|r| IfRowSummary {
                // SAFETY: `NET_LUID_LH` is a plain 64-bit union whose `Value` field is always valid.
                luid: unsafe { r.InterfaceLuid.Value },
                // Bit 0 of `InterfaceAndOperStatusFlags` is `HardwareInterface`;
                // bit 1 is `FilterInterface` (NDIS filter modules mirror adapter counters).
                hardware: r.InterfaceAndOperStatusFlags._bitfield & 0x01 != 0,
                filter: r.InterfaceAndOperStatusFlags._bitfield & 0x02 != 0,
                oper_up: r.OperStatus == IfOperStatusUp,
                loopback: r.Type == IF_TYPE_SOFTWARE_LOOPBACK,
                in_octets: r.InOctets,
                out_octets: r.OutOctets,
            })
            .collect();
        // SAFETY: `table` was allocated by `GetIfTable2`.
        unsafe { FreeMibTable(table.cast()) };
        Some(collect_hardware_interfaces(&summaries))
    }

    /// Total time allowed to connect and read one snapshot from the helper.
    const TIMEOUT: Duration = Duration::from_secs(1);
    /// Sanity cap on a single helper snapshot (16 MiB).
    const MAX_REPLY: usize = 16 << 20;

    /// Reads one snapshot of counters from the Windows ETW helper at `pipe`, verifying the pipe
    /// is owned by `LocalSystem` or `Administrators` before trusting its data.
    pub fn read(pipe: &str) -> io::Result<Counters> {
        let deadline = Instant::now() + TIMEOUT;
        let handle = open_pipe(pipe, deadline)?;
        verify_pipe_owner(handle.0)?;
        let bytes = read_all(handle.0, deadline)?;
        // Close immediately after `\nend\n` so the server's `wait_client_close` sees
        // `ERROR_BROKEN_PIPE` without waiting for parsing.
        drop(handle);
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

    /// Rejects unprivileged pipe squatters when `SebWatchHelper` is not running: only a pipe
    /// owned by `LocalSystem` (`S-1-5-18`, the Windows service) or `BUILTIN\Administrators`
    /// (`S-1-5-32-544`, elevated `--console`) is trusted.
    fn verify_pipe_owner(pipe: HANDLE) -> io::Result<()> {
        let mut owner_sid: PSID = ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `pipe` was opened with `GENERIC_READ` (which includes `READ_CONTROL`); `sd` is
        // freed via `LocalFree` below.
        let status = unsafe {
            GetSecurityInfo(
                pipe,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner_sid,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut sd,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let trusted = !owner_sid.is_null()
            && (sid_is_well_known(owner_sid, WinLocalSystemSid)
                || sid_is_well_known(owner_sid, WinBuiltinAdministratorsSid));
        // SAFETY: `sd` was allocated by `GetSecurityInfo`.
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        if !trusted {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "helper pipe is not owned by LocalSystem or Administrators",
            ));
        }
        Ok(())
    }

    fn sid_is_well_known(sid: PSID, kind: WELL_KNOWN_SID_TYPE) -> bool {
        let mut buf = [0u64; (SECURITY_MAX_SID_SIZE as usize).div_ceil(8)];
        let mut size = (buf.len() * 8) as u32;
        let target = buf.as_mut_ptr().cast();
        // SAFETY: `buf` is 8-byte aligned and holds at least `SECURITY_MAX_SID_SIZE` bytes;
        // `sid` is a valid SID returned by `GetSecurityInfo`.
        unsafe {
            CreateWellKnownSid(kind, ptr::null_mut(), target, &mut size) != 0
                && EqualSid(sid, target) != 0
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
        helper_reply_with_gen(generation, net_pids, disk_pids, &[])
    }

    fn helper_reply_with_gen(
        generation: u64,
        net_pids: &[(u32, Bytes)],
        disk_pids: &[(u32, Bytes)],
        pid_gens: &[(u32, u64)],
    ) -> Counters {
        Counters {
            version: "0.3.0".into(),
            generation: Some(generation),
            groups: HashMap::new(),
            processes: net_pids.iter().map(|&(pid, b)| ((0, pid), b)).collect(),
            disk: Some(disk_pids.iter().copied().collect()),
            pid_gen: pid_gens.iter().copied().collect(),
            cached: false,
        }
    }

    #[test]
    fn aggregates_pids_folds_departed_child_final_delta_and_handles_pid_reuse_in_process_rows() {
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
        assert_eq!(tracker.disk(&idle), Some((0, 0)));
        let n1 = tracker.net().unwrap();
        let d1 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);

        // Tick 2 (1 s): PID 10 transfers 10 MB, new child PID 11 starts with activity.
        const MB: u64 = 1_000_000;
        let t2 = [proc_entry(10, 1), proc_entry(11, 3), proc_entry(20, 2)];
        tracker.update(
            Ok(helper_reply(
                100,
                &[(10, (5_000 + 10 * MB, 1_000)), (11, (500, 250))],
                &[(10, (40_000 + 10 * MB, 10_000)), (11, (2_000, 1_000))],
            )),
            &t2,
            &groups,
        );
        let n2 = tracker.net().unwrap();
        assert_eq!(n2.generation, n1.generation);
        assert_eq!(
            net::rates(&n1.groups, &n2.groups, 1.0)[&id_app],
            ((10 * MB + 500) as f64, 250.0)
        );
        assert_eq!(
            net::rates(&n1.processes, &n2.processes, 1.0)[&(id_app, 10)],
            ((10 * MB) as f64, 0.0)
        );
        assert_eq!(
            net::rates(n1.disk.as_ref().unwrap(), n2.disk.as_ref().unwrap(), 1.0)[&10],
            ((10 * MB) as f64, 0.0)
        );
        let d2 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        assert_eq!(
            accounting::rates(&d1, &d2, Duration::from_secs(1))[&app].io,
            Some(((10 * MB + 2_000) as f64, 1_000.0))
        );

        // Tick 3 (1 s):
        // - PID 10 (10 MB) exits and is IMMEDIATELY REUSED in the SAME app with create_time = 99;
        //   helper reset PID 10 on ProcessStart (pid_gen = 5) and the new PID 10 transferred 1 MB.
        //   Both the app total AND the process row for PID 10 must show 1 MB/s (not 0!).
        // - Child PID 11 wrote a final +500 net / +1500 disk and EXITED (same pid_gen = 0, still
        //   in helper's 15 s retention window): its final delta folds into `app` once!
        let t3 = [proc_entry(10, 99), proc_entry(20, 2)];
        tracker.update(
            Ok(helper_reply_with_gen(
                100,
                &[(10, (MB, 0)), (11, (1_000, 250))],
                &[(10, (MB, 0)), (11, (3_500, 1_000))],
                &[(10, 5)],
            )),
            &t3,
            &groups,
        );
        let n3 = tracker.net().unwrap();
        assert_eq!(
            net::rates(&n2.groups, &n3.groups, 1.0)[&id_app],
            ((MB + 500) as f64, 0.0)
        );
        assert_eq!(
            net::rates(&n2.processes, &n3.processes, 1.0)[&(id_app, 10)],
            (MB as f64, 0.0)
        );
        assert_eq!(
            net::rates(n2.disk.as_ref().unwrap(), n3.disk.as_ref().unwrap(), 1.0)[&10],
            (MB as f64, 0.0)
        );
        let d3 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        assert_eq!(
            accounting::rates(&d2, &d3, Duration::from_secs(1))[&app].io,
            Some(((MB + 1_500) as f64, 0.0))
        );

        // Tick 4: departed PID 11 is still in helper's retention window, must NOT be counted twice.
        tracker.update(
            Ok(helper_reply_with_gen(
                100,
                &[(10, (MB, 0)), (11, (1_000, 250))],
                &[(10, (MB, 0)), (11, (3_500, 1_000))],
                &[(10, 5)],
            )),
            &t3,
            &groups,
        );
        let n4 = tracker.net().unwrap();
        assert_eq!(net::rates(&n3.groups, &n4.groups, 1.0)[&id_app], (0.0, 0.0));
        let d4 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        assert_eq!(
            accounting::rates(&d3, &d4, Duration::from_secs(1))[&app].io,
            Some((0.0, 0.0))
        );
    }

    #[test]
    fn pid_gen_change_prevents_mid_read_and_departed_pid_reuse_misattribution() {
        let app = GroupKey::from("exe:app.exe");
        let groups = HashMap::from([(10, app.clone()), (11, app.clone())]);
        let mut tracker = EtwTracker::default();

        // Tick 1: baseline with PID 10 (pid_gen 1) and PID 11 (pid_gen 2).
        let t1 = [proc_entry(10, 1), proc_entry(11, 2)];
        tracker.update(
            Ok(helper_reply_with_gen(
                100,
                &[(10, (1_000, 0)), (11, (500, 0))],
                &[(10, (2_000, 0)), (11, (1_000, 0))],
                &[(10, 1), (11, 2)],
            )),
            &t1,
            &groups,
        );
        let id = tracker.net_id(&app).unwrap();
        let n1 = tracker.net().unwrap();
        let d1 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);

        // Tick 2:
        // - PID 10 is STILL in the table with create_time=1, but between table read and pipe
        //   read the helper already saw ProcessStart (pid_gen=9) for a different process that
        //   transferred 50_000 bytes -> must NOT be credited to old (10, 1)!
        // - PID 11 exited and was recycled + exited again in the helper (pid_gen=10, 99_000 bytes)
        //   -> must NOT be folded into departed (11, 2)'s app!
        let t2 = [proc_entry(10, 1)];
        tracker.update(
            Ok(helper_reply_with_gen(
                100,
                &[(10, (50_000, 0)), (11, (99_000, 0))],
                &[(10, (60_000, 0)), (11, (88_000, 0))],
                &[(10, 9), (11, 10)],
            )),
            &t2,
            &groups,
        );
        let n2 = tracker.net().unwrap();
        assert_eq!(net::rates(&n1.groups, &n2.groups, 1.0)[&id], (0.0, 0.0));
        let d2 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        assert_eq!(
            accounting::rates(&d1, &d2, Duration::from_secs(1))[&app].io,
            Some((0.0, 0.0))
        );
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
        assert_ne!(n3.generation, n2.generation);
        assert_ne!(n3.generation, n1.generation);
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
    fn transient_failures_mark_cached_while_sustained_loss_and_invalid_replies_hide_columns() {
        let app = GroupKey::from("exe:app.exe");
        let groups = HashMap::from([(10, app.clone())]);
        let table = [proc_entry(10, 1)];
        let mut tracker = EtwTracker::default();

        // Absent at startup (portable zip): immediately unavailable.
        tracker.update(
            Err(io::Error::new(io::ErrorKind::NotFound, "no pipe")),
            &table,
            &groups,
        );
        assert!(!tracker.available());
        assert!(tracker.net().is_err());

        // Reply missing disk capability is rejected.
        tracker.update(
            Ok(Counters {
                version: "0.3.0".into(),
                generation: Some(1),
                groups: HashMap::new(),
                processes: HashMap::new(),
                disk: None,
                pid_gen: HashMap::new(),
                cached: false,
            }),
            &table,
            &groups,
        );
        assert!(!tracker.available());

        // Helper starts: app_disk turns on and net() answers with `cached == false`.
        tracker.update(
            Ok(helper_reply(1, &[(10, (100, 200))], &[(10, (300, 400))])),
            &table,
            &groups,
        );
        assert!(tracker.available());
        let first = tracker.net().unwrap();
        assert!(!first.cached);

        // 1 or 2 transient pipe glitches keep columns visible and mark `cached == true` so
        // callers preserve their last good rate timestamp.
        for _ in 0..(MAX_TRANSIENT_FAILURES - 1) {
            tracker.update(
                Err(io::Error::new(io::ErrorKind::TimedOut, "busy")),
                &table,
                &groups,
            );
            assert!(tracker.available());
            let c = tracker.net().unwrap();
            assert_eq!(c.generation, first.generation);
            assert!(c.cached);
        }

        // Next good reading clears `cached` and keeps the same generation.
        tracker.update(
            Ok(helper_reply(1, &[(10, (500, 200))], &[(10, (900, 400))])),
            &table,
            &groups,
        );
        assert!(tracker.available());
        let recovered = tracker.net().unwrap();
        assert_eq!(recovered.generation, first.generation);
        assert!(!recovered.cached);

        // MAX_TRANSIENT_FAILURES consecutive failures clear state and hide columns.
        for _ in 0..MAX_TRANSIENT_FAILURES {
            tracker.update(
                Err(io::Error::new(io::ErrorKind::NotFound, "gone")),
                &table,
                &groups,
            );
        }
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
        assert_ne!(tracker.net().unwrap().generation, first.generation);
    }

    #[test]
    fn zero_io_process_with_pid_gen_does_not_drop_its_first_io_tick() {
        let app = GroupKey::from("exe:app.exe");
        let groups = HashMap::from([(10, app.clone())]);
        let table = [proc_entry(10, 100)];
        let mut tracker = EtwTracker::default();

        // Tick 1: PID 10 started with pid_gen=7 and has 0 I/O so far (helper emits pid_gen even
        // when net/disk counters are absent).
        tracker.update(
            Ok(helper_reply_with_gen(1, &[], &[], &[(10, 7)])),
            &table,
            &groups,
        );
        let id = tracker.net_id(&app).unwrap();
        let n1 = tracker.net().unwrap();
        let d1 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);

        // Tick 2: PID 10 performs its first real network + disk I/O under the same pid_gen=7.
        // Its bytes must be credited in full (not treated as a pid_gen mismatch).
        tracker.update(
            Ok(helper_reply_with_gen(
                1,
                &[(10, (4_000, 1_000))],
                &[(10, (8_000, 2_000))],
                &[(10, 7)],
            )),
            &table,
            &groups,
        );
        let n2 = tracker.net().unwrap();
        let d2 = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app),
            },
        )]);
        assert_eq!(
            net::rates(&n1.groups, &n2.groups, 1.0)[&id],
            (4000.0, 1000.0)
        );
        assert_eq!(
            accounting::rates(&d1, &d2, Duration::from_secs(1))[&app].io,
            Some((8000.0, 2000.0))
        );
    }

    #[test]
    fn nt_table_ahead_of_etw_pid_reuse_does_not_credit_old_lifetime_counters() {
        let app_a = GroupKey::from("exe:a.exe");
        let app_b = GroupKey::from("exe:b.exe");
        let mut tracker = EtwTracker::default();

        // Tick 1: App A runs PID 42 (create_time=100, pid_gen=5) with large lifetime counters.
        let t1 = [proc_entry(42, 100)];
        let g1 = HashMap::from([(42, app_a.clone())]);
        tracker.update(
            Ok(helper_reply_with_gen(
                1,
                &[(42, (50_000, 10_000))],
                &[(42, (80_000, 20_000))],
                &[(42, 5)],
            )),
            &t1,
            &g1,
        );

        // Tick 2: App A exited and App B reused PID 42 (create_time=200), already visible in the
        // NT process table, while ETW has NOT yet delivered ProcessStart (helper still holds App
        // A's counters under old pid_gen=5). App B must NOT be credited with App A's counters.
        let t2 = [proc_entry(42, 200)];
        let g2 = HashMap::from([(42, app_b.clone())]);
        tracker.update(
            Ok(helper_reply_with_gen(
                1,
                &[(42, (55_000, 10_000))],
                &[(42, (90_000, 20_000))],
                &[(42, 5)],
            )),
            &t2,
            &g2,
        );
        let id_b = tracker.net_id(&app_b).unwrap();
        let n2 = tracker.net().unwrap();
        assert_eq!(n2.groups.get(&id_b), Some(&(0, 0)));
        assert_eq!(tracker.disk(&app_b), Some((0, 0)));
        let d2 = CpuIoSample::from([(
            app_b.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app_b),
            },
        )]);

        // Tick 3: ETW delivers ProcessStart (pid_gen=6) and App B transfers 1_500 net / 3_000 disk.
        // App B's own bytes are immediately credited in full.
        tracker.update(
            Ok(helper_reply_with_gen(
                1,
                &[(42, (1_500, 500))],
                &[(42, (3_000, 1_000))],
                &[(42, 6)],
            )),
            &t2,
            &g2,
        );
        let n3 = tracker.net().unwrap();
        let d3 = CpuIoSample::from([(
            app_b.clone(),
            CpuIo {
                usage_usec: 0,
                io: tracker.disk(&app_b),
            },
        )]);
        assert_eq!(
            net::rates(&n2.groups, &n3.groups, 1.0)[&id_b],
            (1500.0, 500.0)
        );
        assert_eq!(
            accounting::rates(&d2, &d3, Duration::from_secs(1))[&app_b].io,
            Some((3000.0, 1000.0))
        );
    }

    #[test]
    fn collects_only_active_non_filter_non_loopback_hardware_interfaces() {
        let rows = [
            // Active Wi-Fi hardware NIC -> included.
            IfRowSummary {
                luid: 0x101,
                hardware: true,
                filter: false,
                oper_up: true,
                loopback: false,
                in_octets: 1_000,
                out_octets: 400,
            },
            // NDIS filter module stacked on the Wi-Fi NIC (mirrors counters) -> excluded!
            IfRowSummary {
                luid: 0x102,
                hardware: true,
                filter: true,
                oper_up: true,
                loopback: false,
                in_octets: 1_000,
                out_octets: 400,
            },
            // Active Ethernet hardware NIC -> included.
            IfRowSummary {
                luid: 0x201,
                hardware: true,
                filter: false,
                oper_up: true,
                loopback: false,
                in_octets: 2_500,
                out_octets: 600,
            },
            // Disconnected hardware NIC -> excluded.
            IfRowSummary {
                luid: 0x301,
                hardware: true,
                filter: false,
                oper_up: false,
                loopback: false,
                in_octets: 9_999,
                out_octets: 9_999,
            },
            // Virtual/VPN adapter (not hardware) -> excluded.
            IfRowSummary {
                luid: 0x401,
                hardware: false,
                filter: false,
                oper_up: true,
                loopback: false,
                in_octets: 5_000,
                out_octets: 5_000,
            },
            // Loopback -> excluded.
            IfRowSummary {
                luid: 0x501,
                hardware: true,
                filter: false,
                oper_up: true,
                loopback: true,
                in_octets: 8_888,
                out_octets: 8_888,
            },
        ];
        assert_eq!(
            collect_hardware_interfaces(&rows),
            BTreeMap::from([
                ("0x101".into(), (1_000, 400)),
                ("0x201".into(), (2_500, 600)),
            ])
        );
    }
}
