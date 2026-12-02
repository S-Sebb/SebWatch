//! Readings of this PC from `sebwatch-core`, turned into the window's snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::time::{Duration, Instant};

use sebwatch_core::accounting;
use sebwatch_core::host::{Host, Native};
use sebwatch_core::model::{
    AppMemory, CLOSED_APPS, CpuIoSample, DiskCounter, GroupKey, Igpu as IgpuReading, Nvidia,
    NvidiaGpu, ProcessRow, ProcessSample, Rates,
};
use sebwatch_core::net;

use crate::model::{App, Closed, DiskRate, Exited, Igpu, Part, Snapshot, Unreadable};

type AppDiskSnapshot = (Instant, BTreeMap<GroupKey, (u64, u64)>);
type SysNetSnapshot = (Instant, BTreeMap<String, (u64, u64)>);

struct DiskBaseline {
    at: Instant,
    read_bytes: u64,
    write_bytes: u64,
    missed: u8,
}

#[derive(Default)]
struct DiskTracker {
    /// Per-disk baseline timestamp and counters, updated individually so a single disk missing
    /// one PDH channel keeps its previous baseline and timestamp across that tick.
    baselines: BTreeMap<String, DiskBaseline>,
    /// Last fresh display order `(id, label)` for emitting `0 B/s` on a failed collect (`None`).
    order: Vec<(String, String)>,
}

pub struct Reader {
    host: Native,
    /// The last CPU and disk counters, to turn the next ones into rates.
    last: Option<(Instant, CpuIoSample)>,
    /// The last fresh per-app disk counters and timestamp, kept separate from `last` so a
    /// tolerated transient helper outage (`Counters::cached`) doesn't advance the baseline
    /// timestamp and cause a rate spike on recovery.
    last_app_disk: Option<AppDiskSnapshot>,
    /// Per-physical-disk baselines and timestamps, for the multi-disk Disk tile.
    last_disks: DiskTracker,
    /// The last fresh per-interface network counters `(rx_bytes, tx_bytes)`, for the Network tile.
    last_sys_net: Option<SysNetSnapshot>,
    /// The last process sample of each expanded app, for its processes' CPU.
    drills: HashMap<String, (Instant, ProcessSample)>,
    cores: u32,
    /// The last NVIDIA reading and when it was taken, reused while the next NVML read isn't due.
    gpu: Option<(Instant, Nvidia)>,
    /// This user's home folder, for processes' details lines.
    home: String,
    /// The network helper's last fresh counters, to turn the next ones into rates.
    net: Option<(Instant, net::Counters)>,
}

/// Network (and on Windows, per-process disk) rates since the last refresh, bytes/s, from the
/// helper.
#[derive(Default)]
struct NetRates {
    /// The helper's, empty when it didn't say.
    version: String,
    cgroups: HashMap<u64, (f64, f64)>,
    /// Keyed by (cgroup id, PID).
    processes: HashMap<(u64, u32), (f64, f64)>,
    /// Per-process disk bytes/s (read, write), Some when the helper reports disk I/O (Windows
    /// ETW). None on Linux.
    disk: Option<HashMap<u32, (f64, f64)>>,
}

impl NetRates {
    /// Rates over `secs` between two answers. The helper reads its process counters before its
    /// groups', so a burst between the two reads shows in its app's total one refresh before its
    /// process: the processes may add up to more than their app for a refresh, and the
    /// leftover row then shows zero, rather than raising the app, which would count the burst
    /// twice.
    fn between(prev: &net::Counters, cur: &net::Counters, secs: f64) -> NetRates {
        NetRates {
            version: cur.version.clone(),
            cgroups: net::rates(&prev.groups, &cur.groups, secs),
            processes: net::rates(&prev.processes, &cur.processes, secs),
            disk: cur.disk.as_ref().map(|cur_disk| {
                let empty = HashMap::new();
                let prev_disk = prev.disk.as_ref().unwrap_or(&empty);
                net::rates(prev_disk, cur_disk, secs)
            }),
        }
    }

    /// A cgroup's traffic, by its id (`net::cgroup_id`).
    fn group(&self, id: Option<u64>) -> (u64, u64) {
        id.and_then(|id| self.cgroups.get(&id))
            .map_or((0, 0), |&(rx, tx)| (rx as u64, tx as u64))
    }

    /// A process's traffic on its sockets in the cgroup `id` (the one it is listed under).
    fn process(&self, id: Option<u64>, pid: u32) -> (u64, u64) {
        id.and_then(|id| self.processes.get(&(id, pid)))
            .map_or((0, 0), |&(rx, tx)| (rx as u64, tx as u64))
    }

    /// A process's disk use (read + write bytes/s) when the helper reports per-process disk I/O
    /// (Windows ETW); `None` when it doesn't (Linux).
    fn process_disk(&self, pid: u32) -> Option<u64> {
        let map = self.disk.as_ref()?;
        Some(map.get(&pid).map_or(0, |&(r, w)| (r + w) as u64))
    }
}

fn add((a, b): (u64, u64), (c, d): (u64, u64)) -> (u64, u64) {
    (a + c, b + d)
}

/// The NVIDIA GPU as read this refresh.
struct GpuReading {
    name: Option<String>,
    gpu: Option<NvidiaGpu>,
    asleep: bool,
    /// Awake, but the driver didn't answer.
    unavailable: bool,
}

/// How often NVML is read while the dGPU sits idle. Every read starts NVML, which may restart the
/// driver's idle timer; reading less often gives an idle dGPU its chance to runtime-suspend.
const IDLE_NVML_REFRESH: Duration = Duration::from_secs(10);

/// Whether NVML is read again, `since` the `last` reading: at once unless that reading found the
/// GPU awake and idle (0%, no process using memory or the GPU), then after `IDLE_NVML_REFRESH`.
/// An asleep GPU is checked every refresh, which reads only sysfs.
fn nvml_due(last: &Nvidia, since: Duration) -> bool {
    let idle = |gpu: &NvidiaGpu| {
        gpu.utilization_percent.unwrap_or(0) == 0
            && gpu
                .apps
                .values()
                .all(|a| a.vram_bytes == 0 && a.sm_percent == 0.0)
    };
    !matches!(last, Nvidia::Awake(gpu) if idle(gpu)) || since >= IDLE_NVML_REFRESH
}

