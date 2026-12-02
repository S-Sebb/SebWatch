//! What every platform's readings are made of: apps keyed by [`GroupKey`], memory, CPU and disk
//! counters, processes and GPUs. Nothing here reads the system; see [`crate::host::Host`].

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::time::Duration;

/// One group of processes the system keeps together, the unit apps are made of. On Linux the
/// cgroup's path relative to the cgroup root (`user.slice/…/app-firefox-1.scope`); the empty key
/// is the root, the whole system. It keeps the system's own bytes, which needn't be UTF-8: two
/// groups are never mistaken for each other, however their names display.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct GroupKey(OsString);

impl GroupKey {
    pub fn new(key: impl Into<OsString>) -> Self {
        Self(key.into())
    }

    pub fn as_os_str(&self) -> &OsStr {
        &self.0
    }

    /// The last part of the key, `app-firefox-1.scope` for the scope above, as text to show and
    /// search; not unique.
    pub fn name(&self) -> Cow<'_, str> {
        let last = self.parts().next_back().unwrap_or_default();
        String::from_utf8_lossy(last)
    }

    fn parts(&self) -> std::slice::Split<'_, u8, impl FnMut(&u8) -> bool> {
        self.0.as_encoded_bytes().split(|&b| b == b'/')
    }
}

/// Part by part, as paths sort: a parent before its children, so a group comes before its
/// siblings' children whatever their names (`a/b` before `a-b`).
impl Ord for GroupKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parts().cmp(other.parts())
    }
}

impl PartialOrd for GroupKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Debug for GroupKey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl From<&str> for GroupKey {
    fn from(key: &str) -> Self {
        Self::new(key)
    }
}

impl From<String> for GroupKey {
    fn from(key: String) -> Self {
        Self::new(key)
    }
}

/// The names of the rows whose sources differ by platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Labels {
    pub swap: &'static str,
    /// RAM holding swapped-out pages compressed.
    pub compressed: &'static str,
    pub file_cache: &'static str,
    /// The remainder no app accounts for.
    pub kernel: &'static str,
    /// See [`CLOSED_APPS`].
    pub closed_apps: &'static str,
}

/// The figures this system has; the window hides those it doesn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Memory can be split by app; else only the whole system's figures show.
    pub splits_by_app: bool,
    /// Each app's swap and file cache are known; else their columns and splits are hidden.
    pub app_swap_and_cache: bool,
    /// Each app's CPU use is read; else its column is hidden.
    pub app_cpu: bool,
    /// Each app's disk use is read; else its column is hidden.
    pub app_disk: bool,
    /// An app's processes can be listed; else apps don't expand.
    pub processes: bool,
}

/// The entry for memory still charged to groups whose processes all exited, outside any
/// running app's unit or slice. It has no groups. Its RAM in use is what the kernel can't free
/// on its own: files in RAM-backed folders, kernel memory, their pages compressed in zswap, and
/// the memory of programs that moved out of these groups, still charged to them; its file
/// cache is in File cache.
pub const CLOSED_APPS: &str = "Left by closed apps";

/// One refresh of the memory accounting. Its parts add up to [`MemorySnapshot::total`]:
///
/// ```text
/// total = Σ apps (ram + file_cache) + system_caches + free + zswap_pool + kernel_and_drivers
/// ```
///
/// Swap is not RAM, so [`AppMemory::swap`] sits outside that sum. All sizes are bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct MemorySnapshot {
    /// Physical RAM the system manages.
    pub total: u64,
    /// Apps, biggest RAM in use first.
    pub apps: Vec<AppMemory>,
    pub free: u64,
    /// The part of the compressed pool no app accounts for (each app's share is in its `ram`).
    pub zswap_pool: u64,
    /// RAM no app is charged for: the remainder that makes the parts sum to `total`.
    pub kernel_and_drivers: u64,
    /// File cache no app is charged for: on Linux the rest of what the kernel frees on its own
    /// (the root group's page cache, reclaimable kernel memory no group is charged for), on
    /// Windows all of it.
    pub system_caches: u64,
    /// The reclaimable kernel memory counted as file cache, the apps' and the rest: on Linux
    /// `KReclaimable`.
    pub kernel_caches: u64,
    /// What can be had without swapping, for the summary sentence.
    pub available: u64,
    /// Parts of `kernel_and_drivers` the system can name, for its tooltip; empty where it
    /// can't.
    pub kernel_parts: Vec<(&'static str, u64)>,
}

/// One app: every group with processes that shares a name, plus the charges left in groups
/// without processes inside its unit or slice; or the [`CLOSED_APPS`] entry.
#[derive(Debug, Clone, PartialEq)]
pub struct AppMemory {
    /// The name apps are grouped by.
    pub name: String,
    /// RAM in use, its compressed share included.
    pub ram: u64,
    /// File cache, freed on demand.
    pub file_cache: u64,
    /// Swapped out.
    pub swap: u64,
    /// The app's groups with processes: the keys of [`CpuIoSample`], for CPU, disk and
    /// drill-down. Empty for [`CLOSED_APPS`].
    pub groups: Vec<GroupKey>,
    /// For [`CLOSED_APPS`]: the groups without processes it holds, biggest RAM first; they sum
    /// to the entry. Empty for any other app.
    pub exited: Vec<Exited>,
}

