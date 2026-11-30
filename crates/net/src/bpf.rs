//! The BPF programs, assembled here by hand and loaded through the `bpf()` syscall: they use only
//! the stable UAPI (`__sk_buff`, helpers by number), so they need no compiler, no CO-RE and no
//! kernel headers, and run on any kernel with cgroup BPF, socket storage and BPF atomics (5.12
//! and later).
//!
//! - `cgroup_skb` ingress and egress on the root cgroup: every packet not on loopback adds its
//!   length to its socket's cgroup (`bpf_skb_cgroup_id`) and to the (cgroup, PID) of the process
//!   that made the socket.
//! - `cgroup/sock_create`: tags each new inet socket with its creator's PID in socket storage;
//!   an accepted socket inherits its listener's (`BPF_F_CLONE`).
//!
//! The programs always return 1 (let the packet or socket through), so a fault here can't cut
//! the network. Their links and counter maps are pinned in bpffs, so they keep counting and
//! tagging new sockets while the helper is stopped between SebWatch's runs; `detach` unpins them.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use sebwatch_core::net::Bytes;

// bpf() commands.
const MAP_CREATE: u32 = 0;
const MAP_LOOKUP_ELEM: u32 = 1;
const MAP_DELETE_ELEM: u32 = 3;
const MAP_GET_NEXT_KEY: u32 = 4;
const PROG_LOAD: u32 = 5;
const OBJ_PIN: u32 = 6;
const OBJ_GET: u32 = 7;
const OBJ_GET_INFO_BY_FD: u32 = 15;
const BTF_LOAD: u32 = 18;
const LINK_CREATE: u32 = 28;

const MAP_LRU_HASH: u32 = 9;
const MAP_SK_STORAGE: u32 = 24;
const PROG_CGROUP_SKB: u32 = 8;
const PROG_CGROUP_SOCK: u32 = 9;
const ATTACH_INGRESS: u32 = 0;
const ATTACH_EGRESS: u32 = 1;
const ATTACH_SOCK_CREATE: u32 = 2;

const F_NO_PREALLOC: u32 = 1;
const F_CLONE: u32 = 1 << 9;

// Helpers.
const MAP_LOOKUP: i32 = 1;
const MAP_UPDATE: i32 = 2;
const GET_CURRENT_PID_TGID: i32 = 14;
const SKB_CGROUP_ID: i32 = 79;
const SK_FULLSOCK: i32 = 95;
const SK_STORAGE_GET: i32 = 107;

// `struct __sk_buff` fields.
const SKB_LEN: i16 = 0;
const SKB_IFINDEX: i16 = 40;
const SKB_SK: i16 = 168;
const LOOPBACK_IFINDEX: i32 = 1;

/// Received and sent bytes, the value of both counter maps.
const VALUE_SIZE: usize = 16;
/// A process's key: its socket's cgroup id (u64), its PID (u32), padding (u32).
const PROCESS_KEY: usize = 16;
const MAX_GROUPS: u32 = 8192;
const MAX_PROCESSES: u32 = 8192;

/// Where the links and maps are pinned. The number changes with the programs or maps, so a
/// newer helper replaces an older one's instead of reading maps of another layout.
const PIN_ROOT: &str = "/sys/fs/bpf";
const PIN_NAME: &str = "sebwatch-net-2";

