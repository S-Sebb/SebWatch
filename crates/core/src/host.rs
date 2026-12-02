//! The one seam between SebWatch and the system it runs on: everything the window reads goes
//! through [`Host`], and [`Native`] is this build's platform. There is one platform per build,
//! so the app names [`Native`] and no `dyn` is involved.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::disk::{Folder, Mount, Progress, Space};
use crate::model::{
    AppName, Capabilities, CpuIoSample, DiskCounter, GroupKey, Igpu, Labels, MemorySnapshot,
    Nvidia, ProcessRow, ProcessSample, Totals, Zswap,
};
use crate::net;

pub trait Host {
    /// The names of the rows whose sources differ by platform.
    const LABELS: Labels;

    fn new() -> Self;

    fn capabilities(&self) -> Capabilities;

    /// Opt-in startup fast path: while `defer` is true, skip expensive optional counter/device
    /// initializations whose rates require two samples anyway (such as Windows PDH disk and
    /// DXGI/PDH GPU queries) so the initial reading finishes quickly.
    fn set_defer_slow_init(&mut self, _defer: bool) {}

    /// Memory split by app; see [`MemorySnapshot`].
    fn memory(&mut self) -> io::Result<MemorySnapshot>;

    /// The whole system's memory, where it can't be split by app.
    fn totals(&mut self) -> io::Result<Totals>;

    /// Swap's size and its free part in bytes, 0 without swap; None when it can't be read.
    fn swap(&mut self) -> Option<(u64, u64)>;

    /// Commit charge and commit limit in bytes: Windows' hard limit on memory. None where
    /// memory isn't limited so.
    fn commit(&mut self) -> Option<(u64, u64)>;

    /// None while memory isn't compressed.
    fn zswap(&mut self) -> Option<Zswap>;

    /// Share of the last 10 s some task waited for memory, 0–100; None where it isn't tracked.
    fn pressure(&mut self) -> Option<f64>;

    /// The CPU and disk counters of `groups`; the empty key reads the whole system, and a
    /// platform that reads it apart from the groups adds it unasked. A group that is gone is
    /// left out.
    fn cpu_io<'a>(&mut self, groups: impl IntoIterator<Item = &'a GroupKey>) -> CpuIoSample;

    /// The group's processes; none once it has gone.
    fn pids(&self, group: &GroupKey) -> Vec<u32>;

    /// The full name of process `pid`, for naming the app it leads.
    fn main_process(&self, pid: u32) -> Option<String>;

    /// The name and icon of the app whose first group is `group`, led by `main_process`.
    fn identify(&mut self, group: &GroupKey, main_process: Option<&str>) -> AppName;

    /// Every process in `groups`. What doesn't change while a process runs is taken from `prev`
    /// rather than read again.
    fn processes(&mut self, groups: &[GroupKey], prev: &ProcessSample) -> ProcessSample;

    /// When the process started, in seconds since the Unix epoch.
    fn started_at(&self, process: &ProcessRow) -> Option<u64>;

    /// The name of the process's user, None when it is this one or unknown.
    fn owner(&mut self, process: &ProcessRow) -> Option<String>;

    /// The NVIDIA GPU, None without one or its driver. Busy shares are averaged over `window`.
    fn nvidia(&mut self, window: Duration) -> Option<Nvidia>;

    /// The Intel or AMD GPU since the last call, None without one. The first call shows no use.
    fn igpu(&mut self) -> Option<Igpu>;

    /// The network helper's counters; an error when it isn't installed or doesn't answer.
    fn net(&mut self) -> io::Result<net::Counters>;

    /// The id the network helper's counters know `group` by.
    fn net_id(&self, group: &GroupKey) -> Option<u64>;

    /// Per-interface cumulative `(rx_bytes, tx_bytes)` across active hardware network interfaces,
    /// keyed by stable interface id (interface name on Linux, `InterfaceLuid` on Windows), read
    /// without requiring the privileged helper. `None` when unreadable.
    fn system_net(&mut self) -> Option<BTreeMap<String, (u64, u64)>>;

    /// Fresh per-physical-disk cumulative read/write byte counters in stable device order.
    /// `None` when unavailable, deferred, or when the current collect failed.
    fn disks(&mut self) -> Option<Vec<DiskCounter>>;

    /// The disks worth showing on the Disk page.
    fn mounts() -> Vec<Mount>;

    /// Every folder under `root` on its disk and the space it takes; with it, the disk's space
    /// as the scan ends. None if cancelled.
    fn scan(root: &Path, progress: &Progress) -> Option<(Folder, Space)>;
}

#[cfg(target_os = "linux")]
pub type Native = crate::linux::Linux;

#[cfg(windows)]
pub type Native = crate::windows::Windows;
