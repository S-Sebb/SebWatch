//! Pure-Rust parser for Windows kernel ETW MOF event payloads (`DiskIo`, `FileIo`, `TcpIp`,
//! `UdpIp`, `Process`, `Thread`) and the in-memory per-PID counter store.
//!
//! Built on Windows and in tests everywhere so event decoding, loopback filtering, thread-to-PID
//! and two-step `FileObject -> FileKey` attribution, `pid_gen` tracking, PID reuse and map bounds
//! are tested on both Linux and Windows CI.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use sebwatch_core::net::{Bytes, Counters};

/// `DiskIoGuid` (`3d6fa8d4-fe05-11d0-9dda-00c04fd7ba7c`).
pub const DISK_IO_GUID: u128 = 0x3d6fa8d4_fe05_11d0_9dda_00c04fd7ba7c;
/// `FileIoGuid` (`90cbdc39-4a3e-11d1-84f4-0000f80464e3`).
pub const FILE_IO_GUID: u128 = 0x90cbdc39_4a3e_11d1_84f4_0000f80464e3;
/// `TcpIpGuid` (`9a280ac0-c8e0-11d1-84e2-00c04fb998a2`).
pub const TCPIP_GUID: u128 = 0x9a280ac0_c8e0_11d1_84e2_00c04fb998a2;
/// `UdpIpGuid` (`bf3a50c5-a9c9-4988-a005-2df0b7c80f80`).
pub const UDPIP_GUID: u128 = 0xbf3a50c5_a9c9_4988_a005_2df0b7c80f80;
/// `ProcessGuid` (`3d6fa8d0-fe05-11d0-9dda-00c04fd7ba7c`).
pub const PROCESS_GUID: u128 = 0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c;
/// `ThreadGuid` (`3d6fa8d1-fe05-11d0-9dda-00c04fd7ba7c`).
pub const THREAD_GUID: u128 = 0x3d6fa8d1_fe05_11d0_9dda_00c04fd7ba7c;

/// Opcodes shared by `DiskIo`, `TcpIp` and `UdpIp`.
pub const OPCODE_DISK_READ: u8 = 10;
pub const OPCODE_DISK_WRITE: u8 = 11;
pub const OPCODE_NET_SEND_V4: u8 = 10;
pub const OPCODE_NET_RECV_V4: u8 = 11;
pub const OPCODE_NET_SEND_V6: u8 = 26;
pub const OPCODE_NET_RECV_V6: u8 = 27;

/// `FileIo` opcodes (`FileIo_Name` Delete, `FileIo_Create`, `FileIo_SimpleOp` Cleanup/Close,
/// `FileIo_ReadWrite` Read/Write).
pub const OPCODE_FILE_DELETE: u8 = 35;
pub const OPCODE_FILE_CREATE: u8 = 64;
pub const OPCODE_FILE_CLEANUP: u8 = 65;
pub const OPCODE_FILE_CLOSE: u8 = 66;
pub const OPCODE_FILE_READ: u8 = 67;
pub const OPCODE_FILE_WRITE: u8 = 68;

/// Opcodes shared by `Process` and `Thread`.
pub const OPCODE_START: u8 = 1;
pub const OPCODE_END: u8 = 2;
pub const OPCODE_DC_START: u8 = 3;

/// Windows `System` process PID (Cache Manager lazy writers and read-ahead run here).
const SYSTEM_PID: u32 = 4;

/// Keep an exited PID's final counters briefly so a refresh right after exit still sees them,
/// then drop them so long-running service memory stays bounded.
const EXITED_RETENTION: Duration = Duration::from_secs(15);
/// Hard bounds so long-running service memory stays capped even if ETW drops end/close events.
const MAX_PIDS: usize = 16_384;
const MAX_THREADS: usize = 65_536;
const MAX_FILE_OBJECTS: usize = 65_536;
const MAX_FILE_KEYS: usize = 65_536;
const MAX_UNKNOWN_TIDS: usize = 4_096;

/// One decoded kernel ETW event of interest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    DiskRead {
        issuing_tid: Option<u32>,
        /// `DiskIo_TypeGroup1.FileObject` (offset 24): actually the per-file `FileKey` matching
        /// `FileIo_SimpleOp.FileKey` / `FileIo_ReadWrite.FileKey` / `FileIo_Name.FileObject`.
        file_key: u64,
        bytes: u64,
    },
    DiskWrite {
        issuing_tid: Option<u32>,
        /// `DiskIo_TypeGroup1.FileObject` (offset 24): per-file `FileKey`.
        file_key: u64,
        bytes: u64,
    },
    FileCreate {
        file_object: u64,
        ttid: Option<u32>,
    },
    FileBindKey {
        file_object: u64,
        file_key: u64,
        ttid: Option<u32>,
        /// True on `FileIo_SimpleOp` Close (66): removes `file_object` while retaining `file_key`
        /// so post-close Cache Manager lazy-writer flushes still attribute cleanly.
        close_object: bool,
    },
    FileDelete {
        file_key: u64,
    },
    NetRecv {
        pid: u32,
        bytes: u64,
    },
    NetSend {
        pid: u32,
        bytes: u64,
    },
    ProcessStart {
        pid: u32,
    },
    ProcessEnd {
        pid: u32,
    },
    ProcessDcStart {
        pid: u32,
    },
    ThreadStart {
        pid: u32,
        tid: u32,
    },
    ThreadEnd {
        tid: u32,
    },
}

fn u32_le(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn ptr_le(data: &[u8], offset: usize, ptr: usize) -> Option<u64> {
    match ptr {
        8 => Some(u64::from_le_bytes(
            data.get(offset..offset + 8)?.try_into().ok()?,
        )),
        4 => Some(u64::from(u32_le(data, offset)?)),
        _ => None,
    }
}

/// True for IPv4 loopback (`127.0.0.0/8`) or self-to-self traffic on the same local address.
pub fn is_loopback_v4(src: Ipv4Addr, dst: Ipv4Addr) -> bool {
    src.is_loopback() || dst.is_loopback() || (!src.is_unspecified() && src == dst)
}

/// True for IPv6 loopback (`::1`), IPv4-mapped loopback (`::ffff:127.0.0.0/104`), or self-to-self
/// traffic on the same local address.
pub fn is_loopback_v6(src: Ipv6Addr, dst: Ipv6Addr) -> bool {
    let loopback =
        |ip: Ipv6Addr| ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback());
    loopback(src) || loopback(dst) || (!src.is_unspecified() && src == dst)
}

