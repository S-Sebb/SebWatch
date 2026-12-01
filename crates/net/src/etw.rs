//! Pure-Rust parser for Windows kernel ETW MOF event payloads (`DiskIo`, `TcpIp`, `UdpIp`,
//! `Process`, `Thread`) and the in-memory per-PID counter store.
//!
//! Built on Windows and in tests everywhere so event decoding, loopback filtering, thread-to-PID
//! attribution and PID reuse are tested on both Linux and Windows CI.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use sebwatch_core::net::{Bytes, Counters};

/// `DiskIoGuid` (`3d6fa8d4-fe05-11d0-9dda-00c04fd7ba7c`).
pub const DISK_IO_GUID: u128 = 0x3d6fa8d4_fe05_11d0_9dda_00c04fd7ba7c;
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

/// Opcodes shared by `Process` and `Thread`.
pub const OPCODE_START: u8 = 1;
pub const OPCODE_END: u8 = 2;
pub const OPCODE_DC_START: u8 = 3;

/// Keep an exited PID's final counters briefly so a refresh right after exit still sees them,
/// then drop them so long-running service memory stays bounded.
const EXITED_RETENTION: Duration = Duration::from_secs(15);
/// Safety caps in case ETW drops end events under extreme load.
const MAX_PIDS: usize = 16_384;
const MAX_THREADS: usize = 65_536;

/// One decoded kernel ETW event of interest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    DiskRead {
        issuing_tid: Option<u32>,
        bytes: u64,
    },
    DiskWrite {
        issuing_tid: Option<u32>,
        bytes: u64,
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
        TCPIP_GUID | UDPIP_GUID => parse_net(opcode, data),
        PROCESS_GUID => parse_process(opcode, pointer_size, data),
        THREAD_GUID => parse_thread(opcode, data),
        _ => None,
    }
}

/// `DiskIo_TypeGroup1` (opcodes 10 Read, 11 Write):
/// `DiskNumber(4), IrpFlags(4), TransferSize(4), Reserved(4), ByteOffset(8), FileObject(ptr),
/// Irp(ptr), HighResResponseTime(8), IssuingThreadId(4)` (IssuingThreadId present from Vista/v3).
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
    let tid_offset = 24 + 2 * ptr + 8;
    let issuing_tid = u32_le(data, tid_offset).filter(|&t| t != 0 && t != u32::MAX);
    Some(if is_write {
        Event::DiskWrite { issuing_tid, bytes }
    } else {
        Event::DiskRead { issuing_tid, bytes }
    })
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

/// Cumulative per-PID disk and network counters maintained by the ETW consumer thread.
pub struct Store {
    generation: u64,
    /// `(rx, tx)` bytes per PID.
    net: HashMap<u32, Bytes>,
    /// `(read, write)` bytes per PID.
    disk: HashMap<u32, Bytes>,
    /// Live thread-to-process map (`tid -> pid`) for `DiskIo`'s `IssuingThreadId`.
    threads: HashMap<u32, u32>,
    /// PIDs whose `Process End` event arrived, kept briefly for the next refresh.
    exited: HashMap<u32, Instant>,
}

impl Store {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            net: HashMap::new(),
            disk: HashMap::new(),
            threads: HashMap::new(),
            exited: HashMap::new(),
        }
    }

    /// Applies one decoded event. `resolve_tid` is an optional OS fallback (`GetProcessIdOfThread`)
    /// called only if a disk event names a thread not yet in the `Thread` map.
    pub fn apply(
        &mut self,
        event: Event,
        header_pid: u32,
        header_tid: u32,
        now: Instant,
        resolve_tid: impl FnOnce(u32) -> Option<u32>,
    ) {
        match event {
            Event::DiskRead { issuing_tid, bytes } => {
                if let Some(pid) =
                    self.resolve_disk_pid(issuing_tid, header_pid, header_tid, resolve_tid)
                {
                    let entry = self.disk.entry(pid).or_default();
                    entry.0 = entry.0.saturating_add(bytes);
                }
            }
            Event::DiskWrite { issuing_tid, bytes } => {
                if let Some(pid) =
                    self.resolve_disk_pid(issuing_tid, header_pid, header_tid, resolve_tid)
                {
                    let entry = self.disk.entry(pid).or_default();
                    entry.1 = entry.1.saturating_add(bytes);
                }
            }
            Event::NetRecv { pid, bytes } => {
                let entry = self.net.entry(pid).or_default();
                entry.0 = entry.0.saturating_add(bytes);
            }
            Event::NetSend { pid, bytes } => {
                let entry = self.net.entry(pid).or_default();
                entry.1 = entry.1.saturating_add(bytes);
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
            }
        }
    }

    fn resolve_disk_pid(
        &mut self,
        issuing_tid: Option<u32>,
        header_pid: u32,
        header_tid: u32,
        resolve_tid: impl FnOnce(u32) -> Option<u32>,
    ) -> Option<u32> {
        let tid = issuing_tid
            .or_else(|| (header_tid != 0 && header_tid != u32::MAX).then_some(header_tid));
        if let Some(tid) = tid {
            if let Some(&pid) = self.threads.get(&tid) {
                return Some(pid);
            }
            if let Some(pid) = resolve_tid(tid).filter(|&p| p != 0 && p != u32::MAX) {
                if self.threads.len() < MAX_THREADS {
                    self.threads.insert(tid, pid);
                }
                return Some(pid);
            }
        }
        (header_pid != 0 && header_pid != u32::MAX).then_some(header_pid)
    }

    /// Drops exited PIDs past their retention window and enforces safety size bounds.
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
        if self.net.len() > MAX_PIDS {
            self.net.retain(|pid, _| !self.exited.contains_key(pid));
        }
        if self.disk.len() > MAX_PIDS {
            self.disk.retain(|pid, _| !self.exited.contains_key(pid));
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
                .map(|(&pid, &bytes)| ((0, pid), bytes))
                .collect(),
            disk: Some(self.disk.clone()),
        }
    }
}