fn gpu_reading(nvidia: Option<Nvidia>) -> GpuReading {
    let (name, gpu, asleep, unavailable) = match nvidia {
        Some(Nvidia::Awake(gpu)) => (gpu.name.clone(), Some(gpu), false, false),
        Some(Nvidia::Asleep(name)) => (name, None, true, false),
        Some(Nvidia::NotAnswering(name)) => (name, None, false, true),
        None => (None, None, false, false),
    };
    GpuReading {
        name,
        gpu,
        asleep,
        unavailable,
    }
}

/// A group's disk use in bytes/s, None without `io.stat`.
fn disk(r: &Rates) -> Option<u64> {
    r.io.map(|(read, write)| (read + write) as u64)
}

/// The sum of the known figures, None when none is.
fn sum_known(figures: impl Iterator<Item = Option<u64>>) -> Option<u64> {
    figures.fold(None, |sum, f| match (sum, f) {
        (None, f) => f,
        (s, None) => s,
        (Some(s), Some(f)) => Some(s + f),
    })
}

/// Compute network (and optional per-process disk) rates from `counters` at `now`, advancing
/// `last` only on fresh readings (`!counters.cached`). When `counters.cached` is true (a
/// tolerated transient helper error), return zero rates and leave `last`'s timestamp untouched so
/// the next fresh sample divides accumulated bytes by the full elapsed interval.
fn net_rates_step(
    last: &mut Option<(Instant, net::Counters)>,
    counters: net::Counters,
    now: Instant,
) -> NetRates {
    if counters.cached {
        return NetRates::between(&counters, &counters, 0.0);
    }
    let (prev, secs) = match last.as_ref() {
        Some((then, prev)) if prev.generation == counters.generation => {
            (prev, (now - *then).as_secs_f64())
        }
        _ => (&counters, 0.0),
    };
    let rates = NetRates::between(prev, &counters, secs);
    *last = Some((now, counters));
    rates
}

/// Apply per-app (non-whole-system) disk rates from `sample` onto `rates`. While `cached` is
/// true, keep `last_app_disk` untouched and report 0 B/s so recovery divides accumulated bytes
/// by the full elapsed interval rather than a single refresh.
fn apply_app_disk_rates(
    last_app_disk: &mut Option<AppDiskSnapshot>,
    sample: &CpuIoSample,
    rates: &mut BTreeMap<GroupKey, Rates>,
    now: Instant,
    cached: bool,
) {
    let whole = GroupKey::default();
    let cur: BTreeMap<GroupKey, (u64, u64)> = sample
        .iter()
        .filter(|(k, _)| **k != whole)
        .filter_map(|(k, c)| c.io.map(|io| (k.clone(), io)))
        .collect();
    if cur.is_empty() {
        if !cached {
            *last_app_disk = None;
        }
        return;
    }
    if cached {
        for k in cur.keys() {
            rates.entry(k.clone()).or_default().io = Some((0.0, 0.0));
        }
        return;
    }
    let prev = last_app_disk.as_ref();
    for (k, &(r, w)) in &cur {
        let io_rate = match prev.and_then(|(then, map)| {
            let secs = (now - *then).as_secs_f64();
            (secs > 0.0).then(|| map.get(k).map(|&(r0, w0)| (r0, w0, secs)))?
        }) {
            Some((r0, w0, secs)) => (
                r.saturating_sub(r0) as f64 / secs,
                w.saturating_sub(w0) as f64 / secs,
            ),
            None => (0.0, 0.0),
        };
        rates.entry(k.clone()).or_default().io = Some(io_rate);
    }
    *last_app_disk = Some((now, cur));
}

/// Computes system-wide `(down_bytes_per_s, up_bytes_per_s)` from per-interface cumulative
/// counters. Returns `Some((0, 0))` on the very first valid reading (establishing the baseline
/// without flashing "Network unavailable"), baselines newly appearing interfaces at zero so
/// reconnects or fallback changes never spike by lifetime counters, and preserves the baseline
/// timestamp on transient read failures (`None`) so recovery divides by the full elapsed interval.
fn sys_net_step(
    last: &mut Option<SysNetSnapshot>,
    sample: Option<BTreeMap<String, (u64, u64)>>,
    now: Instant,
) -> Option<(u64, u64)> {
    let cur = sample?;
    let rate = match last.as_ref() {
        Some((then, prev)) => {
            let secs = now.saturating_duration_since(*then).as_secs_f64();
            if secs > 0.0 {
                let (mut rx_delta, mut tx_delta) = (0u64, 0u64);
                for (iface, &(rx, tx)) in &cur {
                    if let Some(&(prev_rx, prev_tx)) = prev.get(iface) {
                        rx_delta = rx_delta.saturating_add(rx.saturating_sub(prev_rx));
                        tx_delta = tx_delta.saturating_add(tx.saturating_sub(prev_tx));
                    }
                }
                (
                    (rx_delta as f64 / secs) as u64,
                    (tx_delta as f64 / secs) as u64,
                )
            } else {
                (0, 0)
            }
        }
        None => (0, 0),
    };
    *last = Some((now, cur));
    Some(rate)
}

