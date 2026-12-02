//! Linux: apps are cgroup v2 groups, read from `/sys/fs/cgroup` and `/proc`. A [`GroupKey`] is
//! the cgroup's path relative to the cgroup root.

pub mod cgroup;
pub mod cpu_io;
pub mod disk;
pub mod drm;
pub mod memory;
pub mod naming;
pub mod net;
pub mod nvidia;
pub mod pci_ids;
pub mod processes;

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::disk::{Folder, Mount, Progress, Space};
use crate::host::Host;
use crate::model::{
    AppName, CLOSED_APPS, Capabilities, CpuIoSample, DiskCounter, GroupKey, Igpu, Labels,
    MemorySnapshot, Nvidia, ProcessRow, ProcessSample, Totals, Zswap,
};
use naming::Naming;

/// The live cgroup v2 hierarchy.
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";
/// The live procfs.
pub const PROC_ROOT: &str = "/proc";

/// The key of a cgroup at `path`, relative to the cgroup root.
pub(crate) fn key(path: &Path) -> GroupKey {
    GroupKey::new(path.as_os_str())
}

/// The cgroup of the process whose procfs directory is `dir`, from its `cgroup` file
/// (`0::/user.slice/x.scope`).
pub(crate) fn cgroup_of(dir: &Path) -> Option<GroupKey> {
    let text = fs::read(dir.join("cgroup")).ok()?;
    text.split(|&b| b == b'\n')
        .find_map(|l| l.strip_prefix(b"0::/"))
        .map(|path| GroupKey::new(OsStr::from_bytes(path)))
}

pub struct Linux {
    naming: Naming,
    capabilities: Capabilities,
    igpu: Option<IgpuReader>,
    /// For processes' details: when the system booted (`processes::boot_time`), this user's ID,
    /// and the names of the users seen.
    boot_time: Option<u64>,
    uid: u32,
    users: HashMap<u32, String>,
}

fn cgroup_root() -> &'static Path {
    Path::new(CGROUP_ROOT)
}

fn proc_root() -> &'static Path {
    Path::new(PROC_ROOT)
}

impl Host for Linux {
    const LABELS: Labels = Labels {
        swap: "Swap",
        compressed: "Zswap pool",
        file_cache: "File cache/available",
        kernel: "Kernel, drivers and unattributed",
        closed_apps: CLOSED_APPS,
    };

    fn new() -> Self {
        Self {
            naming: Naming::from_env(),
            capabilities: Capabilities {
                splits_by_app: memory::splits_by_app(cgroup_root()),
                app_swap_and_cache: true,
                app_cpu: true,
                app_disk: true,
                processes: true,
            },
            igpu: IgpuReader::new(),
            boot_time: processes::boot_time(proc_root()),
            // SAFETY: getuid has no preconditions and cannot fail.
            uid: unsafe { libc::getuid() },
            users: HashMap::new(),
        }
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn memory(&mut self) -> io::Result<MemorySnapshot> {
        memory::read(cgroup_root(), proc_root())
    }

    fn totals(&mut self) -> io::Result<Totals> {
        memory::totals(proc_root())
    }

    /// `SwapTotal` and `SwapFree` from /proc/meminfo.
    fn swap(&mut self) -> Option<(u64, u64)> {
        let meminfo = fs::read_to_string(proc_root().join("meminfo")).ok()?;
        let get = |key: &str| {
            meminfo
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .map_or(0, |kb| kb * 1024)
        };
        Some((get("SwapTotal:"), get("SwapFree:")))
    }

    fn commit(&mut self) -> Option<(u64, u64)> {
        None
    }

    fn zswap(&mut self) -> Option<Zswap> {
        memory::zswap(proc_root(), Path::new("/sys"))
    }

    fn pressure(&mut self) -> Option<f64> {
        memory::pressure(proc_root())
    }

    fn cpu_io<'a>(&mut self, groups: impl IntoIterator<Item = &'a GroupKey>) -> CpuIoSample {
        cpu_io::read_sample(cgroup_root(), groups)
    }