/// Normalizes a `--pipe` CLI argument: a bare name like `sebwatch-test` becomes
/// `\\.\pipe\sebwatch-test`, while a full `\\.\pipe\...` path is kept as-is.
pub fn normalize_pipe_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with(r"\\.\pipe\") {
        name.to_string()
    } else {
        format!(r"\\.\pipe\{}", name.trim_start_matches('\\'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk_payload_64(transfer_size: u32, issuing_tid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 52];
        buf[8..12].copy_from_slice(&transfer_size.to_le_bytes());
        // 64-bit: ByteOffset(16..24), FileObject(24..32), Irp(32..40), HighRes(40..48), Tid(48..52).
        buf[48..52].copy_from_slice(&issuing_tid.to_le_bytes());
        buf
    }

    fn disk_payload_32(transfer_size: u32, issuing_tid: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 44];
        buf[8..12].copy_from_slice(&transfer_size.to_le_bytes());
        // 32-bit: ByteOffset(16..24), FileObject(24..28), Irp(28..32), HighRes(32..40), Tid(40..44).
        buf[40..44].copy_from_slice(&issuing_tid.to_le_bytes());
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
    fn parses_64_and_32_bit_disk_io_records() {
        let read = disk_payload_64(65_536, 777);
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_READ, 8, &read),
            Some(Event::DiskRead {
                issuing_tid: Some(777),
                bytes: 65_536,
            })
        );
        let write = disk_payload_32(4096, 888);
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_WRITE, 4, &write),
            Some(Event::DiskWrite {
                issuing_tid: Some(888),
                bytes: 4096,
            })
        );
        // Older v2 payload without IssuingThreadId still parses bytes.
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_READ, 8, &read[..48]),
            Some(Event::DiskRead {
                issuing_tid: None,
                bytes: 65_536,
            })
        );
        // Zero-byte transfer or unrelated opcode is ignored.
        assert_eq!(
            parse_event(DISK_IO_GUID, OPCODE_DISK_READ, 8, &disk_payload_64(0, 777)),
            None
        );
        assert_eq!(parse_event(DISK_IO_GUID, 14, 8, &read), None);
    }

    #[test]
    fn parses_tcp_and_udp_and_filters_loopback() {
        let remote = [93, 184, 216, 34];
        let local = [192, 168, 1, 10];
        let lo = [127, 0, 0, 1];
        let lo2 = [127, 0, 1, 1];

        // Normal remote TCP and UDP traffic counts.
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

        // Non-data opcodes (Connect=12, Retransmit=14, TCPCopy=18) and truncated buffers are ignored.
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
    fn store_attributes_disk_by_issuing_thread_handles_pid_reuse_and_prunes() {
        let t0 = Instant::now();
        let mut store = Store::new(77);
        let no_os = |_| None;

        // Thread 500 belongs to PID 100.
        store.apply(Event::ThreadStart { pid: 100, tid: 500 }, 0, 0, t0, no_os);
        // Disk completion fires in System/DPC context (header_pid = u32::MAX), but IssuingThreadId = 500.
        store.apply(
            Event::DiskRead {
                issuing_tid: Some(500),
                bytes: 4096,
            },
            u32::MAX,
            0,
            t0,
            no_os,
        );
        // Unknown thread 600 falls back to OS lookup -> PID 200 (and gets cached).
        store.apply(
            Event::DiskWrite {
                issuing_tid: Some(600),
                bytes: 8192,
            },
            u32::MAX,
            0,
            t0,
            |tid| (tid == 600).then_some(200),
        );
        store.apply(
            Event::NetRecv {
                pid: 100,
                bytes: 1500,
            },
            100,
            500,
            t0,
            no_os,
        );

        let snap = store.snapshot("0.3.0", t0);
        assert_eq!(snap.generation, Some(77));
        assert_eq!(snap.processes.get(&(0, 100)), Some(&(1500, 0)));
        assert_eq!(snap.disk.as_ref().unwrap().get(&100), Some(&(4096, 0)));
        assert_eq!(snap.disk.as_ref().unwrap().get(&200), Some(&(0, 8192)));

        // PID 100 exits: counters stay briefly, then prune after EXITED_RETENTION.
        store.apply(Event::ProcessEnd { pid: 100 }, 100, 0, t0, no_os);
        let soon = store.snapshot("0.3.0", t0 + Duration::from_secs(2));
        assert_eq!(soon.processes.get(&(0, 100)), Some(&(1500, 0)));
        let later = store.snapshot("0.3.0", t0 + EXITED_RETENTION);
        assert!(!later.processes.contains_key(&(0, 100)));
        assert!(!later.disk.as_ref().unwrap().contains_key(&100));

        // PID 200 is reused by a new process: ProcessStart resets its stale counters immediately.
        store.apply(Event::ProcessStart { pid: 200 }, 200, 0, t0, no_os);
        let reused = store.snapshot("0.3.0", t0);
        assert!(!reused.disk.as_ref().unwrap().contains_key(&200));
    }

    #[test]
    fn normalizes_pipe_names() {
        assert_eq!(
            normalize_pipe_name("sebwatch-net"),
            r"\\.\pipe\sebwatch-net"
        );
        assert_eq!(
            normalize_pipe_name(r"\\.\pipe\custom-test"),
            r"\\.\pipe\custom-test"
        );
        assert_eq!(normalize_pipe_name(r"\\.\PIPE\Upper"), r"\\.\PIPE\Upper");
    }
}