/// Computes per-physical-disk `(read + write)` bytes/s from cumulative disk counters. The first
/// reading of a disk reports `0` bytes/s while preserving its label. Each disk keeps its own
/// baseline timestamp and counters so:
/// - On a failed collect (`None`), all baselines stay untouched and the previously known disks
///   report `0` bytes/s so recovery divides by the full elapsed interval.
/// - When a single disk is transiently absent for one fresh read (e.g. missing one PDH channel),
///   its baseline and timestamp stay intact for its next reading; disks absent for more than one
///   consecutive fresh read are pruned.
fn disk_rates_step(
    tracker: &mut DiskTracker,
    sample: Option<Vec<DiskCounter>>,
    now: Instant,
) -> Vec<DiskRate> {
    let Some(counters) = sample else {
        return tracker
            .order
            .iter()
            .map(|(id, label)| DiskRate {
                id: id.clone(),
                label: label.clone(),
                bytes_per_s: 0,
            })
            .collect();
    };
    let mut seen = HashSet::with_capacity(counters.len());
    let mut rates = Vec::with_capacity(counters.len());
    let mut order = Vec::with_capacity(counters.len());
    for c in counters {
        let bytes_per_s = tracker
            .baselines
            .get(&c.id)
            .and_then(|prev| {
                let secs = now.saturating_duration_since(prev.at).as_secs_f64();
                (secs > 0.0).then(|| {
                    let delta = c
                        .read_bytes
                        .saturating_sub(prev.read_bytes)
                        .saturating_add(c.write_bytes.saturating_sub(prev.write_bytes));
                    (delta as f64 / secs) as u64
                })
            })
            .unwrap_or(0);
        seen.insert(c.id.clone());
        tracker.baselines.insert(
            c.id.clone(),
            DiskBaseline {
                at: now,
                read_bytes: c.read_bytes,
                write_bytes: c.write_bytes,
                missed: 0,
            },
        );
        order.push((c.id.clone(), c.label.clone()));
        rates.push(DiskRate {
            id: c.id,
            label: c.label,
            bytes_per_s,
        });
    }
    tracker.baselines.retain(|id, entry| {
        if seen.contains(id) {
            true
        } else {
            entry.missed = entry.missed.saturating_add(1);
            entry.missed <= 1
        }
    });
    tracker.order = order;
    rates
}

impl Reader {
    pub fn new() -> Self {
        Self {
            host: Native::new(),
            last: None,
            last_app_disk: None,
            last_disks: DiskTracker::default(),
            last_sys_net: None,
            drills: HashMap::new(),
            cores: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            gpu: None,
            home: std::env::home_dir()
                .map(|h| h.to_string_lossy().into_owned())
                .unwrap_or_default(),
            net: None,
        }
    }

    /// Rates from the network helper, whether they came from cached counters on a tolerated
    /// transient error, and the instant the helper replied; None when the helper isn't installed
    /// or doesn't answer. The first answer, and the first after the counters restarted, is the
    /// baseline and shows no traffic.
    fn read_net(&mut self) -> Option<(NetRates, bool, Instant)> {
        let Ok(counters) = self.host.net() else {
            self.net = None;
            return None;
        };
        let now = Instant::now();
        let cached = counters.cached;
        let rates = net_rates_step(&mut self.net, counters, now);
        Some((rates, cached, now))
    }

    /// The NVIDIA GPU this refresh: read anew when due (`nvml_due`), else the last reading.
    fn read_gpu(&mut self, interval: Duration) -> GpuReading {
        let now = Instant::now();
        let nvidia = match &self.gpu {
            // On Windows the counters are read every refresh anyway (`igpu`) and don't wake it.
            Some((at, last)) if !cfg!(windows) && !nvml_due(last, now - *at) => Some(last.clone()),
            _ => {
                let nvidia = self.host.nvidia(interval);
                self.gpu = nvidia.clone().map(|n| (now, n));
                nvidia
            }
        };
        gpu_reading(nvidia)
    }