/// Decodes one raw kernel ETW event payload.
/// - `version` is `EventHeader.EventDescriptor.Version`.
/// - `pointer_size` is 8 on 64-bit events (`EVENT_HEADER_FLAG_64_BIT_HEADER`) and 4 on 32-bit.
///
/// Returns `None` for events we don't track, unsupported schema versions, loopback traffic,
/// zero-byte transfers, or truncated payloads.
pub fn parse_event(
    provider: u128,
    opcode: u8,
    version: u8,
    pointer_size: usize,
    data: &[u8],
) -> Option<Event> {
    if pointer_size != 4 && pointer_size != 8 {
        return None;
    }
    match provider {
        DISK_IO_GUID => parse_disk(opcode, pointer_size, data),
        FILE_IO_GUID => parse_file_io(opcode, version, pointer_size, data),
        TCPIP_GUID | UDPIP_GUID => parse_net(opcode, data),
        PROCESS_GUID => parse_process(opcode, pointer_size, data),
        THREAD_GUID => parse_thread(opcode, data),
        _ => None,
    }
}

/// `DiskIo_TypeGroup1` (opcodes 10 Read, 11 Write):
/// `DiskNumber(4), IrpFlags(4), TransferSize(4), Reserved(4), ByteOffset(8), FileObject/FileKey(ptr),
/// Irp(ptr), HighResResponseTime(8), IssuingThreadId(4)` (`IssuingThreadId` present from v3).
fn parse_disk(opcode: u8, ptr: usize, data: &[u8]) -> Option<Event> {
    let is_write = match opcode {
        OPCODE_DISK_READ => false,
        OPCODE_DISK_WRITE => true,
        _ => return None,
    };
    let bytes = u64::from(u32_le(data, 8)?);
    if bytes == 0 {
        return None;
    }
    let file_key = ptr_le(data, 24, ptr).unwrap_or(0);
    let tid_offset = 24 + 2 * ptr + 8;
    let issuing_tid = u32_le(data, tid_offset).filter(|&t| t != 0 && t != u32::MAX);
    Some(if is_write {
        Event::DiskWrite {
            issuing_tid,
            file_key,
            bytes,
        }
    } else {
        Event::DiskRead {
            issuing_tid,
            file_key,
            bytes,
        }
    })
}

/// Version-gated `FileIo` decoding for v2 and v3 (Windows 10/11/Server 2022):
/// - Create (64):
///   - v2: `IrpPtr(ptr), TTID(ptr), FileObject(ptr)`
///   - v3: `IrpPtr(ptr), FileObject(ptr), TTID(u32)`
/// - SimpleOp Cleanup (65) / Close (66):
///   - v2: `IrpPtr(ptr), TTID(ptr), FileObject(ptr), FileKey(ptr)`
///   - v3: `IrpPtr(ptr), FileObject(ptr), FileKey(ptr), TTID(u32)`
/// - Read (67) / Write (68):
///   - v2: `Offset(u64), IrpPtr(ptr), TTID(ptr), FileObject(ptr), FileKey(ptr)`
///   - v3: `Offset(u64), IrpPtr(ptr), FileObject(ptr), FileKey(ptr), TTID(u32)`
/// - Name FileDelete (35):
///   - v2/v3: `FileKey(ptr), FileName(wstr)`
fn parse_file_io(opcode: u8, version: u8, ptr: usize, data: &[u8]) -> Option<Event> {
    let valid_tid = |t: u32| (t != 0 && t != u32::MAX).then_some(t);
    match opcode {
        OPCODE_FILE_DELETE if matches!(version, 2 | 3) => {
            let file_key = ptr_le(data, 0, ptr)?;
            (file_key != 0).then_some(Event::FileDelete { file_key })
        }
        OPCODE_FILE_CREATE => {
            let (file_object, ttid) = match version {
                2 => (
                    ptr_le(data, 2 * ptr, ptr)?,
                    ptr_le(data, ptr, ptr).and_then(|v| valid_tid(v as u32)),
                ),
                3 => (
                    ptr_le(data, ptr, ptr)?,
                    u32_le(data, 2 * ptr).and_then(valid_tid),
                ),
                _ => return None,
            };
            (file_object != 0).then_some(Event::FileCreate { file_object, ttid })
        }
        OPCODE_FILE_CLEANUP | OPCODE_FILE_CLOSE => {
            let (file_object, file_key, ttid) = match version {
                2 => (
                    ptr_le(data, 2 * ptr, ptr)?,
                    ptr_le(data, 3 * ptr, ptr)?,
                    ptr_le(data, ptr, ptr).and_then(|v| valid_tid(v as u32)),
                ),
                3 => (
                    ptr_le(data, ptr, ptr)?,
                    ptr_le(data, 2 * ptr, ptr)?,
                    u32_le(data, 3 * ptr).and_then(valid_tid),
                ),
                _ => return None,
            };
            if file_object == 0 && file_key == 0 {
                return None;
            }
            Some(Event::FileBindKey {
                file_object,
                file_key,
                ttid,
                close_object: opcode == OPCODE_FILE_CLOSE,
            })
        }
        OPCODE_FILE_READ | OPCODE_FILE_WRITE => {
            let base = 8; // `Offset: u64` precedes `IrpPtr`.
            let (file_object, file_key, ttid) = match version {
                2 => (
                    ptr_le(data, base + 2 * ptr, ptr)?,
                    ptr_le(data, base + 3 * ptr, ptr)?,
                    ptr_le(data, base + ptr, ptr).and_then(|v| valid_tid(v as u32)),
                ),
                3 => (
                    ptr_le(data, base + ptr, ptr)?,
                    ptr_le(data, base + 2 * ptr, ptr)?,
                    u32_le(data, base + 3 * ptr).and_then(valid_tid),
                ),
                _ => return None,
            };
            if file_key == 0 {
                return None;
            }
            Some(Event::FileBindKey {
                file_object,
                file_key,
                ttid,
                close_object: false,
            })
        }
        _ => None,
    }
}

