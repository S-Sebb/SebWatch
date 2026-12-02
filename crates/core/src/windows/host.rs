//! The Windows [`Host`]: it keeps the last process table and its grouping, and what doesn't change
//! while a process runs (its image path and package) by PID and start.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::disk::{Folder, Mount, Progress, Space};
use crate::host::Host;
use crate::model::{
    AppName, CLOSED_APPS, Capabilities, CpuIo, CpuIoSample, DiskCounter, GroupKey, Igpu,
    IgpuAppUsage, IgpuUsage, Labels, MemorySnapshot, Nvidia, NvidiaGpu, NvidiaUsage, ProcessRow,
    ProcessSample, SERVICE_ICON, Totals, Zswap,
};
use crate::net;

use super::apps::{self, Extra, Service};
use super::cpu::{self, Cpu};
use super::disk;
use super::gpu::{self, Adapter, Card, GpuQuery};
use super::memory::{self, Counters, Performance};
use super::naming;
use super::net::{self as win_net, EtwTracker};
use super::ntprocess::{self, NtProcess};
use super::pdh::{Lazy, Query};

pub struct Windows {
    /// Drive letters and their devices, for image paths.
    devices: Vec<(String, String)>,
    /// By PID and start.
    known: HashMap<(u32, u64), Known>,
    services: HashMap<u32, Vec<Service>>,
    table: Vec<NtProcess>,
    groups: HashMap<u32, GroupKey>,
    /// Names and icons read from programs' files and packages, which don't change.
    names: HashMap<GroupKey, AppName>,
    /// The page lists: without them memory isn't split by app.
    pdh: Lazy<Counters>,
    gpu: Lazy<Gpu>,
    cpu: Cpu,
    /// The disks' byte counts: without them the Disk tile is unavailable.
    disk: Lazy<Query>,
    /// The last `_Total` disk counters read, for `whole_cpu_io` fallback.
    disk_read: Option<(u64, u64)>,
    /// While true (initial startup reading only), skip slow PDH disk and DXGI/PDH GPU init.
    defer_slow_init: bool,
    /// Whole-system CPU (`GetSystemTimes`) and PDH disk captured alongside `refresh()` so a
    /// subsequent ETW named-pipe wait cannot skew their timestamp relative to `cpu_now`.
    whole_cpu_io: Option<CpuIo>,
    /// Fresh per-disk snapshot captured alongside `whole_cpu_io` in the same PDH collect:
    /// outer `Some` = already attempted this refresh, inner `None` = deferred or PDH failed.
    disks_this_refresh: Option<Option<Vec<DiskCounter>>>,
    /// Per-app and per-process disk and network counters from the `SebWatchHelper` ETW service.
    etw: EtwTracker,
    /// Tracks whether `etw` was already read in this refresh by `cpu_io` or `net` so whichever
    /// runs second reuses the same snapshot without a second pipe round-trip.
    etw_fresh: EtwFresh,
    /// `GetPerformanceInfo` as the last memory reading read it, for the page file and commit.
    perf: Option<Performance>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EtwFresh {
    Stale,
    FromCpuIo,
    FromNet,
}

/// The GPUs and their counters; never built on a machine without a hardware GPU.
struct Gpu {
    adapters: Vec<Adapter>,
    query: GpuQuery,
    /// The last reading and when it was taken, shared by the NVIDIA and the other card's.
    last: Option<(Instant, Vec<Card>)>,
}

impl Gpu {
    fn new() -> io::Result<Self> {
        // DXGI's list doesn't change while the app runs, short of a card plugged in.
        let adapters = gpu::adapters()?;
        if adapters.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no GPU"));
        }
        Ok(Self {
            adapters,
            query: GpuQuery::new()?,
            last: None,
        })
    }
}

/// How long a GPU reading serves both of a refresh's calls.
const GPU_FRESH: Duration = Duration::from_millis(500);