    /// CPU and disk rates of `groups` since the last call, and the whole CPU and disk use: the
    /// whole system's (the empty key) where the host reads it, else the groups' sums; None when
    /// no group's CPU, or no group's disk, could be read. The first call shows no use: rates
    /// need two samples. `cpu_now` timestamps CPU and whole-system counters separately from
    /// `disk_now` (which follows the helper's reply on Windows so pipe latency cannot skew CPU
    /// rates).
    fn rates<'a>(
        &mut self,
        groups: impl IntoIterator<Item = &'a GroupKey>,
        cpu_now: Instant,
        disk_now: Instant,
        app_disk_cached: bool,
    ) -> (BTreeMap<GroupKey, Rates>, Option<f32>, Option<u64>) {
        let sample = self.host.cpu_io(groups);
        let mut rates = match &self.last {
            Some((then, before)) => accounting::rates(before, &sample, cpu_now - *then),
            None => BTreeMap::new(),
        };
        apply_app_disk_rates(
            &mut self.last_app_disk,
            &sample,
            &mut rates,
            disk_now,
            app_disk_cached,
        );
        let whole = GroupKey::default();
        let (cpu, disk) = match sample.get(&whole) {
            Some(counters) => {
                let rate = rates.get(&whole).copied().unwrap_or_default();
                (
                    Some(rate.cpu_cores),
                    counters.io.map(|_| disk(&rate).unwrap_or(0)),
                )
            }
            None => {
                let io = sample.values().any(|c| c.io.is_some());
                (
                    (!sample.is_empty()).then(|| rates.values().map(|r| r.cpu_cores).sum()),
                    io.then(|| rates.values().filter_map(disk).sum()),
                )
            }
        };
        self.last = Some((cpu_now, sample));
        (rates, cpu.map(|c| c as f32), disk)
    }

    /// A process's structured details: its user when not this one, its start time and its command
    /// line with the home folder as `~`. A kernel thread has no command line.
    fn about(&mut self, p: &ProcessRow) -> crate::model::ProcessAbout {
        crate::model::ProcessAbout {
            owner: self.host.owner(p),
            started: self
                .host
                .started_at(p)
                .map(|at| crate::clock::started(at as i64)),
            args: (!p.args.is_empty()).then(|| home_as_tilde(&p.args, &self.home)),
        }
    }

    /// First startup reading: defers slow optional counter/device initializations (Windows PDH
    /// disk and DXGI/PDH GPU queries, whose rates need two samples anyway) so the first frame can
    /// render immediately; subsequent [`read`](Self::read) calls initialize them in the background.
    pub fn read_initial(
        &mut self,
        interval: Duration,
        expanded: &HashSet<String>,
    ) -> io::Result<Snapshot> {
        self.host.set_defer_slow_init(true);
        let result = self.read(interval, expanded);
        self.host.set_defer_slow_init(false);
        result
    }

    /// `expanded` holds the keys of the apps whose processes are shown.
    pub fn read(&mut self, interval: Duration, expanded: &HashSet<String>) -> io::Result<Snapshot> {
        if !self.host.capabilities().splits_by_app {
            return self.read_unsplit(interval);
        }
        let mem = self.host.memory()?;
        // Capture CPU's timestamp right after `memory()` (before any helper pipe wait): on
        // Windows `memory()` already captured app CPU, whole-system CPU, and PDH whole disk, so
        // up to 1 s of ETW pipe latency cannot skew CPU rates; on Linux `cpu_io` runs right here
        // before `read_net()`.
        let now = Instant::now();
        let (rates, cpu_used, disk_per_s, traffic) = if cfg!(windows) {
            let net_reading = self.read_net();
            let app_disk_cached = net_reading.as_ref().is_some_and(|(_, cached, _)| *cached);
            let (traffic, disk_now) = match net_reading {
                Some((rates, _, at)) => (Some(rates), at),
                None => (None, now),
            };
            let (rates, cpu_used, disk_per_s) = self.rates(
                mem.apps.iter().flat_map(|a| &a.groups),
                now,
                disk_now,
                app_disk_cached,
            );
            (rates, cpu_used, disk_per_s, traffic)
        } else {
            let (rates, cpu_used, disk_per_s) =
                self.rates(mem.apps.iter().flat_map(|a| &a.groups), now, now, false);
            let traffic = self.read_net().map(|(rates, _, _)| rates);
            (rates, cpu_used, disk_per_s, traffic)
        };
        // A sleeping NVIDIA GPU is idle: 0%, and no VRAM figure without waking it.
        let GpuReading {
            name: nvidia_name,
            gpu,
            asleep,
            unavailable,
        } = self.read_gpu(interval);
        let igpu = self.host.igpu();
        let igpu_vram = vram_of_igpu(gpu.is_some() || asleep || unavailable, igpu.as_ref());
        let disks_now = if cfg!(windows) { now } else { Instant::now() };
        let disks = disk_rates_step(&mut self.last_disks, self.host.disks(), disks_now);
        let net_now = Instant::now();
        let sys_net_per_s = sys_net_step(&mut self.last_sys_net, self.host.system_net(), net_now);
        // Read after `net` and `cpu_io`: on Windows, `app_disk` follows whether the ETW helper
        // answered this refresh.
        let capabilities = self.host.capabilities();

        let rate = |group: &GroupKey| rates.get(group).copied().unwrap_or_default();
        // Processes are read only for expanded apps; one that folds up forgets its last sample.
        self.drills.retain(|key, _| expanded.contains(key));
        let mut apps = Vec::new();
        let mut closed = Closed::default();
        for app in &mem.apps {
            if app.name == CLOSED_APPS {
                closed = self.closed(app);
                continue;
            }
            // Every group's processes, for finding an app by PID.
            let pids: Vec<Vec<u32>> = app.groups.iter().map(|g| self.host.pids(g)).collect();
            let main = pids[0].first().and_then(|&pid| self.host.main_process(pid));
            let named = self.host.identify(&app.groups[0], main.as_deref());
            // Network counters are keyed by the helper's group id: one lookup per group.
            let net_ids: HashMap<&GroupKey, Option<u64>> = match traffic {
                Some(_) => app
                    .groups
                    .iter()
                    .map(|g| (g, self.host.net_id(g)))
                    .collect(),
                None => HashMap::new(),
            };
            let net_id = |g: &GroupKey| net_ids.get(g).copied().flatten();
            let usage = |f: fn(&sebwatch_core::model::NvidiaUsage) -> f64| {
                let gpu = gpu.as_ref()?;
                let used: Vec<_> = app.groups.iter().filter_map(|g| gpu.apps.get(g)).collect();
                (!used.is_empty()).then(|| used.into_iter().map(f).sum::<f64>())
            };
            // Its clients' busy % on the Intel or AMD GPU and their memory, summed over its
            // groups. Busy is unknown when some process couldn't be read and none read was busy
            // (KWin, whose own fds are closed).
            let (mut igpu_percent, mut igpu_unreadable, mut igpu_memory, mut igpu_own) =
                (None, false, None, None);
            if let Some(r) = &igpu {
                let used: Vec<_> = app
                    .groups
                    .iter()
                    .filter_map(|g| r.usage.apps.get(g))
                    .collect();
                let busy: f64 = used.iter().map(|u| u.busy_percent).sum();
                igpu_memory = (!used.is_empty()).then(|| used.iter().map(|u| u.memory_bytes).sum());
                let own: u64 = used.iter().map(|u| u.dedicated_bytes).sum();
                igpu_own = (!used.is_empty()).then_some(own);
                let unreadable = app.groups.iter().any(|g| r.unreadable.contains(g));
                match (used.is_empty(), unreadable && busy == 0.0) {
                    (_, true) => igpu_unreadable = true,
                    (true, false) => {}
                    (false, false) => igpu_percent = Some(busy.min(100.0) as f32),
                }
            }
            let (mut parts, mut unattributed_ram, mut unattributed_swap) = (Vec::new(), 0, 0);
            let (mut over_charge, mut unreadable) = (0, Vec::new());
            if expanded.contains(&app.name) {
                let now = Instant::now();
                let empty = ProcessSample::new();
                let (then, before) = match self.drills.get(&app.name) {
                    Some((then, before)) => (*then, before),
                    None => (now, &empty),
                };
                let sample = self.host.processes(&app.groups, before);
                let drill = accounting::drill_down(app.ram, before, &sample, now - then);
                let several = drill.groups.len() > 1;
                for group in &drill.groups {
                    if several {
                        parts.push(Part {
                            group: Some(group.group.clone()),
                            name: group.group.name().into(),
                            detail: String::new(),
                            start: 0,
                            about: crate::model::ProcessAbout::default(),
                            ram: Some(group.ram),
                            swap: Some(group.swap),
                            cpu: group.cpu_cores as f32,
                            disk_per_s: disk(&rate(&group.group)),
                            net_per_s: traffic.as_ref().map(|t| t.group(net_id(&group.group))),
                        });
                    }
                    parts.extend(group.processes.iter().map(|p| {
                        Part {
                            group: None,
                            name: p.name.clone(),
                            detail: p.pid.to_string(),
                            start: p.start,
                            about: self.about(p),
                            ram: p.ram,
                            swap: p.swap,
                            cpu: p.cpu_cores as f32,
                            // Known per process when the helper counts disk (Windows ETW); None on
                            // Linux, where cgroup `io.stat` is per group only.
                            disk_per_s: traffic.as_ref().and_then(|t| t.process_disk(p.pid)),
                            net_per_s: traffic
                                .as_ref()
                                .map(|t| t.process(net_id(&group.group), p.pid)),
                        }
                    }));
                }
                unattributed_ram = drill.not_attributed;
                over_charge = drill.over_charge;
                unreadable = drill
                    .groups
                    .iter()
                    .flat_map(|g| &g.processes)
                    .filter_map(|p| {
                        Some(Unreadable {
                            name: p.name.clone(),
                            pid: p.pid,
                            denied: p.unreadable? == io::ErrorKind::PermissionDenied,
                        })
                    })
                    .collect();
                let process_swap: u64 = drill.groups.iter().map(|g| g.swap).sum();
                unattributed_swap = app.swap.saturating_sub(process_swap);
                self.drills.insert(app.name.clone(), (now, sample));
            }
            apps.push(App {
                key: app.name.clone(),
                name: named.name,
                detail: named
                    .detail
                    .unwrap_or_else(|| match (app.groups.len(), named.agents) {
                        (0 | 1, _) => String::new(),
                        (n, true) => format!("{n} agents"),
                        (n, false) => format!("{n} groups"),
                    }),
                icon: named.icon,
                groups: app.groups.iter().map(|g| g.name().into()).collect(),
                group_keys: app.groups.clone(),
                pids: pids.concat(),
                ram: app.ram,
                zswap: None,
                swap: app.swap,
                file_cache: app.file_cache,
                cpu: app.groups.iter().map(|g| rate(g).cpu_cores as f32).sum(),
                disk_per_s: sum_known(app.groups.iter().map(|g| disk(&rate(g)))),
                net_per_s: traffic.as_ref().map(|t| {
                    app.groups
                        .iter()
                        .map(|g| t.group(net_id(g)))
                        .fold((0, 0), add)
                }),
                gpu_percent: usage(|u| u.sm_percent).map(|p| p as f32),
                igpu_percent,
                igpu_unreadable,
                igpu_memory,
                vram: match igpu_vram {
                    Some(_) => igpu_own,
                    None => usage(|u| u.vram_bytes as f64).map(|b| b as u64),
                },
                parts,
                unattributed_ram,
                unattributed_swap,
                over_charge,
                unreadable,
            });
        }

        Ok(Snapshot {
            taken: now,
            ram_total: mem.total,
            swap: self.swap(),
            capabilities,
            commit: self.host.commit(),
            zswap_pool: mem.zswap_pool,
            file_cache: mem.apps.iter().map(|a| a.file_cache).sum::<u64>() + mem.system_caches,
            kernel_caches: mem.kernel_caches,
            kernel: mem.kernel_and_drivers,
            kernel_parts: mem.kernel_parts,
            free: mem.free,
            apps,
            closed,
            cpu_used,
            cpu_cores: self.cores,
            nvidia_name,
            nvidia_percent: match &gpu {
                Some(g) => Some(g.utilization_percent.unwrap_or(0) as f32),
                None => asleep.then_some(0.0),
            },
            igpu: igpu.map(|r| igpu_total(r, igpu_vram.is_some())),
            vram: gpu
                .as_ref()
                .map(|g| (g.vram_used_bytes, g.vram_total_bytes))
                .or(igpu_vram),
            gpu_asleep: asleep,
            nvidia_unavailable: unavailable,
            disk_per_s,
            disks,
            sys_net_per_s,
            net: traffic.as_ref().map(|t| t.version.clone()),
            pressure: self.pressure(),
            zswap: self.host.zswap(),
            unsplit: false,
        })
    }

    /// A system that can't split memory by app: totals from /proc/meminfo, and the root group's
    /// CPU and disk counters, which cover the whole system.
    fn read_unsplit(&mut self, interval: Duration) -> io::Result<Snapshot> {
        let totals = self.host.totals()?;
        let taken = Instant::now();
        // The empty key: the whole system's counters.
        let (_, cpu_used, disk_per_s) = self.rates(&[GroupKey::default()], taken, taken, false);
        let GpuReading {
            name: nvidia_name,
            gpu,
            asleep,
            unavailable,
        } = self.read_gpu(interval);
        let igpu = self.host.igpu();
        let igpu_vram = vram_of_igpu(gpu.is_some() || asleep || unavailable, igpu.as_ref());
        let disks_now = if cfg!(windows) { taken } else { Instant::now() };
        let disks = disk_rates_step(&mut self.last_disks, self.host.disks(), disks_now);
        let net_now = Instant::now();
        let sys_net_per_s = sys_net_step(&mut self.last_sys_net, self.host.system_net(), net_now);
        Ok(Snapshot {
            taken,
            ram_total: totals.total,
            swap: self.swap(),
            capabilities: self.host.capabilities(),
            commit: self.host.commit(),
            zswap_pool: totals.zswap_pool,
            file_cache: totals.file_cache,
            kernel_caches: totals.kernel_caches,
            kernel: totals
                .total
                .saturating_sub(totals.free + totals.file_cache + totals.zswap_pool),
            kernel_parts: Vec::new(),
            free: totals.free,
            apps: Vec::new(),
            closed: Closed::default(),
            cpu_used,
            cpu_cores: self.cores,
            nvidia_name,
            nvidia_percent: match &gpu {
                Some(g) => Some(g.utilization_percent.unwrap_or(0) as f32),
                None => asleep.then_some(0.0),
            },
            igpu: igpu.map(|r| igpu_total(r, igpu_vram.is_some())),
            vram: gpu
                .as_ref()
                .map(|g| (g.vram_used_bytes, g.vram_total_bytes))
                .or(igpu_vram),
            gpu_asleep: asleep,
            nvidia_unavailable: unavailable,
            disk_per_s,
            disks,
            sys_net_per_s,
            net: None,
            pressure: self.pressure(),
            zswap: self.host.zswap(),
            unsplit: true,
        })
    }
}