/// `TcpIp` / `UdpIp` Send & Receive share the exact same leading layout:
/// - IPv4 (10 Send, 11 Recv): `PID(4), size(4), daddr(4), saddr(4), ...`
/// - IPv6 (26 Send, 27 Recv): `PID(4), size(4), daddr(16), saddr(16), ...`
fn parse_net(opcode: u8, data: &[u8]) -> Option<Event> {
    let (is_send, is_v6) = match opcode {
        OPCODE_NET_SEND_V4 => (true, false),
        OPCODE_NET_RECV_V4 => (false, false),
        OPCODE_NET_SEND_V6 => (true, true),
        OPCODE_NET_RECV_V6 => (false, true),
        _ => return None,
    };
    let pid = u32_le(data, 0)?;
    let bytes = u64::from(u32_le(data, 4)?);
    if bytes == 0 || pid == 0 || pid == u32::MAX {
        return None;
    }
    if is_v6 {
        let daddr: [u8; 16] = data.get(8..24)?.try_into().ok()?;
        let saddr: [u8; 16] = data.get(24..40)?.try_into().ok()?;
        if is_loopback_v6(Ipv6Addr::from(saddr), Ipv6Addr::from(daddr)) {
            return None;
        }
    } else {
        let daddr: [u8; 4] = data.get(8..12)?.try_into().ok()?;
        let saddr: [u8; 4] = data.get(12..16)?.try_into().ok()?;
        if is_loopback_v4(Ipv4Addr::from(saddr), Ipv4Addr::from(daddr)) {
            return None;
        }
    }
    Some(if is_send {
        Event::NetSend { pid, bytes }
    } else {
        Event::NetRecv { pid, bytes }
    })
}

/// `Process_TypeGroup1`: `UniqueProcessKey(ptr), ProcessId(4), ...`
fn parse_process(opcode: u8, ptr: usize, data: &[u8]) -> Option<Event> {
    let pid = u32_le(data, ptr)?;
    if pid == 0 || pid == u32::MAX {
        return None;
    }
    match opcode {
        OPCODE_START => Some(Event::ProcessStart { pid }),
        OPCODE_END => Some(Event::ProcessEnd { pid }),
        OPCODE_DC_START => Some(Event::ProcessDcStart { pid }),
        _ => None,
    }
}