/// What doesn't change while a process runs.
struct Known {
    path: Option<String>,
    /// Its Store package as (family, full name).
    package: Option<(String, String)>,
    /// Its image is a windowed program.
    windowed: bool,
}

impl Windows {
    /// Reads the process table again and groups it into apps.
    pub fn refresh(&mut self) -> io::Result<()> {
        self.table = ntprocess::read()?;
        self.services = apps::services();
        let live: std::collections::HashSet<_> =
            self.table.iter().map(|p| (p.pid, p.create_time)).collect();
        self.known.retain(|k, _| live.contains(k));
        let mut extra = HashMap::new();
        // Drives are read again at most once a refresh, when a path names a device none
        // stands for: a drive mounted since.
        let mut devices_read = false;
        // Deduplicate PE subsystem reads within this refresh (many processes share one `.exe`),
        // without keeping stale results across refreshes if a read transiently fails or changes.
        let mut windowed_paths = HashMap::new();
        for p in &self.table {
            let key = (p.pid, p.create_time);
            if !self.known.contains_key(&key) {
                let nt = ntprocess::nt_image_path(p.pid);
                let mut path = nt.as_ref().map(|nt| ntprocess::dos_path(nt, &self.devices));
                if path.as_ref().is_some_and(|p| p.starts_with(r"\Device\")) && !devices_read {
                    self.devices = ntprocess::devices();
                    devices_read = true;
                    path = nt.as_ref().map(|nt| ntprocess::dos_path(nt, &self.devices));
                }
                let package = naming::package_of(p.pid);
                let windowed = path
                    .as_deref()
                    .is_some_and(|p| cached_windowed(&mut windowed_paths, p, windowed));
                self.known.insert(
                    key,
                    Known {
                        path,
                        package,
                        windowed,
                    },
                );
            }
            let known = &self.known[&key];
            extra.insert(
                p.pid,
                Extra {
                    services: self
                        .services
                        .get(&p.pid)
                        .map(|s| s.iter().map(|s| s.name.clone()).collect())
                        .unwrap_or_default(),
                    package: known.package.as_ref().map(|(family, _)| family.clone()),
                    path: known.path.clone(),
                    windowed: known.windowed,
                },
            );
        }
        self.groups = apps::group(&self.table, &extra);
        self.cpu.update(&self.table, &self.groups);
        self.etw_fresh = EtwFresh::Stale;
        Ok(())
    }

    /// Reads the Windows ETW helper once per refresh regardless of whether `cpu_io` or `net` runs
    /// first, while standalone loops calling only one of them always read fresh.
    fn poll_etw(&mut self, caller: EtwFresh) {
        let reuse = matches!(
            (self.etw_fresh, caller),
            (EtwFresh::FromCpuIo, EtwFresh::FromNet) | (EtwFresh::FromNet, EtwFresh::FromCpuIo)
        );
        if reuse {
            self.etw_fresh = EtwFresh::Stale;
            return;
        }
        let reading = win_net::read(win_net::PIPE);
        self.etw.update(reading, &self.table, &self.groups);
        self.etw_fresh = caller;
    }

    fn sample_whole_cpu_io(&mut self) -> Option<CpuIo> {
        let disk = if self.defer_slow_init {
            self.disks_this_refresh = Some(None);
            None
        } else {
            match self.disk.get(cpu::disk_query).and_then(cpu::disk_sample) {
                Ok(sample) => {
                    self.disks_this_refresh =
                        Some((!sample.disks.is_empty()).then_some(sample.disks));
                    let total = sample
                        .total
                        .ok_or_else(|| io::Error::other("PDH _Total disk counter incomplete"));
                    cpu::disk_or_last(total, &mut self.disk_read)
                }
                Err(e) => {
                    self.disks_this_refresh = Some(None);
                    cpu::disk_or_last(Err(e), &mut self.disk_read)
                }
            }
        };
        cpu::busy().ok().map(|busy| cpu::cpu_io(busy, disk))
    }

    /// Every card's use, read anew unless the last reading is from this refresh.
    fn cards(&mut self) -> Vec<Card> {
        if self.defer_slow_init {
            return Vec::new();
        }
        let Ok(g) = self.gpu.get(Gpu::new) else {
            return Vec::new();
        };
        let now = Instant::now();
        match &g.last {
            Some((at, cards)) if now - *at < GPU_FRESH => cards.clone(),
            _ => {
                let cards = g
                    .query
                    .read()
                    .map(|c| gpu::cards(&g.adapters, &c, &self.groups))
                    .unwrap_or_default();
                g.last = Some((now, cards.clone()));
                cards
            }
        }
    }

    /// The last table read.
    pub fn table(&self) -> &[NtProcess] {
        &self.table
    }

    /// The group of each process in [`Windows::table`] but the kernel's, by PID.
    pub fn groups(&self) -> &HashMap<u32, GroupKey> {
        &self.groups
    }

    /// The group's processes, oldest first: the first is the one that started the app.
    fn members(&self, group: &GroupKey) -> Vec<&NtProcess> {
        let mut members: Vec<_> = self
            .table
            .iter()
            .filter(|p| self.groups.get(&p.pid) == Some(group))
            .collect();
        members.sort_by_key(|p| p.create_time);
        members
    }

    /// The group's name and icon, and whether they came from what the system says about it (its
    /// program's path or its package) and can be kept. A service's are never kept: its "+N
    /// services" changes as the services in its process start and stop.
    fn name(&self, group: &GroupKey) -> (AppName, bool) {
        let key = group.as_os_str().to_string_lossy();
        let members = self.members(group);
        let known = |p: &&NtProcess| self.known.get(&(p.pid, p.create_time));
        let app = |name: String, icon: String, detail| AppName {
            name,
            icon,
            agents: false,
            detail,
        };
        if let Some(service) = key.strip_prefix("svc:") {
            // The process that runs it, and every service there.
            let running = members.iter().find_map(|p| {
                self.services
                    .get(&p.pid)
                    .filter(|s| s.iter().any(|s| s.name == service))
            });
            let name = running
                .and_then(|s| s.iter().find(|s| s.name == service))
                .map_or(service.to_string(), |s| {
                    naming::service_name(&s.name, &s.display_name)
                });
            let detail = running.and_then(|s| naming::more_services(s.len()));
            return (app(name, SERVICE_ICON.into(), detail), false);
        }
        if let Some(family) = key.strip_prefix("pkg:") {
            let full = members
                .iter()
                .find_map(|p| known(p)?.package.as_ref().map(|(_, full)| full.clone()));
            let (name, logo) = full.as_deref().map_or((None, None), naming::package_name);
            let identity = family.split('_').next().unwrap_or(family);
            let named = app(
                name.unwrap_or_else(|| identity.into()),
                logo.map_or(SERVICE_ICON.into(), |l| l.to_string_lossy().into_owned()),
                None,
            );
            return (named, full.is_some());
        }
        // A program: its path as the system spells it, from the process that started it.
        let path = members.first().and_then(|p| known(p)?.path.clone());
        match path.filter(|p| p.contains('\\')) {
            Some(path) => (app(naming::exe_name(&path), path.clone(), None), true),
            // No file to read (System's children, a process gone): the key's image name.
            None => {
                let image = key.trim_start_matches("exe:");
                let named = app(
                    naming::program_name(image, None, None),
                    SERVICE_ICON.into(),
                    None,
                );
                (named, false)
            }
        }
    }
}

/// Whether the program at `path` is windowed, from its header; false where it can't be read.
fn windowed(path: &str) -> bool {
    use std::io::Read;
    let mut head = Vec::with_capacity(4096);
    let read = std::fs::File::open(path).and_then(|f| f.take(4096).read_to_end(&mut head));
    read.is_ok() && apps::windowed(&head) == Some(true)
}

/// Looks up `path` in `cache` (lowercased), calling `read` at most once per unique path.
fn cached_windowed(
    cache: &mut HashMap<String, bool>,
    path: &str,
    read: impl FnOnce(&str) -> bool,
) -> bool {
    let key = path.to_lowercase();
    if let Some(&cached) = cache.get(&key) {
        return cached;
    }
    let result = read(path);
    cache.insert(key, result);
    result
}

impl Host for Windows {
    const LABELS: Labels = Labels {
        swap: "Page file",
        compressed: "Compressed memory",
        file_cache: "File cache/available",
        kernel: "Kernel, drivers and unattributed",
        closed_apps: CLOSED_APPS,
    };