/// One group without processes and its own charges (without its children's).
#[derive(Debug, Clone, PartialEq)]
pub struct Exited {
    pub group: GroupKey,
    pub ram: u64,
    /// The part of `ram` in RAM-backed files (tmpfs) and shared memory.
    pub shmem: u64,
    /// The part of `ram` in kernel memory the kernel can't reclaim.
    pub kernel: u64,
    /// The part of `ram` compressed.
    pub zswap: u64,
    pub file_cache: u64,
    pub swap: u64,
}

/// The whole system's memory, for a system that can't split it by app.
#[derive(Debug, Clone, PartialEq)]
pub struct Totals {
    pub total: u64,
    pub free: u64,
    /// What the kernel frees on its own: page cache and reclaimable kernel caches.
    pub file_cache: u64,
    /// The reclaimable kernel memory, part of `file_cache`.
    pub kernel_caches: u64,
    pub zswap_pool: u64,
}

/// Swapped-out pages kept compressed in RAM instead of on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct Zswap {
    /// The pages' own size.
    pub stored: u64,
    /// The RAM they take compressed.
    pub pool: u64,
}

/// Cumulative counters of one group at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuIo {
    /// CPU time used, µs.
    pub usage_usec: u64,
    /// Bytes read and written, None where the group's disk use isn't counted.
    pub io: Option<(u64, u64)>,
}

/// Counters of every group read.
pub type CpuIoSample = BTreeMap<GroupKey, CpuIo>;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rates {
    /// 1.0 = one core busy for the whole interval.
    pub cpu_cores: f64,
    /// Bytes read and written per second, None where the group's disk use isn't counted.
    pub io: Option<(f64, f64)>,
}

/// One process at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// Its full name.
    pub name: String,
    /// Its share of the app's RAM in use. `None` when it couldn't be read, see `unreadable`.
    pub ram: Option<u64>,
    /// Its share of the app's swap. `None` as for `ram`.
    pub swap: Option<u64>,
    /// Why its memory couldn't be read: `PermissionDenied` for another user's process.
    pub unreadable: Option<io::ErrorKind>,
    /// Its command line, empty for a kernel thread or a zombie.
    pub args: Vec<String>,
    /// Who runs it, in the platform's own terms (Linux: the real user ID), for
    /// [`crate::host::Host::owner`] to name; `None` if that couldn't be read.
    pub(crate) owner: Option<u32>,
    /// The system's short name, which `name` was made from: a new one under the same PID and
    /// start means the process now runs another program.
    pub(crate) short_name: String,
    /// CPU time used, all threads.
    pub(crate) cpu_time: Duration,
    /// When it started, in the platform's own units: tells a reused PID from the process seen
    /// before.
    pub(crate) start: u64,
}

/// The processes of each group.
pub type ProcessSample = BTreeMap<GroupKey, Vec<Process>>;

