//! Pure-Rust parser for Windows kernel ETW MOF event payloads (`DiskIo`, `FileIo`, `TcpIp`,
//! `UdpIp`, `Process`, `Thread`) and the in-memory per-PID counter store.
//!
//! Built on Windows and in tests everywhere so event decoding, loopback filtering, thread-to-PID
//! and `FileObject` attribution, PID reuse and map bounds are tested on both Linux and Windows CI.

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

/// `FileIo` opcodes (`FileIo_Create` and `FileIo_SimpleOp` Close).
pub const OPCODE_FILE_CREATE: u8 = 64;
pub const OPCODE_FILE_CLOSE: u8 = 66;

/// Opcodes shared by `Process` and `Thread`.
pub const OPCODE_START: u8 = 1;
pub const OPCODE_END: u8 = 2;
pub const OPCODE_DC_START: u8 = 3;

/// Windows `System` process PID (Cache Manager lazy writers run here).
const SYSTEM_PID: u32 = 4;

/// Keep an exited PID's final counters briefly so a refresh right after exit still sees them,
/// then drop them so long-running service memory stays bounded.
const EXITED_RETENTION: Duration = Duration::from_secs(15);
/// Hard bounds so long-running service memory stays capped even if ETW drops end/close events.
const MAX_PIDS: usize = 16_384;
const MAX_THREADS: usize = 65_536;
const MAX_FILE_OBJECTS: usize = 65_536;
const MAX_UNKNOWN_TIDS: usize = 4_096;

/// One decoded kernel ETW event of interest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    DiskRead {
        issuing_tid: Option<u32>,
        file_object: u64,
        bytes: u64,
    },
    DiskWrite {
        issuing_tid: Option<u32>,
        file_object: u64,
        bytes: u64,
    },
    FileCreate {
        file_object: u64,
        ttid: Option<u32>,
    },
    FileClose {
        file_object: u64,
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

/// Decodes one raw kernel ETW event payload. `pointer_size` is 8 on 64-bit events
/// (`EVENT_HEADER_FLAG_64_BIT_HEADER`) and 4 on 32-bit events.
///
/// Returns `None` for events we don't track, loopback traffic, zero-byte transfers, or truncated
/// payloads.
pub fn parse_event(provider: u128, opcode: u8, pointer_size: usize, data: &[u8]) -> Option<Event> {
    if pointer_size != 4 && pointer_size != 8 {
        return None;
    }
    match provider {
        DISK_IO_GUID => parse_disk(opcode, pointer_size, data),
        FILE_IO_GUID => parse_file_io(opcode, pointer_size, data),
        TCPIP_GUID | UDPIP_GUID => parse_net(opcode, data),
        PROCESS_GUID => parse_process(opcode, pointer_size, data),
        THREAD_GUID => parse_thread(opcode, data),
        _ => None,
    }
}

/// `DiskIo_TypeGroup1` (opcodes 10 Read, 11 Write):
/// `DiskNumber(4), IrpFlags(4), TransferSize(4), Reserved(4), ByteOffset(8), FileObject(ptr),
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
    let file_object = ptr_le(data, 24, ptr).unwrap_or(0);
    let tid_offset = 24 + 2 * ptr + 8;
    let issuing_tid = u32_le(data, tid_offset).filter(|&t| t != 0 && t != u32::MAX);
    Some(if is_write {
        Event::DiskWrite {
            issuing_tid,
            file_object,
            bytes,
        }
    } else {
        Event::DiskRead {
            issuing_tid,
            file_object,
            bytes,
        }
    })
}