    fn new() -> Self {
        Self {
            devices: ntprocess::devices(),
            known: HashMap::new(),
            services: HashMap::new(),
            table: Vec::new(),
            groups: HashMap::new(),
            names: HashMap::new(),
            pdh: Lazy::NotBuilt,
            gpu: Lazy::NotBuilt,
            cpu: Cpu::default(),
            disk: Lazy::NotBuilt,
            disk_read: None,
            defer_slow_init: false,
            whole_cpu_io: None,
            disks_this_refresh: None,
            etw: EtwTracker::default(),
            etw_fresh: EtwFresh::Stale,
            perf: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            splits_by_app: !self.pdh.failed(),
            app_swap_and_cache: false,
            app_cpu: true,
            app_disk: self.etw.available(),
            processes: true,
        }
    }

    fn set_defer_slow_init(&mut self, defer: bool) {
        self.defer_slow_init = defer;
    }

    fn memory(&mut self) -> io::Result<MemorySnapshot> {
        // The queries first: the table's CPU times must be read as close as can be to when the
        // window takes the time of the reading.
        self.pdh.get(Counters::new)?;
        if !self.defer_slow_init {
            let _ = self.disk.get(cpu::disk_query);
        }
        self.refresh()?;
        self.whole_cpu_io = self.sample_whole_cpu_io();
        let perf = *self.perf.insert(memory::performance()?);
        let system = self.pdh.get(Counters::new)?.system(&perf)?;
        Ok(memory::snapshot(&self.table, &self.groups, &system))
    }