impl Reader {
    /// Swap's size and use.
    fn swap(&mut self) -> Option<(u64, u64)> {
        let (size, free) = self.host.swap()?;
        Some((size, size.saturating_sub(free)))
    }

    /// The closed-apps entry, its groups named like apps and merged by name.
    fn closed(&mut self, entry: &AppMemory) -> Closed {
        let mut exited: Vec<Exited> = Vec::new();
        for e in &entry.exited {
            let name = self.host.identify(&e.group, None).name;
            match exited.iter_mut().find(|x| x.name == name) {
                Some(x) => {
                    x.ram += e.ram;
                    x.swap += e.swap;
                    x.file_cache += e.file_cache;
                }
                None => exited.push(Exited {
                    name,
                    ram: e.ram,
                    swap: e.swap,
                    file_cache: e.file_cache,
                }),
            }
        }
        exited.sort_by_key(|e| std::cmp::Reverse(e.ram));
        Closed {
            ram: entry.ram,
            shmem: entry.exited.iter().map(|e| e.shmem).sum(),
            kernel: entry.exited.iter().map(|e| e.kernel).sum(),
            zswap: entry.exited.iter().map(|e| e.zswap).sum(),
            swap: entry.swap,
            file_cache: entry.file_cache,
            exited,
        }
    }
}