/// `FileIo_Create` (opcode 64) and `FileIo_SimpleOp` Close (opcode 66) share the same leading
/// pointer-sized fields: `IrpPtr(ptr), TTID(ptr), FileObject(ptr), ...`.
fn parse_file_io(opcode: u8, ptr: usize, data: &[u8]) -> Option<Event> {
    match opcode {
        OPCODE_FILE_CREATE => {
            let file_object = ptr_le(data, 2 * ptr, ptr)?;
            if file_object == 0 {
                return None;
            }
            let ttid = ptr_le(data, ptr, ptr)
                .map(|v| v as u32)
                .filter(|&t| t != 0 && t != u32::MAX);
            Some(Event::FileCreate { file_object, ttid })
        }
        OPCODE_FILE_CLOSE => {
            let file_object = ptr_le(data, 2 * ptr, ptr)?;
            if file_object == 0 {
                return None;
            }
            Some(Event::FileClose { file_object })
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

/// Cumulative per-PID disk and network counters maintained by the ETW consumer thread.
pub struct Store {
    generation: u64,
    max_pids: usize,
    max_file_objects: usize,
    /// `(rx, tx)` bytes per PID, with last activity time for hard-cap eviction.
    net: HashMap<u32, PidCounter>,
    /// `(read, write)` bytes per PID, with last activity time for hard-cap eviction.
    disk: HashMap<u32, PidCounter>,
    /// Live thread-to-process map (`tid -> pid`) for `DiskIo`'s `IssuingThreadId`.
    threads: HashMap<u32, u32>,
    /// Bounded negative cache of dead TIDs so `OpenThread` isn't repeated on every event.
    unknown_tids: HashSet<u32>,
    /// `FileObject -> (owner_pid, seq)` from `FileIo` Create/Close, used as a fallback when
    /// `DiskIo`'s `IssuingThreadId` resolves to System (PID 4, lazy writer) or is unresolved.
    file_objects: HashMap<u64, (u32, u64)>,
    file_seq: u64,
    /// PIDs whose `Process End` event arrived, kept briefly for the next refresh.
    exited: HashMap<u32, Instant>,
}

impl Store {
    pub fn new(generation: u64) -> Self {
        Self::with_limits(generation, MAX_PIDS, MAX_FILE_OBJECTS)
    }

    fn with_limits(generation: u64, max_pids: usize, max_file_objects: usize) -> Self {
        Self {
            generation,
            max_pids,
            max_file_objects,
            net: HashMap::new(),
            disk: HashMap::new(),
            threads: HashMap::new(),
            unknown_tids: HashSet::new(),
            file_objects: HashMap::new(),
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
                file_object,
                bytes,
            } => {
                if let Some(pid) = self.resolve_disk_pid(
                    issuing_tid,
                    file_object,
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
                file_object,
                bytes,
            } => {
                if let Some(pid) = self.resolve_disk_pid(
                    issuing_tid,
                    file_object,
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
                let owner = if valid_pid(header_pid) && header_pid != SYSTEM_PID {
                    Some(header_pid)
                } else {
                    ttid.and_then(|t| self.threads.get(&t).copied())
                        .filter(|&p| valid_pid(p) && p != SYSTEM_PID)
                };
                match owner {
                    Some(pid) => {
                        if self.file_objects.len() >= self.max_file_objects
                            && !self.file_objects.contains_key(&file_object)
                        {
                            evict_file_objects(&mut self.file_objects, self.max_file_objects);
                        }
                        self.file_seq = self.file_seq.wrapping_add(1);
                        self.file_objects.insert(file_object, (pid, self.file_seq));
                    }
                    None => {
                        // A System open reusing a `FILE_OBJECT` address must drop any old app owner.
                        self.file_objects.remove(&file_object);
                    }
                }
            }
            Event::FileClose { file_object } => {
                self.file_objects.remove(&file_object);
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
                // Reused PID: start clean so the new process doesn't inherit the old one's totals.
                self.net.remove(&pid);
                self.disk.remove(&pid);
                self.exited.remove(&pid);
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

    fn resolve_disk_pid(
        &mut self,
        issuing_tid: Option<u32>,
        file_object: u64,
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
        // System (PID 4); when `IssuingThreadId` resolves to System or is unresolved, attribute
        // the transfer to the non-System process that opened `file_object` if known.
        if (resolved.is_none() || resolved == Some(SYSTEM_PID))
            && file_object != 0
            && let Some(&(owner_pid, _)) = self.file_objects.get(&file_object)
        {
            resolved = Some(owner_pid);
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
        for pid in stale {
            self.net.remove(&pid);
            self.disk.remove(&pid);
        }
        if self.net.len() > self.max_pids {
            evict_pids(&mut self.net, &self.exited, self.max_pids);
        }
        if self.disk.len() > self.max_pids {
            evict_pids(&mut self.disk, &self.exited, self.max_pids);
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

fn evict_file_objects(map: &mut HashMap<u64, (u32, u64)>, limit: usize) {
    let target = limit.saturating_sub((limit / 8).max(1));
    let drop_count = map.len().saturating_sub(target);
    let mut by_seq: Vec<(u64, u64)> = map.iter().map(|(&fo, &(_, seq))| (seq, fo)).collect();
    by_seq.sort_unstable_by_key(|&(seq, _)| seq);
    for (_, fo) in by_seq.into_iter().take(drop_count) {
        map.remove(&fo);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn disk_payload_64(transfer_size: u32, file_object: u64, issuing_tid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 52];
        buf[8..12].copy_from_slice(&transfer_size.to_le_bytes());
        buf[24..32].copy_from_slice(&file_object.to_le_bytes());
        buf[48..52].copy_from_slice(&issuing_tid.to_le_bytes());
        buf
    }

    fn disk_payload_32(transfer_size: u32, file_object: u32, issuing_tid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 44];
        buf[8..12].copy_from_slice(&transfer_size.to_le_bytes());
        buf[24..28].copy_from_slice(&file_object.to_le_bytes());
        buf[40..44].copy_from_slice(&issuing_tid.to_le_bytes());
        buf
    }

    fn file_io_payload_64(ttid: u64, file_object: u64) -> Vec<u8> {
        let mut buf = vec![0u8; 32];
        // IrpPtr(0..8), TTID(8..16), FileObject(16..24), extra(24..32).
        buf[8..16].copy_from_slice(&ttid.to_le_bytes());
        buf[16..24].copy_from_slice(&file_object.to_le_bytes());
        buf
    }

    fn file_io_payload_32(ttid: u32, file_object: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 16];
        // IrpPtr(0..4), TTID(4..8), FileObject(8..12), extra(12..16).
        buf[4..8].copy_from_slice(&ttid.to_le_bytes());
        buf[8..12].copy_from_slice(&file_object.to_le_bytes());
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
    fn parses_64_and_32_bit_disk_and_file_io_records() {
        let fo64 = 0xffff_8000_1234_5678u64;
        let read = disk_payload_64(65_536, fo64, 777);
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_READ, 8, &read),
            Some(Event::DiskRead {
                issuing_tid: Some(777),
                file_object: fo64,
                bytes: 65_536,
            })
        );
        let write = disk_payload_32(4096, 0x8000_1234, 888);
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_WRITE, 4, &write),
            Some(Event::DiskWrite {
                issuing_tid: Some(888),
                file_object: 0x8000_1234,
                bytes: 4096,
            })
        );
        // Older v2 payload without IssuingThreadId still parses bytes and FileObject.
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_READ, 8, &read[..48]),
            Some(Event::DiskRead {
                issuing_tid: None,
                file_object: fo64,
                bytes: 65_536,
            })
        );
        // Zero-byte transfer or unrelated opcode is ignored.
        assert_eq!(
            parse_event(
                DISK_IO_GUID,
                OPCODE_DISK_READ,
                8,
                &disk_payload_64(0, fo64, 777)
            ),
            None
        );
        assert_eq!(parse_event(DISK_IO_GUID, 14, 8, &read), None);

        // FileIo Create (64) and Close (66) on both 64-bit and 32-bit layouts.
        assert_eq!(
            parse_event(
                FILE_IO_GUID,
                OPCODE_FILE_CREATE,
                8,
                &file_io_payload_64(777, fo64)
            ),
            Some(Event::FileCreate {
                file_object: fo64,
                ttid: Some(777),
            })
        );
        assert_eq!(
            parse_event(
                FILE_IO_GUID,
                OPCODE_FILE_CLOSE,
                8,
                &file_io_payload_64(0, fo64)
            ),
            Some(Event::FileClose { file_object: fo64 })
        );
        assert_eq!(
            parse_event(
                FILE_IO_GUID,
                OPCODE_FILE_CREATE,
                4,
                &file_io_payload_32(888, 0x8000_1234)
            ),
            Some(Event::FileCreate {
                file_object: 0x8000_1234,
                ttid: Some(888),
            })
        );
        assert_eq!(
            parse_event(
                FILE_IO_GUID,
                OPCODE_FILE_CLOSE,
                4,
                &file_io_payload_32(0, 0x8000_1234)
            ),
            Some(Event::FileClose {
                file_object: 0x8000_1234
            })
        );
        // Truncated or zero FileObject is ignored.
        assert_eq!(
            parse_event(FILE_IO_GUID, OPCODE_FILE_CREATE, 8, &[0u8; 20]),
            None
        );
        assert_eq!(
            parse_event(
                FILE_IO_GUID,
                OPCODE_FILE_CREATE,
                8,
                &file_io_payload_64(1, 0)
            ),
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
                8,
                &net_v4_payload(42, 512, local, remote)
            ),
            Some(Event::NetRecv {
                pid: 42,
                bytes: 512
            })
        );

        // IPv4 loopback and self-to-self traffic are excluded.
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_SEND_V4,
                8,
                &net_v4_payload(42, 1200, lo, lo)
            ),
            None
        );
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_RECV_V4,
                8,
                &net_v4_payload(42, 1200, local, lo2)
            ),
            None
        );
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_SEND_V4,
                8,
                &net_v4_payload(42, 1200, local, local)
            ),
            None
        );

        // IPv6 remote counts; ::1 and ::ffff:127.0.0.1 are excluded.
        let v6_remote: Ipv6Addr = "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap();
        let v6_local: Ipv6Addr = "fe80::1".parse().unwrap();
        let v6_mapped_lo: Ipv6Addr = "::ffff:127.0.0.1".parse().unwrap();
        assert_eq!(
            parse_event(
                TCPIP_GUID,
                OPCODE_NET_RECV_V6,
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
                8,
                &net_v6_payload(99, 8000, Ipv6Addr::LOCALHOST, Ipv6Addr::LOCALHOST)
            ),
            None
        );
        assert_eq!(
            parse_event(
                UDPIP_GUID,
                OPCODE_NET_SEND_V6,
                8,
                &net_v6_payload(99, 8000, v6_mapped_lo, v6_local)
            ),
            None
        );

        // Non-data opcodes (Connect=12) and truncated buffers are ignored.
        assert_eq!(
            parse_event(TCPIP_GUID, 12, 8, &net_v4_payload(42, 1200, remote, local)),
            None
        );
        assert_eq!(
            parse_event(TCPIP_GUID, OPCODE_NET_SEND_V4, 8, &[0u8; 10]),
            None
        );
    }

    #[test]
    fn parses_process_and_thread_records_for_both_pointer_sizes() {
        let mut p64 = vec![0u8; 16];
        p64[8..12].copy_from_slice(&1234u32.to_le_bytes());
        assert_eq!(
            parse_event(PROCESS_GUID, OPCODE_START, 8, &p64),
            Some(Event::ProcessStart { pid: 1234 })
        );
        assert_eq!(
            parse_event(PROCESS_GUID, OPCODE_END, 8, &p64),
            Some(Event::ProcessEnd { pid: 1234 })
        );

        let mut p32 = vec![0u8; 12];
        p32[4..8].copy_from_slice(&5678u32.to_le_bytes());
        assert_eq!(
            parse_event(PROCESS_GUID, OPCODE_START, 4, &p32),
            Some(Event::ProcessStart { pid: 5678 })
        );

        let mut th = vec![0u8; 16];
        th[0..4].copy_from_slice(&1234u32.to_le_bytes());
        th[4..8].copy_from_slice(&9001u32.to_le_bytes());
        assert_eq!(
            parse_event(THREAD_GUID, OPCODE_DC_START, 8, &th),
            Some(Event::ThreadStart {
                pid: 1234,
                tid: 9001
            })
        );
        assert_eq!(
            parse_event(THREAD_GUID, OPCODE_END, 8, &th),
            Some(Event::ThreadEnd { tid: 9001 })
        );
    }

    #[test]
    fn file_object_fallback_attributes_system_lazy_writer_and_avoids_dpc_misattribution() {
        let t0 = Instant::now();
        let mut store = Store::new(77);
        let no_os = |_| None;

        // System lazy-writer thread 44 belongs to PID 4; app PID 300 opens FileObject 0xabc.
        store.apply(Event::ThreadStart { pid: 4, tid: 44 }, 0, 0, t0, no_os);
        store.apply(
            Event::FileCreate {
                file_object: 0xabc,
                ttid: None,
            },
            300,
            0,
            t0,
            no_os,
        );
        // Cache Manager flushes buffered write from System thread 44 -> attributed to PID 300!
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(44),
                file_object: 0xabc,
                bytes: 65_536,
            },
            4,
            44,
            t0,
            no_os,
        );

        // Direct I/O from another app (PID 400, thread 401) on the same FileObject keeps PID 400.
        store.apply(Event::ThreadStart { pid: 400, tid: 401 }, 0, 0, t0, no_os);
        store.apply(
            Event::DiskRead {
                issuing_tid: Some(401),
                file_object: 0xabc,
                bytes: 4096,
            },
            u32::MAX,
            0,
            t0,
            no_os,
        );

        // After FileClose, subsequent System writes on 0xabc stay on PID 4, not PID 300.
        store.apply(Event::FileClose { file_object: 0xabc }, 300, 0, t0, no_os);
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(44),
                file_object: 0xabc,
                bytes: 8192,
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
                    file_object: 0,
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
        assert_eq!(disk.get(&4), Some(&(0, 8192)));
        assert!(!disk.contains_key(&999));
    }

    #[test]
    fn store_handles_pid_reuse_pruning_and_hard_pid_cap() {
        let t0 = Instant::now();
        let mut store = Store::with_limits(77, 4, 4);
        let no_os = |_| None;

        // PID 100 exits: kept briefly, pruned after EXITED_RETENTION.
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

        // ProcessStart clears reused PID counters immediately.
        store.apply(Event::ProcessStart { pid: 6 }, 6, 0, t0, no_os);
        assert!(
            !store
                .snapshot("0.3.0", t0 + Duration::from_secs(10))
                .processes
                .contains_key(&(0, 6))
        );
    }
}