    /// Without the page lists: free and standby pages are one, Free.
    fn totals(&mut self) -> io::Result<Totals> {
        if !self.defer_slow_init {
            let _ = self.disk.get(cpu::disk_query);
        }
        self.refresh()?;
        self.whole_cpu_io = self.sample_whole_cpu_io();
        let perf = *self.perf.insert(memory::performance()?);
        Ok(Totals {
            total: perf.total,
            free: perf.available,
            file_cache: 0,
            kernel_caches: 0,
            zswap_pool: memory::compressed(&self.table),
        })
    }

    fn swap(&mut self) -> Option<(u64, u64)> {
        let (size, used) = memory::page_file(self.perf?.page_size).ok()?;
        Some((size, size.saturating_sub(used)))
    }

    fn commit(&mut self) -> Option<(u64, u64)> {
        self.perf.map(|p| (p.commit, p.commit_limit))
    }

    fn zswap(&mut self) -> Option<Zswap> {
        None
    }

    fn pressure(&mut self) -> Option<f64> {
        None
    }

    /// The groups' CPU from the last table, their disk counters from the ETW helper when it is
    /// running, and always the whole system's CPU and PDH disk under the empty key. The disk
    /// query is built by the last reading.
    fn cpu_io<'a>(&mut self, groups: impl IntoIterator<Item = &'a GroupKey>) -> CpuIoSample {
        self.poll_etw(EtwFresh::FromCpuIo);
        let mut sample = self.cpu.sample(groups);
        if self.etw.available() {
            for (group, counters) in &mut sample {
                counters.io = self.etw.disk(group);
            }
        }
        if let Some(whole) = self
            .whole_cpu_io
            .take()
            .or_else(|| self.sample_whole_cpu_io())
        {
            sample.insert(GroupKey::default(), whole);
        }
        sample
    }