fn igpu_total(r: IgpuReading, vram: bool) -> Igpu {
    Igpu {
        vendor: r.vendor.into(),
        name: r.name,
        percent: r.usage.busy_percent as f32,
        whole_device: r.usage.whole_device,
        vram,
        memory_used: r.memory_used,
        memory_total: r.memory_total,
    }
}

/// The Intel or AMD card's memory in use and size for the VRAM bar, when it has one and there is
/// no NVIDIA GPU to take the bar.
fn vram_of_igpu(nvidia: bool, igpu: Option<&IgpuReading>) -> Option<(u64, u64)> {
    igpu.filter(|_| !nvidia)?.vram
}

/// The arguments joined by spaces, each one in the folder `home` starting with `~` instead. On
/// Windows `args` may be the image path alone; either slash ends the home folder's name.
fn home_as_tilde(args: &[String], home: &str) -> String {
    let args: Vec<_> = args
        .iter()
        .map(|arg| match arg.strip_prefix(home) {
            Some(rest)
                if !home.is_empty() && (rest.is_empty() || rest.starts_with(['/', '\\'])) =>
            {
                format!("~{rest}")
            }
            _ => arg.clone(),
        })
        .collect();
    args.join(" ")
}

/// Memory pressure, `some avg10`. Debug builds take `SEBWATCH_PRESSURE` instead when it is set,
/// so `scripts/a11y` can show the high-pressure chip.
impl Reader {
    fn pressure(&mut self) -> Option<f64> {
        #[cfg(debug_assertions)]
        if let Some(p) = std::env::var("SEBWATCH_PRESSURE")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            return Some(p);
        }
        self.host.pressure()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::time::{Duration, Instant};

    use sebwatch_core::model::{
        CpuIo, CpuIoSample, DiskCounter, GroupKey, Nvidia, NvidiaGpu, NvidiaUsage, Rates,
    };
    use sebwatch_core::net::Counters;

    use super::{
        DiskTracker, NetRates, apply_app_disk_rates, disk_rates_step, home_as_tilde,
        net_rates_step, nvml_due, sum_known, sys_net_step,
    };

    #[test]
    fn a_burst_between_the_helpers_two_reads_counts_once_for_its_app() {
        // App cgroup 7, process 100. 200 MB arrive after the helper read the processes and
        // before it read the cgroups: answer 2 has them in the cgroup only, answer 3 in the
        // process too.
        const MB: u64 = 1_000_000;
        let answer = |group: u64, process: u64| Counters {
            version: "0.3.0".into(),
            generation: Some(1),
            groups: HashMap::from([(7, (group, 0))]),
            processes: HashMap::from([((7, 100), (process, 0))]),
            ..Counters::default()
        };
        let answers = [
            answer(0, 0),
            answer(200 * MB, 0),
            answer(200 * MB, 200 * MB),
        ];
        let rates: Vec<NetRates> = answers
            .windows(2)
            .map(|w| NetRates::between(&w[0], &w[1], 1.0))
            .collect();
        let app: u64 = rates.iter().map(|r| r.group(Some(7)).0).sum();
        let process: u64 = rates.iter().map(|r| r.process(Some(7), 100).0).sum();
        assert_eq!(app, 200 * MB);
        assert_eq!(process, 200 * MB);
        assert_eq!(rates[0].process_disk(100), None);
    }

    #[test]
    fn helper_disk_counters_yield_per_process_disk_rates() {
        let prev = Counters {
            version: "0.3.0".into(),
            generation: Some(1),
            disk: Some(HashMap::from([(10, (1000, 2000))])),
            ..Counters::default()
        };
        let cur = Counters {
            version: "0.3.0".into(),
            generation: Some(1),
            disk: Some(HashMap::from([(10, (5000, 4000)), (20, (600, 400))])),
            ..Counters::default()
        };
        let rates = NetRates::between(&prev, &cur, 2.0);
        // PID 10: (4000 read + 2000 write) / 2 s = 3000 B/s.
        assert_eq!(rates.process_disk(10), Some(3000));
        // PID 20: new since prev -> (600 + 400) / 2 s = 500 B/s.
        assert_eq!(rates.process_disk(20), Some(500));
        // Idle process not in disk map -> Some(0), not None.
        assert_eq!(rates.process_disk(30), Some(0));
    }

    #[test]
    fn cached_helper_reading_preserves_timestamps_across_recovery() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        let t2 = t0 + Duration::from_secs(4);