fn bpf(cmd: u32, attr: &mut [u8; 128]) -> io::Result<i64> {
    // SAFETY: attr is a zeroed bpf_attr large enough for every command used here; pointers in
    // it point at buffers that outlive the call.
    let r = unsafe { libc::syscall(libc::SYS_bpf, cmd, attr.as_mut_ptr(), attr.len()) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn fd_from(r: i64) -> OwnedFd {
    // SAFETY: the kernel just returned this new descriptor to us.
    unsafe { OwnedFd::from_raw_fd(r as RawFd) }
}

fn put32(attr: &mut [u8; 128], at: usize, v: u32) {
    attr[at..at + 4].copy_from_slice(&v.to_ne_bytes());
}

fn put64(attr: &mut [u8; 128], at: usize, v: u64) {
    attr[at..at + 8].copy_from_slice(&v.to_ne_bytes());
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

fn pin(fd: &OwnedFd, path: &Path) -> io::Result<()> {
    let path = c_path(path)?;
    let mut attr = [0; 128];
    put64(&mut attr, 0, path.as_ptr() as u64);
    put32(&mut attr, 8, fd.as_raw_fd() as u32);
    bpf(OBJ_PIN, &mut attr).map(|_| ())
}

fn pinned(path: &Path) -> io::Result<OwnedFd> {
    let path = c_path(path)?;
    let mut attr = [0; 128];
    put64(&mut attr, 0, path.as_ptr() as u64);
    bpf(OBJ_GET, &mut attr).map(fd_from)
}

/// The type information a socket storage map needs: one type, `int`, for its key and value.
fn load_btf() -> io::Result<OwnedFd> {
    let mut blob = Vec::new();
    for v in [0x0001eb9fu32, 24, 0, 16, 16, 5] {
        // magic 0xeb9f, version 1, flags 0, then hdr_len, type_off, type_len, str_off, str_len
        blob.extend_from_slice(&v.to_ne_bytes());
    }
    // [1] INT "int": name offset, kind INT, size 4, signed 32 bits.
    for v in [1u32, 1 << 24, 4, 1 << 24 | 32] {
        blob.extend_from_slice(&v.to_ne_bytes());
    }
    blob.extend_from_slice(b"\0int\0");
    let mut attr = [0; 128];
    put64(&mut attr, 0, blob.as_ptr() as u64);
    put32(&mut attr, 16, blob.len() as u32);
    bpf(BTF_LOAD, &mut attr).map(fd_from)
}

fn create_map(
    kind: u32,
    key: u32,
    value: u32,
    entries: u32,
    flags: u32,
    btf: Option<&OwnedFd>,
) -> io::Result<OwnedFd> {
    let mut attr = [0; 128];
    put32(&mut attr, 0, kind);
    put32(&mut attr, 4, key);
    put32(&mut attr, 8, value);
    put32(&mut attr, 12, entries);
    put32(&mut attr, 16, flags);
    if let Some(btf) = btf {
        put32(&mut attr, 48, btf.as_raw_fd() as u32);
        put32(&mut attr, 52, 1);
        put32(&mut attr, 56, 1);
    }
    bpf(MAP_CREATE, &mut attr).map(fd_from)
}

/// A program in the making: instructions, with jumps to labels patched at the end.
#[derive(Default)]
struct Asm {
    insns: Vec<u64>,
    /// (instruction index, label) of each jump.
    jumps: Vec<(usize, &'static str)>,
    labels: Vec<(&'static str, usize)>,
}

const R0: u8 = 0;
const R1: u8 = 1;
const R2: u8 = 2;
const R3: u8 = 3;
const R4: u8 = 4;
const R6: u8 = 6;
const R7: u8 = 7;
const R8: u8 = 8;
const FP: u8 = 10;

impl Asm {
    fn op(&mut self, code: u8, dst: u8, src: u8, off: i16, imm: i32) {
        self.insns.push(
            code as u64
                | ((dst | src << 4) as u64) << 8
                | (off as u16 as u64) << 16
                | (imm as u32 as u64) << 32,
        );
    }
    fn mov(&mut self, dst: u8, src: u8) {
        self.op(0xbf, dst, src, 0, 0);
    }
    fn mov_imm(&mut self, dst: u8, imm: i32) {
        self.op(0xb7, dst, 0, 0, imm);
    }
    fn add_imm(&mut self, dst: u8, imm: i32) {
        self.op(0x07, dst, 0, 0, imm);
    }
    fn rsh_imm(&mut self, dst: u8, imm: i32) {
        self.op(0x77, dst, 0, 0, imm);
    }
    fn load32(&mut self, dst: u8, src: u8, off: i16) {
        self.op(0x61, dst, src, off, 0);
    }
    fn load64(&mut self, dst: u8, src: u8, off: i16) {
        self.op(0x79, dst, src, off, 0);
    }
    fn store32(&mut self, dst: u8, off: i16, src: u8) {
        self.op(0x63, dst, src, off, 0);
    }
    fn store32_imm(&mut self, dst: u8, off: i16, imm: i32) {
        self.op(0x62, dst, 0, off, imm);
    }
    fn store64(&mut self, dst: u8, off: i16, src: u8) {
        self.op(0x7b, dst, src, off, 0);
    }
    fn store64_imm(&mut self, dst: u8, off: i16, imm: i32) {
        self.op(0x7a, dst, 0, off, imm);
    }
    /// `lock *(u64 *)(dst + off) += src`: one map shared by all CPUs.
    fn atomic_add64(&mut self, dst: u8, off: i16, src: u8) {
        self.op(0xdb, dst, src, off, 0);
    }
    fn map(&mut self, dst: u8, map: &OwnedFd) {
        // ld_imm64 with BPF_PSEUDO_MAP_FD: two instructions.
        self.op(0x18, dst, 1, 0, map.as_raw_fd());
        self.op(0, 0, 0, 0, 0);
    }
    fn call(&mut self, helper: i32) {
        self.op(0x85, 0, 0, 0, helper);
    }
    fn jeq_imm(&mut self, reg: u8, imm: i32, label: &'static str) {
        self.jumps.push((self.insns.len(), label));
        self.op(0x15, reg, 0, 0, imm);
    }
    fn goto(&mut self, label: &'static str) {
        self.jumps.push((self.insns.len(), label));
        self.op(0x05, 0, 0, 0, 0);
    }
    fn label(&mut self, name: &'static str) {
        self.labels.push((name, self.insns.len()));
    }
    fn exit(&mut self) {
        self.op(0x95, 0, 0, 0, 0);
    }

    fn finish(mut self) -> Vec<u64> {
        for &(at, name) in &self.jumps {
            let target = self
                .labels
                .iter()
                .find(|(n, _)| *n == name)
                .expect("label")
                .1;
            let off = (target as i64 - at as i64 - 1) as i16;
            self.insns[at] = self.insns[at] & !(0xffff << 16) | (off as u16 as u64) << 16;
        }
        self.insns
    }

    /// Looks up the key on the stack at `key` and adds R7 to its received (`at` 0) or sent
    /// (`at` 8) bytes.
    fn add_to(&mut self, map: &OwnedFd, key: i16, at: i16, missing: &'static str) {
        self.map(R1, map);
        self.mov(R2, FP);
        self.add_imm(R2, key as i32);
        self.call(MAP_LOOKUP);
        self.jeq_imm(R0, 0, missing);
        self.atomic_add64(R0, at, R7);
    }

    /// Adds R7 to the key's count, making the entry if it is new. Uses the stack from -48 to
    /// -32 for a new value.
    fn count(&mut self, map: &OwnedFd, key: i16, at: i16, labels: [&'static str; 3]) {
        let [insert, done, lost] = labels;
        self.add_to(map, key, at, insert);
        self.goto(done);
        self.label(insert);
        self.store64_imm(FP, -48, 0);
        self.store64_imm(FP, -40, 0);
        self.store64(FP, -48 + at, R7);
        self.map(R1, map);
        self.mov(R2, FP);
        self.add_imm(R2, key as i32);
        self.mov(R3, FP);
        self.add_imm(R3, -48);
        self.mov_imm(R4, 1); // BPF_NOEXIST
        self.call(MAP_UPDATE);
        self.jeq_imm(R0, 0, done);
        // Another CPU made it meanwhile: add to theirs.
        self.add_to(map, key, at, lost);
        self.label(lost);
        self.label(done);
    }
}

/// `cgroup_skb` for one direction: received (`at` 0) or sent (`at` 8).
fn skb_program(at: i16, groups: &OwnedFd, processes: &OwnedFd, owners: &OwnedFd) -> Vec<u64> {
    let mut a = Asm::default();
    a.mov(R6, R1);
    a.load32(R2, R6, SKB_IFINDEX);
    a.jeq_imm(R2, LOOPBACK_IFINDEX, "out");
    a.load32(R7, R6, SKB_LEN);
    a.mov(R1, R6);
    a.call(SKB_CGROUP_ID);
    a.mov(R8, R0);
    a.store64(FP, -8, R8);
    a.count(groups, -8, at, ["g_new", "g_done", "g_lost"]);
    // The process: the PID the socket was tagged with, with the socket's cgroup.
    a.load64(R1, R6, SKB_SK);
    a.jeq_imm(R1, 0, "out");
    a.call(SK_FULLSOCK);
    a.jeq_imm(R0, 0, "out");
    a.mov(R2, R0);
    a.map(R1, owners);
    a.mov_imm(R3, 0);
    a.mov_imm(R4, 0);
    a.call(SK_STORAGE_GET);
    a.jeq_imm(R0, 0, "out");
    a.load32(R1, R0, 0);
    a.jeq_imm(R1, 0, "out");
    a.store64(FP, -24, R8);
    a.store32(FP, -16, R1);
    a.store32_imm(FP, -12, 0);
    a.count(processes, -24, at, ["p_new", "p_done", "p_lost"]);
    a.label("out");
    a.mov_imm(R0, 1);
    a.exit();
    a.finish()
}

/// `cgroup/sock_create`: tags the new socket with the PID of the process making it.
fn sock_create_program(owners: &OwnedFd) -> Vec<u64> {
    let mut a = Asm::default();
    a.mov(R6, R1);
    a.call(GET_CURRENT_PID_TGID);
    a.rsh_imm(R0, 32);
    a.mov(R7, R0);
    a.map(R1, owners);
    a.mov(R2, R6);
    a.mov_imm(R3, 0);
    a.mov_imm(R4, 1); // BPF_SK_STORAGE_GET_F_CREATE
    a.call(SK_STORAGE_GET);
    a.jeq_imm(R0, 0, "out");
    a.store32(R0, 0, R7);
    a.label("out");
    a.mov_imm(R0, 1);
    a.exit();
    a.finish()
}

fn load_program(kind: u32, attach: u32, name: &CStr, insns: &[u64]) -> io::Result<OwnedFd> {
    let license = c"Dual MIT/GPL";
    let mut log = vec![0u8; 64 * 1024];
    let mut attr = [0; 128];
    put32(&mut attr, 0, kind);
    put32(&mut attr, 4, insns.len() as u32);
    put64(&mut attr, 8, insns.as_ptr() as u64);
    put64(&mut attr, 16, license.as_ptr() as u64);
    put32(&mut attr, 24, 1);
    put32(&mut attr, 28, log.len() as u32);
    put64(&mut attr, 32, log.as_mut_ptr() as u64);
    let name = name.to_bytes();
    attr[48..48 + name.len().min(15)].copy_from_slice(&name[..name.len().min(15)]);
    put32(&mut attr, 68, attach);
    bpf(PROG_LOAD, &mut attr).map(fd_from).map_err(|e| {
        let end = log.iter().position(|&b| b == 0).unwrap_or(log.len());
        io::Error::new(
            e.kind(),
            format!("{e}; verifier: {}", String::from_utf8_lossy(&log[..end])),
        )
    })
}

fn attach(program: &OwnedFd, cgroup: &File, kind: u32) -> io::Result<OwnedFd> {
    let mut attr = [0; 128];
    put32(&mut attr, 0, program.as_raw_fd() as u32);
    put32(&mut attr, 4, cgroup.as_raw_fd() as u32);
    put32(&mut attr, 8, kind);
    bpf(LINK_CREATE, &mut attr).map(fd_from)
}

/// Unpins every layout's links and maps, which detaches the programs.
pub fn detach() -> io::Result<()> {
    for entry in std::fs::read_dir(PIN_ROOT)? {
        let path = entry?.path();
        if path
            .file_name()
            .is_some_and(|n| n.as_bytes().starts_with(b"sebwatch-net"))
        {
            std::fs::remove_dir_all(&path)?;
        }
    }
    Ok(())
}

/// The counter maps of the attached programs.
pub struct Counter {
    groups: OwnedFd,
    processes: OwnedFd,
    /// Held only when bpffs couldn't pin them: the programs then detach with the helper.
    _links: Vec<OwnedFd>,
}

impl Counter {
    /// Opens the pinned programs' maps, or loads and attaches the programs to the cgroup at
    /// `root` (the hierarchy's root, so they see every socket) and pins them.
    pub fn start(root: &Path) -> io::Result<Counter> {
        let dir = PathBuf::from(PIN_ROOT).join(PIN_NAME);
        if let (Ok(groups), Ok(processes)) =
            (pinned(&dir.join("groups")), pinned(&dir.join("processes")))
        {
            return Ok(Counter {
                groups,
                processes,
                _links: Vec::new(),
            });
        }
        // Another layout's, or a pin cut short: start afresh.
        let _ = detach();
        let btf = load_btf()?;
        let owners = create_map(MAP_SK_STORAGE, 4, 4, 0, F_NO_PREALLOC | F_CLONE, Some(&btf))?;
        let value = VALUE_SIZE as u32;
        let groups = create_map(MAP_LRU_HASH, 8, value, MAX_GROUPS, 0, None)?;
        let processes = create_map(
            MAP_LRU_HASH,
            PROCESS_KEY as u32,
            value,
            MAX_PROCESSES,
            0,
            None,
        )?;
        let ingress = skb_program(0, &groups, &processes, &owners);
        let egress = skb_program(8, &groups, &processes, &owners);
        let ingress = load_program(PROG_CGROUP_SKB, ATTACH_INGRESS, c"sebwatch_in", &ingress)?;
        let egress = load_program(PROG_CGROUP_SKB, ATTACH_EGRESS, c"sebwatch_out", &egress)?;
        let create = sock_create_program(&owners);
        let create = load_program(
            PROG_CGROUP_SOCK,
            ATTACH_SOCK_CREATE,
            c"sebwatch_sock",
            &create,
        )?;
        let root = File::open(root)?;
        let links = [
            ("sock_create", attach(&create, &root, ATTACH_SOCK_CREATE)?),
            ("ingress", attach(&ingress, &root, ATTACH_INGRESS)?),
            ("egress", attach(&egress, &root, ATTACH_EGRESS)?),
        ];
        let pinned = std::fs::create_dir(&dir).and_then(|()| {
            for (name, link) in &links {
                pin(link, &dir.join(name))?;
            }
            pin(&groups, &dir.join("groups"))?;
            pin(&processes, &dir.join("processes"))
        });
        let links = match pinned {
            Ok(()) => Vec::new(),
            Err(e) => {
                eprintln!(
                    "sebwatch-net: can't pin in {PIN_ROOT} ({e}); counting while running only"
                );
                let _ = std::fs::remove_dir_all(&dir);
                links.into_iter().map(|(_, link)| link).collect()
            }
        };
        Ok(Counter {
            groups,
            processes,
            _links: links,
        })
    }

    pub fn groups(&self) -> io::Result<Vec<(u64, Bytes)>> {
        Ok(dump::<8>(&self.groups, MAX_GROUPS)?
            .into_iter()
            .map(|(k, b)| (u64::from_ne_bytes(k), b))
            .collect())
    }

    /// The kernel's id of the counter maps (the groups'), new whenever they are made anew and
    /// their counters start over.
    pub fn generation(&self) -> io::Result<u64> {
        // bpf_map_info: type, then id.
        let mut info = [0u8; 80];
        let mut attr = [0; 128];
        put32(&mut attr, 0, self.groups.as_raw_fd() as u32);
        put32(&mut attr, 4, info.len() as u32);
        put64(&mut attr, 8, info.as_mut_ptr() as u64);
        bpf(OBJ_GET_INFO_BY_FD, &mut attr)?;
        Ok(u32::from_ne_bytes(info[4..8].try_into().unwrap()).into())
    }

    /// Per (socket's cgroup id, PID). Processes that have exited are dropped from the map.
    pub fn processes(&self) -> io::Result<Vec<((u64, u32), Bytes)>> {
        let mut live = Vec::new();
        for (key, bytes) in dump::<PROCESS_KEY>(&self.processes, MAX_PROCESSES)? {
            let group = u64::from_ne_bytes(key[..8].try_into().unwrap());
            let pid = u32::from_ne_bytes(key[8..12].try_into().unwrap());
            if Path::new("/proc").join(pid.to_string()).exists() {
                live.push(((group, pid), bytes));
            } else {
                let mut attr = [0; 128];
                put32(&mut attr, 0, self.processes.as_raw_fd() as u32);
                put64(&mut attr, 8, key.as_ptr() as u64);
                let _ = bpf(MAP_DELETE_ELEM, &mut attr);
            }
        }
        Ok(live)
    }
}

/// Every entry of a counter map. An entry deleted mid-walk makes the kernel start over from the
/// first key, so the walk is bounded: past twice the map's size it fails rather than spin.
fn dump<const K: usize>(map: &OwnedFd, max_entries: u32) -> io::Result<Vec<([u8; K], Bytes)>> {
    let mut entries = Vec::new();
    let mut key = [0u8; K];
    let mut next = [0u8; K];
    let mut value = [0u8; VALUE_SIZE];
    for step in 0..=2 * max_entries as usize {
        let mut attr = [0; 128];
        put32(&mut attr, 0, map.as_raw_fd() as u32);
        put64(
            &mut attr,
            8,
            if step == 0 { 0 } else { key.as_ptr() as u64 },
        );
        put64(&mut attr, 16, next.as_mut_ptr() as u64);
        match bpf(MAP_GET_NEXT_KEY, &mut attr) {
            Ok(_) => {}
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(entries),
            Err(e) => return Err(e),
        }
        key = next;
        let mut attr = [0; 128];
        put32(&mut attr, 0, map.as_raw_fd() as u32);
        put64(&mut attr, 8, key.as_ptr() as u64);
        put64(&mut attr, 16, value.as_mut_ptr() as u64);
        if bpf(MAP_LOOKUP_ELEM, &mut attr).is_err() {
            continue;
        }
        let word = |i: usize| u64::from_ne_bytes(value[i..i + 8].try_into().unwrap());
        entries.push((key, (word(0), word(8))));
    }
    Err(io::Error::other("the counter map kept changing while read"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jumps_land_on_their_labels() {
        let mut a = Asm::default();
        a.jeq_imm(R1, 0, "end");
        a.mov_imm(R0, 0);
        a.goto("end");
        a.label("end");
        a.exit();
        let insns = a.finish();
        let off = |i: usize| (insns[i] >> 16) as u16 as i16;
        assert_eq!((off(0), off(2)), (2, 0));
        // jeq r1, 0: opcode 0x15, dst 1.
        assert_eq!(insns[0] & 0xffff, 0x0115);
    }
}