    fn pids(&self, group: &GroupKey) -> Vec<u32> {
        self.members(group).iter().map(|p| p.pid).collect()
    }

    fn main_process(&self, pid: u32) -> Option<String> {
        Some(self.table.iter().find(|p| p.pid == pid)?.name.clone())
    }

    /// From the group alone: its key names the service, package or program.
    fn identify(&mut self, group: &GroupKey, _main_process: Option<&str>) -> AppName {
        if let Some(name) = self.names.get(group) {
            return name.clone();
        }
        let (name, keep) = self.name(group);
        if keep {
            self.names.insert(group.clone(), name.clone());
        }
        name
    }

    /// From the last table, so an app's processes sum to its RAM.
    fn processes(&mut self, groups: &[GroupKey], _prev: &ProcessSample) -> ProcessSample {
        cpu::processes(&self.table, &self.groups, groups, |p| {
            self.known.get(&(p.pid, p.create_time))?.path.clone()
        })
    }

    fn started_at(&self, process: &ProcessRow) -> Option<u64> {
        Some(cpu::unix_seconds(process.start))
    }

    fn owner(&mut self, _process: &ProcessRow) -> Option<String> {
        None
    }

    /// Never asleep: read whatever its state. An iGPU in D3 stayed asleep through these
    /// counters; whether they wake a sleeping NVIDIA dGPU is unmeasured.
    fn nvidia(&mut self, _window: Duration) -> Option<Nvidia> {
        let card = self
            .cards()
            .into_iter()
            .find(|c| c.adapter.vendor == gpu::NVIDIA)?;
        Some(Nvidia::Awake(NvidiaGpu {
            name: card.adapter.name,
            vram_used_bytes: card.dedicated_used,
            vram_total_bytes: card.adapter.dedicated,
            utilization_percent: Some(card.busy_percent.round() as u32),
            apps: card
                .apps
                .into_iter()
                .map(|(group, u)| {
                    let usage = NvidiaUsage {
                        vram_bytes: u.dedicated,
                        sm_percent: u.busy_percent,
                    };
                    (group, usage)
                })
                .collect(),
        }))
    }

    /// The Intel or AMD card with the most memory of its own: a discrete one over the
    /// integrated.
    fn igpu(&mut self) -> Option<Igpu> {
        let card = self
            .cards()
            .into_iter()
            .filter(|c| c.adapter.other_vendor().is_some())
            .max_by_key(|c| c.adapter.dedicated)?;
        let size = card.adapter.dedicated;
        let vendor = card.adapter.other_vendor()?;
        let memory_total = card.adapter.dedicated.saturating_add(card.adapter.shared);
        let memory_used = card
            .shared_used
            .map(|shared| card.dedicated_used.saturating_add(shared));
        Some(Igpu {
            vendor,
            name: card.adapter.name,
            usage: IgpuUsage {
                busy_percent: card.busy_percent,
                whole_device: true,
                apps: card
                    .apps
                    .into_iter()
                    .map(|(group, u)| {
                        let usage = IgpuAppUsage {
                            busy_percent: u.busy_percent,
                            memory_bytes: u.dedicated + u.shared,
                            dedicated_bytes: u.dedicated,
                        };
                        (group, usage)
                    })
                    .collect(),
            },
            unreadable: Default::default(),
            vram: (size >= gpu::VRAM_BAR_MIN).then_some((card.dedicated_used, size)),
            memory_used,
            memory_total: (memory_total > 0).then_some(memory_total),
        })
    }

    fn net(&mut self) -> io::Result<net::Counters> {
        self.poll_etw(EtwFresh::FromNet);
        self.etw.net()
    }