/// `Thread_TypeGroup1`: `ProcessId(4), TThreadId(4), ...`
fn parse_thread(opcode: u8, data: &[u8]) -> Option<Event> {
    let pid = u32_le(data, 0)?;
    let tid = u32_le(data, 4)?;
    if tid == 0 || tid == u32::MAX {
        return None;
    }
    match opcode {
        OPCODE_START | OPCODE_DC_START if pid != 0 && pid != u32::MAX => {
            Some(Event::ThreadStart { pid, tid })
        }
        OPCODE_END => Some(Event::ThreadEnd { tid }),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct PidCounter {
    a: u64,
    b: u64,
    touched: Instant,
}

impl PidCounter {
    fn new(now: Instant) -> Self {
        Self {
            a: 0,
            b: 0,
            touched: now,
        }
    }

    fn bytes(self) -> Bytes {
        (self.a, self.b)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PidOwner {
    pid: u32,
    pid_gen: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKeyOwner {
    Single(PidOwner),
    /// Multiple distinct non-System process lifetimes used this `FileKey`; leave System I/O
    /// unattributed.
    Ambiguous,
}

/// Cumulative per-PID disk and network counters maintained by the ETW consumer thread.
pub struct Store {
    generation: u64,
    max_pids: usize,
    max_file_objects: usize,
    max_file_keys: usize,
    /// `(rx, tx)` bytes per PID, with last activity time for hard-cap eviction.
    net: HashMap<u32, PidCounter>,
    /// `(read, write)` bytes per PID, with last activity time for hard-cap eviction.
    disk: HashMap<u32, PidCounter>,
    /// Monotonic per-PID lifetime generation incremented on every `ProcessStart` so clients can
    /// detect PID reuse that happened between their process-table read and pipe snapshot.
    pid_gen: HashMap<u32, u64>,
    next_pid_gen: u64,
    /// Live thread-to-process map (`tid -> pid`) for `DiskIo`'s `IssuingThreadId`.
    threads: HashMap<u32, u32>,
    /// Bounded negative cache of dead TIDs so `OpenThread` isn't repeated on every event.
    unknown_tids: HashSet<u32>,
    /// Per-open `FileObject -> (owner, seq)` from `FileIo_Create` (removed on Close).
    file_objects: HashMap<u64, (PidOwner, u64)>,
    /// Per-file `FileKey -> (owner, seq)` correlated from Read/Write/Cleanup/Close (retained past
    /// handle close for Cache Manager lazy-writer flushes; cleared on `FileDelete` or LRU cap).
    file_keys: HashMap<u64, (FileKeyOwner, u64)>,
    file_seq: u64,
    /// PIDs whose `Process End` event arrived, kept briefly for the next refresh.
    exited: HashMap<u32, Instant>,
}

impl Store {
    pub fn new(generation: u64) -> Self {
        Self::with_limits(generation, MAX_PIDS, MAX_FILE_OBJECTS, MAX_FILE_KEYS)
    }

    fn with_limits(
        generation: u64,
        max_pids: usize,
        max_file_objects: usize,
        max_file_keys: usize,
    ) -> Self {
        Self {
            generation,
            max_pids,
            max_file_objects,
            max_file_keys,
            net: HashMap::new(),
            disk: HashMap::new(),
            pid_gen: HashMap::new(),
            next_pid_gen: 0,
            threads: HashMap::new(),
            unknown_tids: HashSet::new(),
            file_objects: HashMap::new(),
            file_keys: HashMap::new(),
            file_seq: 0,
            exited: HashMap::new(),
        }
    }

    /// Applies one decoded event. `resolve_tid` is an optional OS fallback (`GetProcessIdOfThread`)
    /// called at most once per unseen TID.
    pub fn apply(
        &mut self,
        event: Event,
        header_pid: u32,
        header_tid: u32,
        now: Instant,
        resolve_tid: impl FnOnce(u32) -> Option<u32>,
    ) {
        match event {
            Event::DiskRead {
                issuing_tid,
                file_key,
                bytes,
            } => {
                if let Some(pid) = self.resolve_disk_pid(
                    issuing_tid,
                    file_key,
                    header_pid,
                    header_tid,
                    resolve_tid,
                ) {
                    let entry = self.disk.entry(pid).or_insert_with(|| PidCounter::new(now));
                    entry.a = entry.a.saturating_add(bytes);
                    entry.touched = now;
                    if self.disk.len() > self.max_pids {
                        evict_pids(&mut self.disk, &self.exited, self.max_pids);
                    }
                }
            }
            Event::DiskWrite {
                issuing_tid,
                file_key,
                bytes,
            } => {
                if let Some(pid) = self.resolve_disk_pid(
                    issuing_tid,
                    file_key,
                    header_pid,
                    header_tid,
                    resolve_tid,
                ) {
                    let entry = self.disk.entry(pid).or_insert_with(|| PidCounter::new(now));
                    entry.b = entry.b.saturating_add(bytes);
                    entry.touched = now;
                    if self.disk.len() > self.max_pids {
                        evict_pids(&mut self.disk, &self.exited, self.max_pids);
                    }
                }
            }
            Event::FileCreate { file_object, ttid } => {
                let owner = self.non_system_owner(header_pid, ttid);
                match owner {
                    Some(owner) => {
                        if self.file_objects.len() >= self.max_file_objects
                            && !self.file_objects.contains_key(&file_object)
                        {
                            evict_by_seq(&mut self.file_objects, self.max_file_objects);
                        }
                        self.file_seq = self.file_seq.wrapping_add(1);
                        self.file_objects
                            .insert(file_object, (owner, self.file_seq));
                    }
                    None => {
                        // A System open reusing a `FILE_OBJECT` address must drop any old app owner.
                        self.file_objects.remove(&file_object);
                    }
                }
            }
            Event::FileBindKey {
                file_object,
                file_key,
                ttid,
                close_object,
            } => {
                let from_object = (file_object != 0)
                    .then(|| self.file_objects.get(&file_object).map(|&(owner, _)| owner))
                    .flatten()
                    .filter(|&owner| self.owner_matches_current(owner));
                let owner = from_object.or_else(|| self.non_system_owner(header_pid, ttid));
                if file_key != 0
                    && let Some(owner) = owner
                {
                    self.bind_file_key(file_key, owner);
                }
                if close_object && file_object != 0 {
                    self.file_objects.remove(&file_object);
                }
            }
            Event::FileDelete { file_key } => {
                self.file_keys.remove(&file_key);
            }
            Event::NetRecv { pid, bytes } => {
                let entry = self.net.entry(pid).or_insert_with(|| PidCounter::new(now));
                entry.a = entry.a.saturating_add(bytes);
                entry.touched = now;
                if self.net.len() > self.max_pids {
                    evict_pids(&mut self.net, &self.exited, self.max_pids);
                }
            }
            Event::NetSend { pid, bytes } => {
                let entry = self.net.entry(pid).or_insert_with(|| PidCounter::new(now));
                entry.b = entry.b.saturating_add(bytes);
                entry.touched = now;
                if self.net.len() > self.max_pids {
                    evict_pids(&mut self.net, &self.exited, self.max_pids);
                }
            }
            Event::ProcessStart { pid } => {
                // Reused PID: start clean and bump its monotonic lifetime generation so clients
                // can tell this process apart from an earlier occupant of the same PID.
                self.net.remove(&pid);
                self.disk.remove(&pid);
                self.exited.remove(&pid);
                self.next_pid_gen = self.next_pid_gen.wrapping_add(1).max(1);
                self.pid_gen.insert(pid, self.next_pid_gen);
            }
            Event::ProcessEnd { pid } => {
                self.exited.insert(pid, now);
                if self.exited.len() > 256 {
                    self.prune(now);
                }
            }
            Event::ProcessDcStart { pid } => {
                self.exited.remove(&pid);
            }
            Event::ThreadStart { pid, tid } => {
                self.unknown_tids.remove(&tid);
                if self.threads.len() >= MAX_THREADS {
                    self.threads.retain(|_, p| !self.exited.contains_key(p));
                    if self.threads.len() >= MAX_THREADS {
                        self.threads.clear();
                    }
                }
                self.threads.insert(tid, pid);
            }
            Event::ThreadEnd { tid } => {
                self.threads.remove(&tid);
                self.unknown_tids.remove(&tid);
            }
        }
    }

    fn current_pid_gen(&self, pid: u32) -> u64 {
        self.pid_gen.get(&pid).copied().unwrap_or(0)
    }

    fn owner_matches_current(&self, owner: PidOwner) -> bool {
        self.current_pid_gen(owner.pid) == owner.pid_gen
    }

    fn non_system_owner(&self, header_pid: u32, ttid: Option<u32>) -> Option<PidOwner> {
        let pid = if valid_pid(header_pid) && header_pid != SYSTEM_PID {
            Some(header_pid)
        } else {
            ttid.and_then(|t| self.threads.get(&t).copied())
                .filter(|&p| valid_pid(p) && p != SYSTEM_PID)
        }?;
        Some(PidOwner {
            pid,
            pid_gen: self.current_pid_gen(pid),
        })
    }

    fn bind_file_key(&mut self, file_key: u64, owner: PidOwner) {
        self.file_seq = self.file_seq.wrapping_add(1);
        let seq = self.file_seq;
        if let Some((existing, last_seq)) = self.file_keys.get_mut(&file_key) {
            *last_seq = seq;
            if *existing != FileKeyOwner::Single(owner) {
                *existing = FileKeyOwner::Ambiguous;
            }
            return;
        }
        if self.file_keys.len() >= self.max_file_keys {
            evict_by_seq(&mut self.file_keys, self.max_file_keys);
        }
        self.file_keys
            .insert(file_key, (FileKeyOwner::Single(owner), seq));
    }

    fn resolve_disk_pid(
        &mut self,
        issuing_tid: Option<u32>,
        file_key: u64,
        header_pid: u32,
        header_tid: u32,
        resolve_tid: impl FnOnce(u32) -> Option<u32>,
    ) -> Option<u32> {
        let mut resolved = if let Some(tid) = issuing_tid {
            if let Some(&pid) = self.threads.get(&tid) {
                Some(pid)
            } else if self.unknown_tids.contains(&tid) {
                None
            } else if let Some(pid) = resolve_tid(tid).filter(|&p| valid_pid(p)) {
                if self.threads.len() < MAX_THREADS {
                    self.threads.insert(tid, pid);
                }
                Some(pid)
            } else {
                if self.unknown_tids.len() >= MAX_UNKNOWN_TIDS {
                    self.unknown_tids.clear();
                }
                self.unknown_tids.insert(tid);
                // Do NOT fall back to `header_pid` when `issuing_tid` was present and unresolved:
                // disk completions fire in DPC/arbitrary thread context, so `header_pid` would
                // blame whichever unrelated process was interrupted.
                None
            }
        } else {
            // Older v2 event without `IssuingThreadId`.
            let from_header_tid = (header_tid != 0 && header_tid != u32::MAX)
                .then(|| self.threads.get(&header_tid).copied())
                .flatten();
            from_header_tid.or_else(|| valid_pid(header_pid).then_some(header_pid))
        };

        // Buffered writes flushed asynchronously by Cache Manager lazy-writer threads run under
        // System (PID 4); when `IssuingThreadId` resolves to System or is unresolved, look up
        // `DiskIo`'s `file_key` (offset 24) and attribute it only when a single non-System owner
        // is known for that file AND its `pid_gen` still matches (preventing a reused PID from
        // inheriting an exited process's delayed flush).
        if (resolved.is_none() || resolved == Some(SYSTEM_PID))
            && file_key != 0
            && let Some(&(FileKeyOwner::Single(owner), _)) = self.file_keys.get(&file_key)
            && self.owner_matches_current(owner)
        {
            resolved = Some(owner.pid);
        }

        resolved.filter(|&p| valid_pid(p))
    }

    /// Drops exited PIDs past their retention window and enforces hard size bounds.
    pub fn prune(&mut self, now: Instant) {
        let mut stale = Vec::new();
        self.exited.retain(|&pid, ended| {
            let expired = now.saturating_duration_since(*ended) >= EXITED_RETENTION;
            if expired {
                stale.push(pid);
            }
            !expired
        });
        if !stale.is_empty() {
            let mut stale_owners = HashSet::with_capacity(stale.len());
            for pid in stale {
                let pid_gen = self.current_pid_gen(pid);
                stale_owners.insert((pid, pid_gen));
                self.net.remove(&pid);
                self.disk.remove(&pid);
                self.pid_gen.remove(&pid);
            }
            self.file_objects
                .retain(|_, (owner, _)| !stale_owners.contains(&(owner.pid, owner.pid_gen)));
            self.file_keys.retain(|_, (owner, _)| {
                !matches!(owner, FileKeyOwner::Single(o) if stale_owners.contains(&(o.pid, o.pid_gen)))
            });
        }
        if self.net.len() > self.max_pids {
            evict_pids(&mut self.net, &self.exited, self.max_pids);
        }
        if self.disk.len() > self.max_pids {
            evict_pids(&mut self.disk, &self.exited, self.max_pids);
        }
        // Keep `pid_gen` bounded under the hard cap while preserving non-exited PIDs and any PID
        // with retained counters; `next_pid_gen` is globally monotonic so a future `ProcessStart`
        // still receives a strictly larger generation.
        let pid_gen_cap = self.max_pids.saturating_mul(2);
        if self.pid_gen.len() > pid_gen_cap {
            self.pid_gen.retain(|pid, _| {
                !self.exited.contains_key(pid)
                    || self.net.contains_key(pid)
                    || self.disk.contains_key(pid)
            });
            if self.pid_gen.len() > pid_gen_cap {
                let mut evictable: Vec<(u64, u32)> = self
                    .pid_gen
                    .iter()
                    .filter(|&(&pid, _)| {
                        !self.net.contains_key(&pid) && !self.disk.contains_key(&pid)
                    })
                    .map(|(&pid, &g)| (g, pid))
                    .collect();
                evictable.sort_unstable();
                let drop_count = self.pid_gen.len().saturating_sub(pid_gen_cap);
                for &(_, pid) in evictable.iter().take(drop_count) {
                    self.pid_gen.remove(&pid);
                }
            }
        }
    }

    /// Builds a protocol-1 [`Counters`] snapshot ready to write to a named pipe client.
    pub fn snapshot(&mut self, version: &str, now: Instant) -> Counters {
        self.prune(now);
        Counters {
            version: version.into(),
            generation: Some(self.generation),
            groups: HashMap::new(),
            processes: self
                .net
                .iter()
                .map(|(&pid, c)| ((0, pid), c.bytes()))
                .collect(),
            disk: Some(self.disk.iter().map(|(&pid, c)| (pid, c.bytes())).collect()),
            pid_gen: self.pid_gen.clone(),
            cached: false,
        }
    }
}

fn valid_pid(pid: u32) -> bool {
    pid != 0 && pid != u32::MAX
}

/// Drops exited entries first, then evicts the stalest entries by `touched` timestamp so the map
/// never grows past `limit` even if `ProcessEnd` events were dropped.
fn evict_pids(map: &mut HashMap<u32, PidCounter>, exited: &HashMap<u32, Instant>, limit: usize) {
    map.retain(|pid, _| !exited.contains_key(pid));
    if map.len() <= limit {
        return;
    }
    let target = limit.saturating_sub((limit / 8).max(1));
    let drop_count = map.len().saturating_sub(target);
    let mut by_age: Vec<(Instant, u32)> = map.iter().map(|(&pid, c)| (c.touched, pid)).collect();
    by_age.sort_unstable_by_key(|&(touched, _)| touched);
    for (_, pid) in by_age.into_iter().take(drop_count) {
        map.remove(&pid);
    }
}

fn evict_by_seq<V>(map: &mut HashMap<u64, (V, u64)>, limit: usize) {
    let target = limit.saturating_sub((limit / 8).max(1));
    let drop_count = map.len().saturating_sub(target);
    let mut by_seq: Vec<(u64, u64)> = map.iter().map(|(&key, &(_, seq))| (seq, key)).collect();
    by_seq.sort_unstable_by_key(|&(seq, _)| seq);
    for (_, key) in by_seq.into_iter().take(drop_count) {
        map.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn disk_payload_64(transfer_size: u32, file_key: u64, issuing_tid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 52];
        buf[8..12].copy_from_slice(&transfer_size.to_le_bytes());
        buf[24..32].copy_from_slice(&file_key.to_le_bytes());
        buf[48..52].copy_from_slice(&issuing_tid.to_le_bytes());
        buf
    }

    fn disk_payload_32(transfer_size: u32, file_key: u32, issuing_tid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 44];
        buf[8..12].copy_from_slice(&transfer_size.to_le_bytes());
        buf[24..28].copy_from_slice(&file_key.to_le_bytes());
        buf[40..44].copy_from_slice(&issuing_tid.to_le_bytes());
        buf
    }

    fn put_ptr(buf: &mut [u8], offset: usize, ptr: usize, val: u64) {
        if ptr == 8 {
            buf[offset..offset + 8].copy_from_slice(&val.to_le_bytes());
        } else {
            buf[offset..offset + 4].copy_from_slice(&(val as u32).to_le_bytes());
        }
    }

    fn file_create_payload(version: u8, ptr: usize, irp: u64, fo: u64, ttid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 3 * ptr + 4];
        put_ptr(&mut buf, 0, ptr, irp);
        if version == 2 {
            put_ptr(&mut buf, ptr, ptr, u64::from(ttid));
            put_ptr(&mut buf, 2 * ptr, ptr, fo);
        } else {
            put_ptr(&mut buf, ptr, ptr, fo);
            buf[2 * ptr..2 * ptr + 4].copy_from_slice(&ttid.to_le_bytes());
        }
        buf
    }

    fn file_simple_payload(
        version: u8,
        ptr: usize,
        irp: u64,
        fo: u64,
        fk: u64,
        ttid: u32,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; 4 * ptr + 4];
        put_ptr(&mut buf, 0, ptr, irp);
        if version == 2 {
            put_ptr(&mut buf, ptr, ptr, u64::from(ttid));
            put_ptr(&mut buf, 2 * ptr, ptr, fo);
            put_ptr(&mut buf, 3 * ptr, ptr, fk);
        } else {
            put_ptr(&mut buf, ptr, ptr, fo);
            put_ptr(&mut buf, 2 * ptr, ptr, fk);
            buf[3 * ptr..3 * ptr + 4].copy_from_slice(&ttid.to_le_bytes());
        }
        buf
    }

    fn file_rw_payload(version: u8, ptr: usize, irp: u64, fo: u64, fk: u64, ttid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 8 + 4 * ptr + 4];
        buf[0..8].copy_from_slice(&0x1000u64.to_le_bytes()); // Offset
        put_ptr(&mut buf, 8, ptr, irp);
        if version == 2 {
            put_ptr(&mut buf, 8 + ptr, ptr, u64::from(ttid));
            put_ptr(&mut buf, 8 + 2 * ptr, ptr, fo);
            put_ptr(&mut buf, 8 + 3 * ptr, ptr, fk);
        } else {
            put_ptr(&mut buf, 8 + ptr, ptr, fo);
            put_ptr(&mut buf, 8 + 2 * ptr, ptr, fk);
            buf[8 + 3 * ptr..8 + 3 * ptr + 4].copy_from_slice(&ttid.to_le_bytes());
        }
        buf
    }

    fn net_v4_payload(pid: u32, size: u32, daddr: [u8; 4], saddr: [u8; 4]) -> Vec<u8> {
        let mut buf = vec![0u8; 24];
        buf[0..4].copy_from_slice(&pid.to_le_bytes());
        buf[4..8].copy_from_slice(&size.to_le_bytes());
        buf[8..12].copy_from_slice(&daddr);
        buf[12..16].copy_from_slice(&saddr);
        buf
    }

    fn net_v6_payload(pid: u32, size: u32, daddr: Ipv6Addr, saddr: Ipv6Addr) -> Vec<u8> {
        let mut buf = vec![0u8; 48];
        buf[0..4].copy_from_slice(&pid.to_le_bytes());
        buf[4..8].copy_from_slice(&size.to_le_bytes());
        buf[8..24].copy_from_slice(&daddr.octets());
        buf[24..40].copy_from_slice(&saddr.octets());
        buf
    }

    #[test]
    fn parses_disk_and_file_io_v2_and_v3_on_both_64_and_32_bit() {
        let fk64 = 0xffff_8000_aaaa_bbbbu64;
        let read = disk_payload_64(65_536, fk64, 777);
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_READ, 3, 8, &read),
            Some(Event::DiskRead {
                issuing_tid: Some(777),
                file_key: fk64,
                bytes: 65_536,
            })
        );
        let write = disk_payload_32(4096, 0x8000_1234, 888);
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_WRITE, 3, 4, &write),
            Some(Event::DiskWrite {
                issuing_tid: Some(888),
                file_key: 0x8000_1234,
                bytes: 4096,
            })
        );
        // Older v2 payload without IssuingThreadId still parses bytes and FileKey.
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_READ, 2, 8, &read[..48]),
            Some(Event::DiskRead {
                issuing_tid: None,
                file_key: fk64,
                bytes: 65_536,
            })
        );
        assert_eq!(
            parse_event(
                DISK_IO_GUID,
                OPCODE_DISK_READ,
                3,
                8,
                &disk_payload_64(0, fk64, 777)
            ),
            None
        );

        // Distinct non-zero values for every field to catch any offset swap across v2/v3 & x64/x86.
        for (version, ptr, irp, fo, fk, ttid) in [
            (
                2u8,
                8usize,
                0xffff_1111_0000_0001u64,
                0xffff_2222_0000_0002u64,
                0xffff_3333_0000_0003u64,
                701u32,
            ),
            (
                3,
                8,
                0xffff_1111_0000_0011,
                0xffff_2222_0000_0022,
                0xffff_3333_0000_0033,
                702,
            ),
            (2, 4, 0x1111_0001, 0x2222_0002, 0x3333_0003, 703),
            (3, 4, 0x1111_0011, 0x2222_0022, 0x3333_0033, 704),
        ] {
            let create = file_create_payload(version, ptr, irp, fo, ttid);
            assert_eq!(
                parse_event(FILE_IO_GUID, OPCODE_FILE_CREATE, version, ptr, &create),
                Some(Event::FileCreate {
                    file_object: fo,
                    ttid: Some(ttid),
                })
            );

            let cleanup = file_simple_payload(version, ptr, irp, fo, fk, ttid);
            assert_eq!(
                parse_event(FILE_IO_GUID, OPCODE_FILE_CLEANUP, version, ptr, &cleanup),
                Some(Event::FileBindKey {
                    file_object: fo,
                    file_key: fk,
                    ttid: Some(ttid),
                    close_object: false,
                })
            );
            assert_eq!(
                parse_event(FILE_IO_GUID, OPCODE_FILE_CLOSE, version, ptr, &cleanup),
                Some(Event::FileBindKey {
                    file_object: fo,
                    file_key: fk,
                    ttid: Some(ttid),
                    close_object: true,
                })
            );

            let rw = file_rw_payload(version, ptr, irp, fo, fk, ttid);
            assert_eq!(
                parse_event(FILE_IO_GUID, OPCODE_FILE_WRITE, version, ptr, &rw),
                Some(Event::FileBindKey {
                    file_object: fo,
                    file_key: fk,
                    ttid: Some(ttid),
                    close_object: false,
                })
            );

            let mut del = vec![0u8; ptr + 4];
            put_ptr(&mut del, 0, ptr, fk);
            assert_eq!(
                parse_event(FILE_IO_GUID, OPCODE_FILE_DELETE, version, ptr, &del),
                Some(Event::FileDelete { file_key: fk })
            );
        }

        // Unknown FileIo versions are ignored.
        let v3 = file_create_payload(3, 8, 1, 2, 3);
        assert_eq!(
            parse_event(FILE_IO_GUID, OPCODE_FILE_CREATE, 1, 8, &v3),
            None
        );
        assert_eq!(
            parse_event(FILE_IO_GUID, OPCODE_FILE_CREATE, 4, 8, &v3),
            None
        );
    }

    #[test]
    fn parses_tcp_and_udp_and_filters_loopback() {
        let remote = [93, 184, 216, 34];
        let local = [192, 168, 1, 10];
        let lo = [127, 0, 0, 1];
        let lo2 = [127, 0, 1, 1];

        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_SEND_V4,
                2,
                8,
                &net_v4_payload(42, 1200, remote, local)
            ),
            Some(Event::NetSend {
                pid: 42,
                bytes: 1200
            })
        );
        assert_eq!(
            parse_event(
                UDPIP_GUID,
                OPCODE_NET_RECV_V4,
                2,
                8,
                &net_v4_payload(42, 512, local, remote)
            ),
            Some(Event::NetRecv {
                pid: 42,
                bytes: 512
            })
        );

        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_SEND_V4,
                2,
                8,
                &net_v4_payload(42, 1200, lo, lo)
            ),
            None
        );
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_RECV_V4,
                2,
                8,
                &net_v4_payload(42, 1200, local, lo2)
            ),
            None
        );
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_SEND_V4,
                2,
                8,
                &net_v4_payload(42, 1200, local, local)
            ),
            None
        );

        let v6_remote: Ipv6Addr = "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap();
        let v6_local: Ipv6Addr = "fe80::1".parse().unwrap();
        let v6_mapped_lo: Ipv6Addr = "::ffff:127.0.0.1".parse().unwrap();
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_RECV_V6,
                2,
                8,
                &net_v6_payload(99, 8000, v6_local, v6_remote)
            ),
            Some(Event::NetRecv {
                pid: 99,
                bytes: 8000
            })
        );
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_SEND_V6,
                2,
                8,
                &net_v6_payload(99, 8000, Ipv6Addr::LOCALHOST, Ipv6Addr::LOCALHOST)
            ),
            None
        );
        assert_eq!(
            parse_event(
                UDPIP_GUID,
                OPCODE_NET_SEND_V6,
                2,
                8,
                &net_v6_payload(99, 8000, v6_mapped_lo, v6_local)
            ),
            None
        );
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                12,
                2,
                8,
                &net_v4_payload(42, 1200, remote, local)
            ),
            None
        );
        assert_eq!(
            parse_event(TCPIP_GUID, OPCODE_NET_SEND_V4, 2, 8, &[0u8; 10]),
            None
        );
    }

    #[test]
    fn parses_process_and_thread_records_for_both_pointer_sizes() {
        let mut p64 = vec![0u8; 16];
        p64[8..12].copy_from_slice(&1234u32.to_le_bytes());
        assert_eq!(
            parse_event(PROCESS_GUID, OPCODE_START, 4, 8, &p64),
            Some(Event::ProcessStart { pid: 1234 })
        );
        assert_eq!(
            parse_event(PROCESS_GUID, OPCODE_END, 4, 8, &p64),
            Some(Event::ProcessEnd { pid: 1234 })
        );

        let mut p32 = vec![0u8; 12];
        p32[4..8].copy_from_slice(&5678u32.to_le_bytes());
        assert_eq!(
            parse_event(PROCESS_GUID, OPCODE_START, 4, 4, &p32),
            Some(Event::ProcessStart { pid: 5678 })
        );

        let mut th = vec![0u8; 16];
        th[0..4].copy_from_slice(&1234u32.to_le_bytes());
        th[4..8].copy_from_slice(&9001u32.to_le_bytes());
        assert_eq!(
            parse_event(THREAD_GUID, OPCODE_DC_START, 3, 8, &th),
            Some(Event::ThreadStart {
                pid: 1234,
                tid: 9001
            })
        );
        assert_eq!(
            parse_event(THREAD_GUID, OPCODE_END, 3, 8, &th),
            Some(Event::ThreadEnd { tid: 9001 })
        );
    }

    #[test]
    fn two_step_file_object_to_file_key_attributes_post_close_lazy_writer_and_handles_ambiguity() {
        let t0 = Instant::now();
        let mut store = Store::new(77);
        let no_os = |_| None;

        // Distinct per-open FileObject and per-file FileKey pointers.
        let file_obj = 0xffff_1000_0000_0001u64;
        let file_key = 0xffff_2000_0000_9999u64;
        let shared_obj1 = 0xffff_1000_0000_0002u64;
        let shared_obj2 = 0xffff_1000_0000_0003u64;
        let shared_key = 0xffff_2000_0000_8888u64;

        // System lazy-writer thread 44 belongs to PID 4.
        store.apply(Event::ThreadStart { pid: 4, tid: 44 }, 0, 0, t0, no_os);

        // App PID 300 opens `file_obj`, writes and closes it (binding `file_key` -> PID 300 and
        // removing `file_obj` while keeping `file_key` alive for deferred Cache Manager flushes).
        store.apply(
            Event::FileCreate {
                file_object: file_obj,
                ttid: None,
            },
            300,
            0,
            t0,
            no_os,
        );
        store.apply(
            Event::FileBindKey {
                file_object: file_obj,
                file_key,
                ttid: None,
                close_object: true,
            },
            4, // Close often fires in arbitrary context, so owner comes from `file_objects[file_obj]`.
            0,
            t0,
            no_os,
        );
        // Post-close Cache Manager lazy-writer flush on `file_key` -> attributed to PID 300!
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(44),
                file_key,
                bytes: 65_536,
            },
            4,
            44,
            t0,
            no_os,
        );

        // Direct I/O from another app (PID 400, thread 401) on `file_key` still credits PID 400.
        store.apply(Event::ThreadStart { pid: 400, tid: 401 }, 0, 0, t0, no_os);
        store.apply(
            Event::DiskRead {
                issuing_tid: Some(401),
                file_key,
                bytes: 4096,
            },
            u32::MAX,
            0,
            t0,
            no_os,
        );

        // FileDelete removes `file_key`: subsequent System writes on it stay on PID 4.
        store.apply(Event::FileDelete { file_key }, 4, 0, t0, no_os);
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(44),
                file_key,
                bytes: 8192,
            },
            4,
            44,
            t0,
            no_os,
        );

        // Shared file written by two distinct apps (PID 300 and PID 400): marked Ambiguous so
        // System lazy-writer flushes stay on PID 4 instead of miscrediting either app.
        store.apply(
            Event::FileCreate {
                file_object: shared_obj1,
                ttid: None,
            },
            300,
            0,
            t0,
            no_os,
        );
        store.apply(
            Event::FileBindKey {
                file_object: shared_obj1,
                file_key: shared_key,
                ttid: None,
                close_object: false,
            },
            300,
            0,
            t0,
            no_os,
        );
        store.apply(
            Event::FileCreate {
                file_object: shared_obj2,
                ttid: None,
            },
            400,
            0,
            t0,
            no_os,
        );
        store.apply(
            Event::FileBindKey {
                file_object: shared_obj2,
                file_key: shared_key,
                ttid: None,
                close_object: false,
            },
            400,
            0,
            t0,
            no_os,
        );
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(44),
                file_key: shared_key,
                bytes: 16_384,
            },
            4,
            44,
            t0,
            no_os,
        );

        // Unresolved Some(issuing_tid) must NOT fall back to random DPC header_pid (999),
        // and its negative OS lookup must be cached after the first miss.
        let lookups = Cell::new(0u32);
        for _ in 0..3 {
            store.apply(
                Event::DiskRead {
                    issuing_tid: Some(8888),
                    file_key: 0,
                    bytes: 4096,
                },
                999,
                0,
                t0,
                |_| {
                    lookups.set(lookups.get() + 1);
                    None
                },
            );
        }
        assert_eq!(lookups.get(), 1);

        let snap = store.snapshot("0.3.0", t0);
        let disk = snap.disk.unwrap();
        assert_eq!(disk.get(&300), Some(&(0, 65_536)));
        assert_eq!(disk.get(&400), Some(&(4096, 0)));
        assert_eq!(disk.get(&4), Some(&(0, 8192 + 16_384)));
        assert!(!disk.contains_key(&999));
    }

    #[test]
    fn store_tracks_pid_gen_handles_pruning_and_hard_pid_cap() {
        let t0 = Instant::now();
        let mut store = Store::with_limits(77, 4, 4, 4);
        let no_os = |_| None;

        // PID 100 starts, transfers data, exits -> kept briefly with its pid_gen, then pruned.
        store.apply(Event::ProcessStart { pid: 100 }, 100, 0, t0, no_os);
        store.apply(
            Event::NetRecv {
                pid: 100,
                bytes: 1500,
            },
            100,
            0,
            t0,
            no_os,
        );
        let s1 = store.snapshot("0.3.0", t0);
        let g1 = s1.pid_gen[&100];
        assert!(g1 > 0);

        store.apply(Event::ProcessEnd { pid: 100 }, 100, 0, t0, no_os);
        assert_eq!(
            store
                .snapshot("0.3.0", t0 + Duration::from_secs(2))
                .processes
                .get(&(0, 100)),
            Some(&(1500, 0))
        );
        assert!(
            !store
                .snapshot("0.3.0", t0 + EXITED_RETENTION)
                .processes
                .contains_key(&(0, 100))
        );

        // PID 100 reused -> ProcessStart resets counters and bumps pid_gen strictly higher.
        store.apply(Event::ProcessStart { pid: 100 }, 100, 0, t0, no_os);
        store.apply(
            Event::NetRecv {
                pid: 100,
                bytes: 200,
            },
            100,
            0,
            t0,
            no_os,
        );
        let s2 = store.snapshot("0.3.0", t0);
        assert!(s2.pid_gen[&100] > g1);
        assert_eq!(s2.processes.get(&(0, 100)), Some(&(200, 0)));

        // Hard MAX_PIDS cap evicts oldest entries even if no ProcessEnd ever arrived.
        for i in 1..=6u32 {
            store.apply(
                Event::NetSend {
                    pid: i,
                    bytes: u64::from(i) * 100,
                },
                i,
                0,
                t0 + Duration::from_secs(u64::from(i)),
                no_os,
            );
        }
        let snap = store.snapshot("0.3.0", t0 + Duration::from_secs(10));
        assert!(snap.processes.len() <= 4);
        assert!(!snap.processes.contains_key(&(0, 1)));
        assert!(snap.processes.contains_key(&(0, 6)));
    }

    #[test]
    fn snapshot_emits_pid_gen_for_zero_io_pids_and_prunes_after_exit() {
        let t0 = Instant::now();
        let mut store = Store::new(1);
        let no_os = |_| None;

        // PID 500 starts with no disk or network activity yet: snapshot must still emit its
        // pid_gen so clients record the true generation before its first I/O arrives.
        store.apply(Event::ProcessStart { pid: 500 }, 500, 0, t0, no_os);
        let s1 = store.snapshot("0.3.0", t0);
        assert!(s1.pid_gen.get(&500).copied().unwrap_or(0) > 0);
        assert!(!s1.processes.contains_key(&(0, 500)));
        assert!(!s1.disk.as_ref().unwrap().contains_key(&500));

        // After exit and retention expiry, pid_gen is pruned too.
        store.apply(Event::ProcessEnd { pid: 500 }, 500, 0, t0, no_os);
        assert!(
            store
                .snapshot("0.3.0", t0 + Duration::from_secs(2))
                .pid_gen
                .contains_key(&500)
        );
        assert!(
            !store
                .snapshot("0.3.0", t0 + EXITED_RETENTION)
                .pid_gen
                .contains_key(&500)
        );
    }

    #[test]
    fn delayed_system_flush_after_pid_reuse_does_not_credit_new_process() {
        let t0 = Instant::now();
        let mut store = Store::new(1);
        let no_os = |_| None;
        let obj_a = 0xffff_b000_0000_1111u64;
        let key_a = 0xffff_c000_0000_2222u64;

        // System thread 44 -> PID 4.
        store.apply(Event::ThreadStart { pid: 4, tid: 44 }, 4, 44, t0, no_os);

        // App A starts on PID 700, creates and writes a file, closes it, and exits.
        store.apply(Event::ProcessStart { pid: 700 }, 700, 0, t0, no_os);
        store.apply(
            Event::FileCreate {
                file_object: obj_a,
                ttid: None,
            },
            700,
            0,
            t0,
            no_os,
        );
        store.apply(
            Event::FileBindKey {
                file_object: obj_a,
                file_key: key_a,
                ttid: None,
                close_object: true,
            },
            700,
            0,
            t0,
            no_os,
        );
        store.apply(Event::ProcessEnd { pid: 700 }, 700, 0, t0, no_os);

        // Post-exit lazy-writer flush BEFORE PID 700 is reused still attributes to A's retained
        // counter (same pid_gen).
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(44),
                file_key: key_a,
                bytes: 4096,
            },
            4,
            44,
            t0 + Duration::from_secs(1),
            no_os,
        );
        let s1 = store.snapshot("0.3.0", t0 + Duration::from_secs(1));
        assert_eq!(s1.disk.as_ref().unwrap().get(&700), Some(&(0, 4096)));

        // App B reuses PID 700 (`ProcessStart` bumps pid_gen and clears counters).
        store.apply(
            Event::ProcessStart { pid: 700 },
            700,
            0,
            t0 + Duration::from_secs(2),
            no_os,
        );
        // Delayed System flush on A's FileKey must NOT be credited to B; it stays on System (4).
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(44),
                file_key: key_a,
                bytes: 65_536,
            },
            4,
            44,
            t0 + Duration::from_secs(3),
            no_os,
        );
        let s2 = store.snapshot("0.3.0", t0 + Duration::from_secs(3));
        let disk = s2.disk.as_ref().unwrap();
        assert!(!disk.contains_key(&700));
        assert_eq!(disk.get(&4), Some(&(0, 65_536)));
    }
}