        // Network + per-process disk: 4000 bytes over 4 s with a cached tick at t1 must recover
        // at 1000 B/s (4000 / 4 s), not 2000 B/s (4000 / 2 s).
        let mut last_net = None;
        let c0 = Counters {
            version: "0.3.0".into(),
            generation: Some(1),
            groups: HashMap::from([(1, (1000, 0))]),
            processes: HashMap::from([((1, 10), (1000, 0))]),
            disk: Some(HashMap::from([(10, (1000, 0))])),
            ..Counters::default()
        };
        let _ = net_rates_step(&mut last_net, c0.clone(), t0);

        let mut c1_cached = c0;
        c1_cached.cached = true;
        let r1 = net_rates_step(&mut last_net, c1_cached, t1);
        assert_eq!(r1.group(Some(1)), (0, 0));
        assert_eq!(r1.process_disk(10), Some(0));

        let c2 = Counters {
            version: "0.3.0".into(),
            generation: Some(1),
            groups: HashMap::from([(1, (5000, 0))]),
            processes: HashMap::from([((1, 10), (5000, 0))]),
            disk: Some(HashMap::from([(10, (5000, 0))])),
            ..Counters::default()
        };
        let r2 = net_rates_step(&mut last_net, c2, t2);
        assert_eq!(r2.group(Some(1)), (1000, 0));
        assert_eq!(r2.process_disk(10), Some(1000));

        // Per-app disk: same 4000 bytes over 4 s with a cached tick at t1 must recover at
        // 1000 B/s, while leaving whole-system disk untouched.
        let app = GroupKey::from("exe:app.exe");
        let whole = GroupKey::default();
        let mut last_app_disk = None;
        let sample = |app_bytes, whole_bytes| {
            CpuIoSample::from([
                (
                    app.clone(),
                    CpuIo {
                        usage_usec: 0,
                        io: Some((app_bytes, 0)),
                    },
                ),
                (
                    whole.clone(),
                    CpuIo {
                        usage_usec: 0,
                        io: Some((whole_bytes, 0)),
                    },
                ),
            ])
        };

        let mut rates0: BTreeMap<GroupKey, Rates> = BTreeMap::new();
        apply_app_disk_rates(
            &mut last_app_disk,
            &sample(1000, 1000),
            &mut rates0,
            t0,
            false,
        );
        assert_eq!(rates0[&app].io, Some((0.0, 0.0)));

        let mut rates1 = BTreeMap::from([(
            whole.clone(),
            Rates {
                cpu_cores: 0.0,
                io: Some((500.0, 0.0)),
            },
        )]);
        apply_app_disk_rates(
            &mut last_app_disk,
            &sample(1000, 2000),
            &mut rates1,
            t1,
            true,
        );
        assert_eq!(rates1[&app].io, Some((0.0, 0.0)));
        assert_eq!(rates1[&whole].io, Some((500.0, 0.0)));