    fn net_id(&self, group: &GroupKey) -> Option<u64> {
        self.etw.net_id(group)
    }

    fn system_net(&mut self) -> Option<BTreeMap<String, (u64, u64)>> {
        win_net::system_net()
    }

    fn disks(&mut self) -> Option<Vec<DiskCounter>> {
        if let Some(sampled) = self.disks_this_refresh.take() {
            return sampled;
        }
        if self.defer_slow_init {
            return None;
        }
        self.disk
            .get(cpu::disk_query)
            .and_then(cpu::disk_sample)
            .ok()
            .and_then(|s| (!s.disks.is_empty()).then_some(s.disks))
    }

    fn mounts() -> Vec<Mount> {
        disk::mounts()
    }

    fn scan(root: &Path, progress: &Progress) -> Option<(Folder, Space)> {
        disk::scan(root, progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, name: &str) -> NtProcess {
        NtProcess {
            pid,
            parent: 0,
            session: 0,
            create_time: u64::from(pid),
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

    fn service(name: &str, display_name: &str) -> Service {
        Service {
            name: name.into(),
            display_name: display_name.into(),
        }
    }

    #[test]
    fn names_follow_services_and_paths_learnt_later() {
        let mut host = Windows::new();
        let (svc, exe) = (GroupKey::from("svc:BITS"), GroupKey::from("exe:cmd.exe"));
        host.table = vec![process(10, "svchost.exe"), process(20, "cmd.exe")];
        host.groups = HashMap::from([(10, svc.clone()), (20, exe.clone())]);
        host.services = HashMap::from([(
            10,
            vec![service("BITS", "Background Intelligent Transfer Service")],
        )]);
        let first = host.identify(&svc, None);
        assert_eq!(first.detail, None);

        // A service starts in the same process.
        host.services
            .get_mut(&10)
            .unwrap()
            .push(service("wuauserv", "Windows Update"));
        assert_eq!(
            host.identify(&svc, None).detail.as_deref(),
            Some("+1 service")
        );

        // Named from the process's name until its path is known, then from its file.
        assert_eq!(host.identify(&exe, None).name, "cmd");
        host.known.insert(
            (20, 20),
            Known {
                path: Some(r"C:\Windows\System32\cmd.exe".into()),
                package: None,
                windowed: false,
            },
        );
        let named = host.identify(&exe, None);
        assert_ne!(named.name, "cmd");
        assert_eq!(named.icon, r"C:\Windows\System32\cmd.exe");
    }

    #[test]
    fn windowed_paths_caches_case_insensitively() {
        let mut cache = HashMap::new();
        let mut calls = 0usize;
        let run = |cache: &mut HashMap<String, bool>, calls: &mut usize, path: &str, result| {
            cached_windowed(cache, path, |_| {
                *calls += 1;
                result
            })
        };

        assert!(run(
            &mut cache,
            &mut calls,
            r"C:\Program Files\App\App.exe",
            true
        ));
        assert!(run(
            &mut cache,
            &mut calls,
            r"c:\program files\app\app.exe",
            false
        ));
        assert_eq!(calls, 1);

        assert!(!run(
            &mut cache,
            &mut calls,
            r"C:\Windows\System32\conhost.exe",
            false
        ));
        assert!(!run(
            &mut cache,
            &mut calls,
            r"C:\WINDOWS\SYSTEM32\CONHOST.EXE",
            true
        ));
        assert_eq!(calls, 2);
    }

    #[test]
    fn defer_slow_init_leaves_disk_and_gpu_unbuilt() {
        let mut host = Windows::new();
        host.set_defer_slow_init(true);
        assert!(host.cards().is_empty());
        assert!(matches!(host.gpu, Lazy::NotBuilt));
        let whole = host.sample_whole_cpu_io().expect("GetSystemTimes");
        assert_eq!(whole.io, None);
        assert!(matches!(host.disk, Lazy::NotBuilt));
    }
}
