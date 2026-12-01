//! Readings of this PC from `sebwatch-core`, turned into the window's snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::time::{Duration, Instant};

use sebwatch_core::accounting;
use sebwatch_core::host::{Host, Native};
use sebwatch_core::model::{
    AppMemory, CLOSED_APPS, CpuIoSample, GroupKey, Igpu as IgpuReading, Nvidia, NvidiaGpu,
    ProcessRow, ProcessSample, Rates,
};
use sebwatch_core::net;

use crate::model::{App, Closed, Exited, Igpu, Part, Snapshot, Unreadable};

pub struct Reader {
    host: Native,
    /// The last CPU and disk counters, to turn the next ones into rates.
    last: Option<(Instant, CpuIoSample)>,
    /// The last process sample of each expanded app, for its processes' CPU.
    drills: HashMap<String, (Instant, ProcessSample)>,
    cores: u32,
    /// The last NVIDIA reading and when it was taken, reused while the next NVML read isn't due.
    gpu: Option<(Instant, Nvidia)>,
    /// This user's home folder, for processes' details lines.
    home: String,
    /// The network helper's last counters, to turn the next ones into rates.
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
    let (gpu, asleep, unavailable) = match nvidia {
        Some(Nvidia::Awake(gpu)) => (Some(gpu), false, false),
        Some(Nvidia::Asleep) => (None, true, false),
        Some(Nvidia::NotAnswering) => (None, false, true),
        None => (None, false, false),
    };
    GpuReading {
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

impl Reader {
    pub fn new() -> Self {
        Self {
            host: Native::new(),
            last: None,
            drills: HashMap::new(),
            cores: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            gpu: None,
            home: std::env::home_dir()
                .map(|h| h.to_string_lossy().into_owned())
                .unwrap_or_default(),
            net: None,
        }
    }

    /// Rates from the network helper, None when it isn't installed or doesn't answer. The first
    /// answer, and the first after the counters restarted, is the baseline and shows no traffic.
    fn read_net(&mut self) -> Option<NetRates> {
        let Ok(counters) = self.host.net() else {
            self.net = None;
            return None;
        };
        let now = Instant::now();
        let (prev, secs) = match &self.net {
            Some((then, prev)) if prev.generation == counters.generation => {
                (prev, (now - *then).as_secs_f64())
            }
            _ => (&counters, 0.0),
        };
        let rates = NetRates::between(prev, &counters, secs);
        self.net = Some((now, counters));
        Some(rates)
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
    /// need two samples.
    fn rates<'a>(
        &mut self,
        groups: impl IntoIterator<Item = &'a GroupKey>,
    ) -> (Instant, BTreeMap<GroupKey, Rates>, Option<f32>, Option<u64>) {
        let now = Instant::now();
        let sample = self.host.cpu_io(groups);
        let rates = match &self.last {
            Some((then, before)) => accounting::rates(before, &sample, now - *then),
            None => BTreeMap::new(),
        };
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
        self.last = Some((now, sample));
        (now, rates, cpu.map(|c| c as f32), disk)
    }

    /// A process's details line: "<user> · started <when> · <command line>", the user only when
    /// not this one, the home folder as `~`. A kernel thread has no command line.
    fn about(&mut self, p: &ProcessRow) -> String {
        let mut parts = Vec::new();
        parts.extend(self.host.owner(p));
        if let Some(at) = self.host.started_at(p) {
            parts.push(format!("started {}", crate::clock::started(at as i64)));
        }
        if !p.args.is_empty() {
            parts.push(home_as_tilde(&p.args, &self.home));
        }
        parts.join(" · ")
    }

    /// `expanded` holds the keys of the apps whose processes are shown.
    pub fn read(&mut self, interval: Duration, expanded: &HashSet<String>) -> io::Result<Snapshot> {
        if !self.host.capabilities().splits_by_app {
            return self.read_unsplit(interval);
        }
        let mem = self.host.memory()?;
        let (now, rates, cpu_used, disk_per_s) =
            self.rates(mem.apps.iter().flat_map(|a| &a.groups));
        // A sleeping NVIDIA GPU is idle: 0%, and no VRAM figure without waking it.
        let GpuReading {
            gpu,
            asleep,
            unavailable,
        } = self.read_gpu(interval);
        let igpu = self.host.igpu();
        let igpu_vram = vram_of_igpu(gpu.is_some() || asleep || unavailable, igpu.as_ref());
        let traffic = self.read_net();
        // Read after `cpu_io` and `net`: on Windows, `app_disk` follows whether the ETW helper
        // answered this refresh.
        let capabilities = self.host.capabilities();

        let rate = |group: &GroupKey| rates.get(group).copied().unwrap_or_default();
        // Processes are read only for expanded apps; one that folds up forgets its last sample.
        self.drills.retain(|key, _| expanded.contains(key));
        let mut apps = Vec::new();
        // The apps' memory in the Intel or AMD card's own, over the same apps as the bar's total.
        let mut igpu_dedicated = 0;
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
                igpu_dedicated += own;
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
                            about: String::new(),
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
            nvidia_percent: match &gpu {
                Some(g) => Some(g.utilization_percent.unwrap_or(0) as f32),
                None => asleep.then_some(0.0),
            },
            igpu: igpu.map(|r| igpu_total(r, igpu_dedicated, igpu_vram.is_some())),
            vram: gpu
                .as_ref()
                .map(|g| (g.vram_used_bytes, g.vram_total_bytes))
                .or(igpu_vram),
            gpu_asleep: asleep,
            nvidia_unavailable: unavailable,
            disk_per_s,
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
        // The empty key: the whole system's counters.
        let (taken, _, cpu_used, disk_per_s) = self.rates(&[GroupKey::default()]);
        let GpuReading {
            gpu,
            asleep,
            unavailable,
        } = self.read_gpu(interval);
        let igpu = self.host.igpu();
        let igpu_vram = vram_of_igpu(gpu.is_some() || asleep || unavailable, igpu.as_ref());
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
            nvidia_percent: match &gpu {
                Some(g) => Some(g.utilization_percent.unwrap_or(0) as f32),
                None => asleep.then_some(0.0),
            },
            igpu: igpu.map(|r| igpu_total(r, 0, igpu_vram.is_some())),
            vram: gpu
                .as_ref()
                .map(|g| (g.vram_used_bytes, g.vram_total_bytes))
                .or(igpu_vram),
            gpu_asleep: asleep,
            nvidia_unavailable: unavailable,
            disk_per_s,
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

fn igpu_total(r: IgpuReading, dedicated: u64, vram: bool) -> Igpu {
    Igpu {
        vendor: r.vendor.into(),
        percent: r.usage.busy_percent as f32,
        whole_device: r.usage.whole_device,
        dedicated,
        vram,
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
    use std::collections::BTreeMap;
    use std::time::Duration;

    use sebwatch_core::model::{Nvidia, NvidiaGpu, NvidiaUsage};

    use super::{NetRates, home_as_tilde, nvml_due, sum_known};
    use sebwatch_core::net::Counters;
    use std::collections::HashMap;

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
            disk: None,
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
            groups: HashMap::new(),
            processes: HashMap::new(),
            disk: Some(HashMap::from([(10, (1000, 2000))])),
        };
        let cur = Counters {
            version: "0.3.0".into(),
            generation: Some(1),
            groups: HashMap::new(),
            processes: HashMap::new(),
            disk: Some(HashMap::from([(10, (5000, 4000)), (20, (600, 400))])),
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
    fn an_idle_gpu_is_read_every_10_s_and_a_used_or_asleep_one_every_refresh() {
        let gpu = |percent, vram_bytes| {
            Nvidia::Awake(NvidiaGpu {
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
        assert!(nvml_due(&Nvidia::Asleep, soon));
        assert!(nvml_due(&Nvidia::NotAnswering, soon));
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