        let mut rates2 = BTreeMap::new();
        apply_app_disk_rates(
            &mut last_app_disk,
            &sample(5000, 3000),
            &mut rates2,
            t2,
            false,
        );
        assert_eq!(rates2[&app].io, Some((1000.0, 0.0)));
    }

    #[test]
    fn an_idle_gpu_is_read_every_10_s_and_a_used_or_asleep_one_every_refresh() {
        let gpu = |percent, vram_bytes| {
            Nvidia::Awake(NvidiaGpu {
                name: None,
                vram_used_bytes: 0,
                vram_total_bytes: 8 << 30,
                utilization_percent: Some(percent),
                apps: BTreeMap::from([(
                    "app.slice/a.scope".into(),
                    NvidiaUsage {
                        vram_bytes,
                        sm_percent: 0.0,
                    },
                )]),
            })
        };
        let (soon, later) = (Duration::from_secs(2), Duration::from_secs(10));
        assert!(!nvml_due(&gpu(0, 0), soon));
        assert!(nvml_due(&gpu(0, 0), later));
        assert!(nvml_due(&gpu(3, 0), soon));
        assert!(nvml_due(&gpu(0, 1 << 20), soon));
        assert!(nvml_due(&Nvidia::Asleep(None), soon));
        assert!(nvml_due(&Nvidia::NotAnswering(None), soon));
    }

    #[test]
    fn sys_net_step_handles_first_read_reconnects_wrap_and_transient_failure() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        let t2 = t0 + Duration::from_secs(4);
        let t3 = t0 + Duration::from_secs(6);
        let t4 = t0 + Duration::from_secs(8);
        let t5 = t0 + Duration::from_secs(10);
        let mut last = None;
        let sample = |entries: &[(&str, (u64, u64))]| -> BTreeMap<String, (u64, u64)> {
            entries.iter().map(|&(k, v)| (k.into(), v)).collect()
        };

        // First valid reading establishes baseline and reports Some((0, 0)), not None.
        assert_eq!(
            sys_net_step(&mut last, Some(sample(&[("eth0", (10_000, 2_000))])), t0),
            Some((0, 0))
        );
        // Normal delta over 2 s -> (4000 B/s down, 500 B/s up).
        assert_eq!(
            sys_net_step(&mut last, Some(sample(&[("eth0", (18_000, 3_000))])), t1),
            Some((4_000, 500))
        );
        // A reconnecting or newly appearing interface with 40 GB lifetime counters must not spike:
        // only interfaces present in the previous sample contribute to the delta.
        assert_eq!(
            sys_net_step(
                &mut last,
                Some(sample(&[
                    ("eth0", (20_000, 4_000)),
                    ("wlan0", (40_000_000_000, 10_000_000_000)),
                ])),
                t2
            ),
            Some((1_000, 500))
        );
        // On the next tick, wlan0 is now baselined and contributes its normal delta; eth0 reset
        // saturates cleanly at 0 instead of underflowing.
        assert_eq!(
            sys_net_step(
                &mut last,
                Some(sample(&[
                    ("eth0", (1_000, 100)),
                    ("wlan0", (40_000_006_000, 10_000_002_000)),
                ])),
                t3
            ),
            Some((3_000, 1_000))
        );
        // Transient read failure returns None while preserving the t3 baseline timestamp so
        // recovery at t5 (4 s later) divides accumulated bytes by 4 s rather than 2 s.
        assert_eq!(sys_net_step(&mut last, None, t4), None);
        assert_eq!(
            sys_net_step(
                &mut last,
                Some(sample(&[
                    ("eth0", (5_000, 900)),
                    ("wlan0", (40_000_010_000, 10_000_002_000)),
                ])),
                t5
            ),
            Some((2_000, 200))
        );
    }

    #[test]
    fn disk_rates_step_computes_per_disk_rates_and_preserves_baseline_across_transient_failure() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        let t2 = t0 + Duration::from_secs(4);
        let t3 = t0 + Duration::from_secs(6);
        let t4 = t0 + Duration::from_secs(8);
        let t5 = t0 + Duration::from_secs(10);
        let t6 = t0 + Duration::from_secs(12);
        let t7 = t0 + Duration::from_secs(14);
        let t8 = t0 + Duration::from_secs(16);
        let mut tracker = DiskTracker::default();
        let d = |id: &str, label: &str, r, w| DiskCounter {
            id: id.into(),
            label: label.into(),
            read_bytes: r,
            write_bytes: w,
        };
        // Transient None before any baseline exists -> empty.
        assert!(disk_rates_step(&mut tracker, None, t0).is_empty());

        let first = disk_rates_step(
            &mut tracker,
            Some(vec![
                d("nvme0n1", "/", 1000, 500),
                d("nvme1n1", "Storage", 0, 0),
            ]),
            t0,
        );
        assert_eq!(first.len(), 2);
        assert_eq!((first[0].label.as_str(), first[0].bytes_per_s), ("/", 0));
        assert_eq!(
            (first[1].label.as_str(), first[1].bytes_per_s),
            ("Storage", 0)
        );

        let second = disk_rates_step(
            &mut tracker,
            Some(vec![
                d("nvme0n1", "/", 5000, 2500),
                d("nvme1n1", "Storage", 2000, 0),
            ]),
            t1,
        );
        assert_eq!(second[0].bytes_per_s, 3000);
        assert_eq!(second[1].bytes_per_s, 1000);

        // Failed PDH collect at t2 emits 0 B/s for the previously known disks while keeping t1's
        // baseline intact; recovery at t3 (4 s after t1) divides the full 4 s delta by 4 s.
        let missed = disk_rates_step(&mut tracker, None, t2);
        assert_eq!(
            missed
                .iter()
                .map(|r| (r.label.as_str(), r.bytes_per_s))
                .collect::<Vec<_>>(),
            [("/", 0), ("Storage", 0)]
        );
        let recovered = disk_rates_step(
            &mut tracker,
            Some(vec![
                d("nvme0n1", "/", 13_000, 6_500),
                d("nvme1n1", "Storage", 6_000, 0),
            ]),
            t3,
        );
        // nvme0n1: (8000 read + 4000 write) / 4 s = 3000 B/s (not 6000 B/s).
        assert_eq!(recovered[0].bytes_per_s, 3000);
        // nvme1n1: 4000 read / 4 s = 1000 B/s (not 2000 B/s).
        assert_eq!(recovered[1].bytes_per_s, 1000);

        // Single disk transiently missing for one fresh read (e.g. partial PDH channel at t4):
        // nvme0n1 advances normally over 2 s, while nvme1n1 keeps its t3 baseline and divides
        // over 4 s when it returns at t5.
        let partial = disk_rates_step(
            &mut tracker,
            Some(vec![d("nvme0n1", "/", 17_000, 8_500)]),
            t4,
        );
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].bytes_per_s, 3000);

        let single_recovered = disk_rates_step(
            &mut tracker,
            Some(vec![
                d("nvme0n1", "/", 21_000, 10_500),
                d("nvme1n1", "Storage", 14_000, 0),
            ]),
            t5,
        );
        // nvme0n1: 6000 / 2 s = 3000 B/s; nvme1n1: 8000 / 4 s = 2000 B/s (not 4000 B/s).
        assert_eq!(single_recovered[0].bytes_per_s, 3000);
        assert_eq!(single_recovered[1].bytes_per_s, 2000);

        // A disk absent for >1 consecutive fresh read (t6 and t7) is pruned so re-appearing at t8
        // establishes a clean 0 B/s baseline instead of diffing against stale counters.
        let _ = disk_rates_step(
            &mut tracker,
            Some(vec![d("nvme0n1", "/", 25_000, 12_500)]),
            t6,
        );
        let _ = disk_rates_step(
            &mut tracker,
            Some(vec![d("nvme0n1", "/", 29_000, 14_500)]),
            t7,
        );
        let reattached = disk_rates_step(
            &mut tracker,
            Some(vec![
                d("nvme0n1", "/", 33_000, 16_500),
                d("nvme1n1", "Storage", 999_999, 0),
            ]),
            t8,
        );
        assert_eq!(reattached[0].bytes_per_s, 3000);
        assert_eq!(reattached[1].bytes_per_s, 0);
    }

    #[test]
    fn disk_sums_the_groups_that_have_it_and_is_unknown_when_none_do() {
        assert_eq!(sum_known([Some(1), None, Some(2)].into_iter()), Some(3));
        assert_eq!(sum_known([None, None].into_iter()), None);
        assert_eq!(sum_known([Some(0)].into_iter()), Some(0));
    }

    #[test]
    fn only_arguments_in_the_home_folder_start_with_a_tilde() {
        let args = |s: &str| s.split('|').map(String::from).collect::<Vec<_>>();
        assert_eq!(
            home_as_tilde(
                &args(
                    "python3|/home/seb/x.py|/home/sebastian/y|--dir=/home/seb|/home/seb|see /home/seb/report"
                ),
                "/home/seb"
            ),
            "python3 ~/x.py /home/sebastian/y --dir=/home/seb ~ see /home/seb/report"
        );
        // A home folder with a space in it.
        assert_eq!(
            home_as_tilde(&args("vim|/home/my seb/notes.md"), "/home/my seb"),
            "vim ~/notes.md"
        );
        assert_eq!(
            home_as_tilde(&args(r"C:\Users\seb\AppData\Code.exe"), r"C:\Users\seb"),
            r"~\AppData\Code.exe"
        );
    }
}