    fn pids(&self, group: &GroupKey) -> Vec<u32> {
        fs::read_to_string(cgroup_root().join(group.as_os_str()).join("cgroup.procs"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse().ok())
            .collect()
    }

    fn main_process(&self, pid: u32) -> Option<String> {
        let dir = proc_root().join(pid.to_string());
        let comm = fs::read_to_string(dir.join("comm")).ok()?;
        Some(processes::full_name(&dir, comm.trim_end_matches('\n')))
    }

    fn identify(&mut self, group: &GroupKey, main_process: Option<&str>) -> AppName {
        self.naming
            .name(Path::new(group.as_os_str()), main_process)
            .clone()
    }

    fn processes(&mut self, groups: &[GroupKey], prev: &ProcessSample) -> ProcessSample {
        processes::read_sample(cgroup_root(), proc_root(), groups, prev)
    }

    fn started_at(&self, process: &ProcessRow) -> Option<u64> {
        Some(processes::started_at(self.boot_time?, process))
    }

    fn owner(&mut self, process: &ProcessRow) -> Option<String> {
        let uid = process.owner.filter(|&u| u != self.uid)?;
        Some(
            self.users
                .entry(uid)
                .or_insert_with(|| user_name(uid))
                .clone(),
        )
    }

    fn nvidia(&mut self, window: Duration) -> Option<Nvidia> {
        nvidia::read(window)
    }

    fn igpu(&mut self) -> Option<Igpu> {
        self.igpu.as_mut().map(IgpuReader::read)
    }

    fn net(&mut self) -> io::Result<crate::net::Counters> {
        net::read(Path::new(net::SOCKET))
    }

    fn net_id(&self, group: &GroupKey) -> Option<u64> {
        net::cgroup_id(&cgroup_root().join(group.as_os_str()))
    }

    fn system_net(&mut self) -> Option<BTreeMap<String, (u64, u64)>> {
        net::system_net()
    }

    fn disks(&mut self) -> Option<Vec<DiskCounter>> {
        disk::read_disks()
    }

    fn mounts() -> Vec<Mount> {
        disk::mounts()
    }

    fn scan(root: &Path, progress: &Progress) -> Option<(Folder, Space)> {
        disk::scan(root, progress)
    }
}

struct IgpuReader {
    device: drm::Device,
    scanner: drm::Scanner,
    uid: u32,
    /// The last sample, to turn the next into busy shares.
    last: Option<(Instant, drm::Sample)>,
}

impl IgpuReader {
    fn new() -> Option<Self> {
        Some(Self {
            device: drm::find_device(Path::new("/sys/class/drm"))?,
            scanner: drm::Scanner::default(),
            uid: fs::metadata(proc_root().join("self")).ok()?.uid(),
            last: None,
        })
    }

    /// The first call shows no use: busy shares need two samples.
    fn read(&mut self) -> Igpu {
        let now = Instant::now();
        let sample = self.scanner.read(proc_root(), self.uid, &self.device);
        let usage = match &self.last {
            Some((then, before)) => drm::usage(before, &sample, now - *then),
            None => drm::usage(&sample, &sample, Duration::ZERO),
        };
        let unreadable = sample.unreadable.clone();
        let memory_used = sample.memory_used;
        self.last = Some((now, sample));
        Igpu {
            vendor: self.device.vendor,
            name: self.device.name.clone(),
            usage,
            unreadable,
            vram: None,
            memory_used,
            memory_total: self.device.memory_total,
        }
    }
}

/// The name of user `uid`, or the number when it has none.
fn user_name(uid: u32) -> String {
    let mut buf = vec![0 as libc::c_char; 1024];
    // SAFETY: zeroed is a valid `passwd`; `getpwuid_r` writes only to it, `buf` (of the length
    // given) and `found`, and the name it points to lives in `buf`.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    let ok = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut found) };
    if ok != 0 || found.is_null() {
        return uid.to_string();
    }
    unsafe { std::ffi::CStr::from_ptr(pw.pw_name) }
        .to_string_lossy()
        .into_owned()
}