/// The rows under an expanded app.
#[derive(Debug, Clone, PartialEq)]
pub struct DrillDown {
    /// The app's groups, biggest RAM first; an app of one group has one.
    pub groups: Vec<GroupRows>,
    /// "Not attributed to processes": the app's RAM in use minus its processes' RAM, so the
    /// rows sum to the app's total. It holds the groups' kernel memory and compressed pages,
    /// which no process owns, and the memory of processes that couldn't be read
    /// ([`ProcessRow::unreadable`]).
    pub not_attributed: u64,
    /// How far the processes' RAM exceeds the app's, where it does (`not_attributed` is 0 then):
    /// a process's share splits pages shared with other apps' processes, while the app is
    /// charged each page once.
    pub over_charge: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupRows {
    pub group: GroupKey,
    /// Biggest RAM first.
    pub processes: Vec<ProcessRow>,
    /// Sums over `processes` (unreadable ones count as 0).
    pub ram: u64,
    pub swap: u64,
    pub cpu_cores: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRow {
    pub pid: u32,
    pub name: String,
    pub ram: Option<u64>,
    pub swap: Option<u64>,
    /// See [`Process::unreadable`].
    pub unreadable: Option<io::ErrorKind>,
    pub args: Vec<String>,
    /// See [`Process::owner`].
    pub(crate) owner: Option<u32>,
    /// See [`Process::start`]; [`crate::host::Host::started_at`] turns it into a time.
    pub start: u64,
    /// 1.0 = one core busy for the whole interval.
    pub cpu_cores: f64,
}

/// Icon for anything without a desktop file (background services, terminals, transient units).
pub const SERVICE_ICON: &str = "application-x-executable";
/// Icon for coding agents (T3 Code's Claude, Codex and OpenCode units).
pub const AGENT_ICON: &str = "utilities-terminal";

/// An app's name and icon, from its first group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppName {
    pub name: String,
    /// Icon theme name or absolute path.
    pub icon: String,
    /// One agent per group: the window counts the app's groups as agents.
    pub agents: bool,
    /// Muted text after the name, in place of the window's count of groups or agents: a
    /// platform's own detail, such as how many more services a shared host process runs.
    pub detail: Option<String>,
}

/// One physical disk's cumulative read and write bytes since boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskCounter {
    /// Stable identifier across refreshes (e.g. `"nvme0n1"` on Linux, `"0 C:"` on Windows).
    pub id: String,
    /// Short display label for the Disk tile (e.g. `"/"`, `"Storage"`, `"C:"`, `"D:"`).
    pub label: String,
    pub read_bytes: u64,
    pub write_bytes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Nvidia {
    /// Asleep; it was left so. Holds the cached/PCI model name if known.
    Asleep(Option<String>),
    Awake(NvidiaGpu),
    /// Awake, its driver installed, but the driver failed to start or to read it.
    NotAnswering(Option<String>),
}

impl Nvidia {
    /// The GPU's exact model name if known (even while asleep or not answering).
    pub fn name(&self) -> Option<&str> {
        match self {
            Nvidia::Asleep(name) | Nvidia::NotAnswering(name) => name.as_deref(),
            Nvidia::Awake(gpu) => gpu.name.as_deref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NvidiaGpu {
    /// Exact GPU model name (e.g. `"NVIDIA GeForce RTX 4060 Laptop GPU"`), when known.
    pub name: Option<String>,
    pub vram_used_bytes: u64,
    pub vram_total_bytes: u64,
    /// Device busy %, None where the driver doesn't report it.
    pub utilization_percent: Option<u32>,
    pub apps: BTreeMap<GroupKey, NvidiaUsage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NvidiaUsage {
    pub vram_bytes: u64,
    /// Summed over the group's processes, each averaged over the sampling window.
    pub sm_percent: f64,
}

/// The Intel or AMD GPU's use over the time between two readings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IgpuUsage {
    /// The whole GPU's busy %: from the driver where it tells it, else the busiest engine
    /// summed over every client read, which leaves out the processes that can't be read.
    pub busy_percent: f64,
    /// `busy_percent` comes from the driver and covers every process, KWin's included.
    pub whole_device: bool,
    pub apps: BTreeMap<GroupKey, IgpuAppUsage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IgpuAppUsage {
    /// The busiest engine's busy %, summed over the group's clients.
    pub busy_percent: f64,
    /// The clients' memory in bytes now. Integrated GPUs keep it all in RAM.
    pub memory_bytes: u64,
    /// The part of `memory_bytes` in a discrete card's own memory.
    pub dedicated_bytes: u64,
}

/// The Intel or AMD GPU as read this refresh.
#[derive(Debug, Clone, PartialEq)]
pub struct Igpu {
    /// "Intel" or "AMD".
    pub vendor: &'static str,
    /// Exact GPU model name (e.g. `"Intel Iris Xe Graphics"`), when known.
    pub name: Option<String>,
    pub usage: IgpuUsage,
    /// Groups with processes whose GPU use couldn't be read.
    pub unreadable: BTreeSet<GroupKey>,
    /// Its own memory in use and its size in bytes, for a card with at least 1 GB of it: the
    /// VRAM bar, where there is no NVIDIA GPU. None on Linux, which doesn't read them.
    pub vram: Option<(u64, u64)>,
    /// Whole-device memory in use in bytes (dedicated + shared/GTT, including driver and
    /// unreadable processes), when the platform reports it. `None` where only per-app client
    /// memory is known (e.g. Linux i915/xe).
    pub memory_used: Option<u64>,
    /// Total available GPU memory in bytes (dedicated + shared system memory on Windows;
    /// sysfs VRAM + GTT or half of system RAM on Linux). `None` when unknown.
    pub memory_total: Option<u64>,
}

/// Strips trademark noise (`(R)`, `(TM)`, `®`, `™`) and collapses whitespace from a raw GPU model
/// name (e.g. DXGI `Description`, NVML name, or `pci.ids` string). Returns `None` if empty.
pub fn clean_gpu_name(raw: &str) -> Option<String> {
    let stripped = raw
        .replace("(R)", "")
        .replace("(r)", "")
        .replace("(TM)", "")
        .replace("(tm)", "")
        .replace(['®', '™'], "");
    let cleaned = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_sort_part_by_part_and_name_their_last_part() {
        let mut keys: Vec<GroupKey> = ["a-b", "a/b", "a", ""].map(GroupKey::from).to_vec();
        keys.sort();
        assert_eq!(keys, ["", "a", "a/b", "a-b"].map(GroupKey::from));
        assert_eq!(GroupKey::from("user.slice/x.scope").name(), "x.scope");
        assert_eq!(GroupKey::from("x.scope").name(), "x.scope");
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_isnt_utf8_keeps_its_own_key() {
        use std::os::unix::ffi::OsStrExt;
        let raw = GroupKey::new(OsStr::from_bytes(b"app.slice/app-\xff.scope"));
        let shown = GroupKey::from("app.slice/app-\u{fffd}.scope");
        assert_eq!(raw.name(), shown.name());
        assert_ne!(raw, shown);
        assert_eq!(raw.as_os_str().as_bytes(), b"app.slice/app-\xff.scope");
    }
}
