//! Intel and AMD GPU use per app, from the DRM clients the kernel lists in `/proc/<pid>/fdinfo`.
//!
//! Each open DRM file is a client with an id (`drm-client-id`), cumulative busy time per engine
//! (`drm-engine-<name>`, ns) and its memory (`drm-resident-<region>`, else `drm-total-<region>`,
//! else the older `drm-memory-<region>`), the card's own memory (`vram*`, `local*` regions)
//! apart from what it holds in RAM. Two reads one refresh apart give each engine's busy share.
//! A client shared by several fds or processes counts once, for the first process that holds it.
//! Only the user's own processes are read: another user's fds are closed to us.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::model::{GroupKey, IgpuAppUsage, IgpuUsage};

/// The GPU read here: an Intel or AMD display controller the kernel lists under `/sys/class/drm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// PCI address, as fdinfo's `drm-pdev` gives it.
    pub pdev: String,
    /// "Intel" or "AMD", from the driver.
    pub vendor: &'static str,
    /// Exact GPU model name from `pci.ids`, cached once on discovery.
    pub name: Option<String>,
    /// An AMD APU: its `vram` is a carve-out of system RAM, not memory of its own.
    pub apu: bool,
    /// Where the driver tells how busy the whole GPU is, compositor included; None where it
    /// doesn't (the busy % then sums the clients read).
    pub whole: Option<WholeSource>,
    /// Total available GPU memory in bytes: `mem_info_vram_total` + `mem_info_gtt_total` where
    /// sysfs exposes them (amdgpu), else half of system RAM (`MemTotal / 2`) as the shared/GTT
    /// pool ceiling (i915/xe). `None` if neither could be read.
    pub memory_total: Option<u64>,
    /// Sysfs files whose values sum to whole-device GPU memory in use (`mem_info_vram_used`,
    /// `mem_info_gtt_used` on amdgpu); empty where the driver doesn't expose them (i915/xe).
    pub memory_used_sources: Vec<PathBuf>,
}

/// A sysfs file with the whole GPU's use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WholeSource {
    /// Milliseconds the GPU has spent idle in its lowest power state since boot: i915's
    /// `gt/gt0/rc6_residency_ms`, xe's `gtidle/idle_residency_ms`.
    IdleMs(PathBuf),
    /// Busy % now: amdgpu's `gpu_busy_percent`.
    BusyPercent(PathBuf),
}

/// A reading of a [`WholeSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whole {
    IdleMs(u64),
    BusyPercent(u64),
}

impl WholeSource {
    /// The first of the driver's files that exists.
    fn find(card: &Path, driver: &str) -> Option<Self> {
        let dev = card.join("device");
        let (files, idle) = match driver {
            "i915" => (
                vec![
                    card.join("gt/gt0/rc6_residency_ms"),
                    card.join("power/rc6_residency_ms"),
                ],
                true,
            ),
            "xe" => (vec![dev.join("tile0/gt0/gtidle/idle_residency_ms")], true),
            _ => (vec![dev.join("gpu_busy_percent")], false),
        };
        let file = files.into_iter().find(|f| fs::read_to_string(f).is_ok())?;
        Some(if idle {
            WholeSource::IdleMs(file)
        } else {
            WholeSource::BusyPercent(file)
        })
    }

    fn read(&self) -> Option<Whole> {
        let number = |f: &Path| fs::read_to_string(f).ok()?.trim().parse().ok();
        match self {
            WholeSource::IdleMs(f) => number(f).map(Whole::IdleMs),
            WholeSource::BusyPercent(f) => number(f).map(Whole::BusyPercent),
        }
    }
}

/// The first Intel or AMD GPU under `drm_root` (`/sys/class/drm`), the one the firmware set up
/// for the display (`boot_vga`) first. None without one.
pub fn find_device(drm_root: &Path) -> Option<Device> {
    find_device_in(drm_root, Path::new(super::PROC_ROOT))
}

/// Like [`find_device`], reading system memory fallback (`/proc/meminfo`) from `proc_root`.
pub fn find_device_in(drm_root: &Path, proc_root: &Path) -> Option<Device> {
    let mut cards: Vec<_> = fs::read_dir(drm_root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.strip_prefix("card")
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    cards.sort();
    let found = cards.into_iter().filter_map(|card| {
        let dev = card.join("device");
        let driver = fs::read_link(dev.join("driver")).ok()?;
        let driver = driver.file_name()?.to_str()?;
        let vendor = match driver {
            "i915" | "xe" => "Intel",
            "amdgpu" => "AMD",
            _ => return None,
        };
        let pdev = fs::canonicalize(&dev)
            .ok()?
            .file_name()?
            .to_str()?
            .to_owned();
        let boot = fs::read_to_string(dev.join("boot_vga")).is_ok_and(|s| s.trim() == "1");
        let whole = WholeSource::find(&card, driver);
        Some((
            boot,
            dev,
            driver == "amdgpu",
            Device {
                pdev,
                vendor,
                name: None,
                apu: false,
                whole,
                memory_total: None,
                memory_used_sources: Vec::new(),
            },
        ))
    });
    // The first boot_vga card, else the first. Only it is asked whether it's an APU: opening a
    // card's render node can wake it from runtime suspend.
    let (_, dev, amd, mut device) = found.min_by_key(|(boot, ..)| !*boot)?;
    device.name = super::pci_ids::lookup_sysfs(&dev);
    device.apu = amd && is_apu(&dev);
    let (memory_total, memory_used_sources) = memory_info(&dev, proc_root);
    device.memory_total = memory_total;
    device.memory_used_sources = memory_used_sources;
    Some(device)
}

fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Reads the card's available GPU memory ceiling and paired whole-device usage sysfs files.
///
/// On `amdgpu`, sysfs exposes `mem_info_vram_total` (VRAM or APU carve-out) and
/// `mem_info_gtt_total` (shared system RAM pool), alongside `mem_info_vram_used` and
/// `mem_info_gtt_used`. On Intel `i915`/`xe`, integrated GPUs have no sysfs limit file and draw
/// from shared system RAM up to Linux's default TTM/shmem pool ceiling (`MemTotal / 2`).
fn memory_info(dev: &Path, proc_root: &Path) -> (Option<u64>, Vec<PathBuf>) {
    let vram = read_u64(&dev.join("mem_info_vram_total"));
    let gtt = read_u64(&dev.join("mem_info_gtt_total"));
    if vram.is_some() || gtt.is_some() {
        let sum = vram.unwrap_or(0).saturating_add(gtt.unwrap_or(0));
        if sum > 0 {
            let mut needed = Vec::new();
            if vram.is_some() {
                needed.push(dev.join("mem_info_vram_used"));
            }
            if gtt.is_some() {
                needed.push(dev.join("mem_info_gtt_used"));
            }
            let used_sources = if needed.iter().all(|p| read_u64(p).is_some()) {
                needed
            } else {
                Vec::new()
            };
            return (Some(sum), used_sources);
        }
    }
    (half_system_ram(proc_root), Vec::new())
}

fn half_system_ram(proc_root: &Path) -> Option<u64> {
    let meminfo = fs::read_to_string(proc_root.join("meminfo")).ok()?;
    let total = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .map(|kb| kb.saturating_mul(1024))?;
    (total > 0).then_some(total / 2)
}

fn read_memory_used(sources: &[PathBuf]) -> Option<u64> {
    if sources.is_empty() {
        return None;
    }
    let mut total = 0u64;
    for path in sources {
        total = total.saturating_add(read_u64(path)?);
    }
    Some(total)
}

/// Whether the amdgpu card whose PCI device folder is `dev` (`/sys/class/drm/card1/device`) is
/// an APU: the driver's `AMDGPU_IDS_FLAGS_FUSION`, asked on its render node with
/// `DRM_IOCTL_AMDGPU_INFO` (`AMDGPU_INFO_DEV_INFO`). KFD's topology no longer tells: since 6.7
/// an APU's GPU node lists no CPU cores.
fn is_apu(dev: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let render = fs::read_dir(dev.join("drm"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name())
        .find(|name| name.to_string_lossy().starts_with("renderD"));
    let Some(file) = render.and_then(|name| {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(Path::new("/dev/dri").join(name))
            .ok()
    }) else {
        return false;
    };
    /// `struct drm_amdgpu_info`, 32 bytes.
    #[repr(C)]
    struct Request {
        return_pointer: u64,
        return_size: u32,
        query: u32,
        query_args: [u32; 4],
    }
    let mut info = [0u8; DEVICE_INFO];
    let request = Request {
        return_pointer: info.as_mut_ptr() as u64,
        return_size: DEVICE_INFO as u32,
        query: 0x16, // AMDGPU_INFO_DEV_INFO
        query_args: [0; 4],
    };
    // DRM_IOCTL_AMDGPU_INFO: _IOW('d', 0x40 + 0x05, struct drm_amdgpu_info).
    const AMDGPU_INFO: u64 = 0x4020_6445;
    // SAFETY: `file` is open; the kernel writes at most `return_size` bytes to `info`.
    let asked = unsafe { libc::ioctl(file.as_raw_fd(), AMDGPU_INFO as _, &request) };
    asked == 0 && fusion(&info)
}

/// `struct drm_amdgpu_info_device` up to and including `ids_flags`, at byte 136.
const DEVICE_INFO: usize = 144;

/// `AMDGPU_IDS_FLAGS_FUSION` in a `drm_amdgpu_info_device`'s `ids_flags`.
fn fusion(info: &[u8; DEVICE_INFO]) -> bool {
    let flags = u64::from_ne_bytes(info[136..144].try_into().expect("8 bytes"));
    flags & 0x1 != 0
}

/// One DRM client at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Client {
    /// The holding process's cgroup.
    group: GroupKey,
    /// Busy ns and the number of engines of that class (`drm-engine-capacity-<name>`, default 1).
    engines: BTreeMap<String, (u64, u64)>,
    memory: u64,
    /// The part of `memory` in the card's own memory.
    dedicated: u64,
}

/// The device's clients, keyed by `drm-client-id`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sample {
    clients: BTreeMap<u64, Client>,
    /// Groups holding one of the user's processes whose fds can't be read: a process with extra
    /// privileges is closed even to its own user (KWin, which has `CAP_SYS_NICE`).
    pub unreadable: BTreeSet<GroupKey>,
    whole: Option<Whole>,
    /// Whole-device GPU memory in use in bytes, when sysfs exposes it (`amdgpu`).
    pub memory_used: Option<u64>,
}

/// What one client said in its fdinfo, if it is a client of `pdev`.
#[derive(Debug, PartialEq, Eq)]
struct Fdinfo {
    id: u64,
    engines: BTreeMap<String, (u64, u64)>,
    memory: u64,
    /// The part of `memory` in the card's own memory.
    dedicated: u64,
}

fn parse_fdinfo(text: &str, pdev: &str) -> Option<Fdinfo> {
    let (mut id, mut on_device) = (None, false);
    let mut engines = BTreeMap::<String, (u64, u64)>::new();
    // Per kind of region: [held in RAM, the card's own].
    let (mut resident, mut total, mut legacy) = (None::<[u64; 2]>, None::<[u64; 2]>, [0; 2]);
    // `vram0`, i915's `local0` and `stolen-local0`.
    let own = |region: &str| usize::from(region.contains("vram") || region.contains("local"));
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if key == "drm-client-id" {
            id = value.parse().ok();
        } else if key == "drm-pdev" {
            on_device = value == pdev;
        } else if let Some(name) = key.strip_prefix("drm-engine-capacity-") {
            engines.entry(name.into()).or_insert((0, 1)).1 = value.parse().ok()?;
        } else if let Some(name) = key.strip_prefix("drm-engine-") {
            let ns = value.strip_suffix(" ns")?.parse().ok()?;
            engines.entry(name.into()).or_insert((0, 1)).0 = ns;
        } else if let Some(region) = key.strip_prefix("drm-resident-") {
            resident.get_or_insert_default()[own(region)] += bytes(value)?;
        } else if let Some(region) = key.strip_prefix("drm-total-") {
            total.get_or_insert_default()[own(region)] += bytes(value)?;
        } else if let Some(region) = key.strip_prefix("drm-memory-") {
            legacy[own(region)] += bytes(value)?;
        }
    }
    on_device.then_some(())?;
    let [shared, dedicated] = resident.or(total).unwrap_or(legacy);
    Some(Fdinfo {
        id: id?,
        engines,
        memory: shared + dedicated,
        dedicated,
    })
}

/// `137616 KiB`, `12 MiB` or a plain byte count.
fn bytes(value: &str) -> Option<u64> {
    let (n, unit) = value.split_once(' ').unwrap_or((value, ""));
    let scale = match unit {
        "" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        _ => return None,
    };
    Some(n.parse::<u64>().ok()? * scale)
}

/// Reads the DRM clients of one device, remembering which fds of each process are DRM files:
/// finding them means a `readlink` per open fd of every process (about 13 000 on a desktop,
/// 27 ms), while reading the known ones takes a stat per process. A new process is searched at
/// once; every [`RESCAN`] reads all are, which catches a process opening the GPU late.
#[derive(Debug, Default)]
pub struct Scanner {
    drm_fds: HashMap<u32, Vec<OsString>>,
    reads: u32,
}

/// Reads between full searches: 30 s at the window's 2 s refresh.
pub const RESCAN: u32 = 15;

impl Scanner {
    /// The clients of `device` held by processes in `proc_root` that belong to `uid`.
    pub fn read(&mut self, proc_root: &Path, uid: u32, device: &Device) -> Sample {
        if self.reads.is_multiple_of(RESCAN) {
            self.drm_fds.clear();
        }
        self.reads += 1;
        let mut pids: Vec<u32> = fs::read_dir(proc_root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.metadata().is_ok_and(|m| m.uid() == uid))
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect();
        // Lowest PID first: a client shared with a child counts for the parent.
        pids.sort_unstable();
        let mut sample = Sample {
            whole: device.whole.as_ref().and_then(WholeSource::read),
            memory_used: read_memory_used(&device.memory_used_sources),
            ..Sample::default()
        };
        let mut seen = HashMap::new();
        for pid in pids {
            let dir = proc_root.join(pid.to_string());
            let group = || super::cgroup_of(&dir);
            let fds = match self.drm_fds.remove(&pid) {
                Some(fds) => fds,
                None => match drm_fds(&dir) {
                    Ok(fds) => fds,
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        sample.unreadable.extend(group());
                        continue;
                    }
                    Err(_) => continue, // exited
                },
            };
            let mut held = None;
            for fd in &fds {
                let Some(info) = fs::read_to_string(dir.join("fdinfo").join(fd))
                    .ok()
                    .and_then(|text| parse_fdinfo(&text, &device.pdev))
                else {
                    continue;
                };
                if sample.clients.contains_key(&info.id) {
                    continue;
                }
                let Some(group) = held.get_or_insert_with(group).clone() else {
                    break; // exited
                };
                let client = Client {
                    group,
                    engines: info.engines,
                    memory: info.memory,
                    // An APU's carve-out is RAM.
                    dedicated: if device.apu { 0 } else { info.dedicated },
                };
                sample.clients.insert(info.id, client);
            }
            seen.insert(pid, fds);
        }
        self.drm_fds = seen;
        sample
    }
}

/// The process's fds open on a DRM device (`/dev/dri/*`).
fn drm_fds(dir: &Path) -> io::Result<Vec<OsString>> {
    Ok(fs::read_dir(dir.join("fd"))?
        .flatten()
        .filter(|fd| fs::read_link(fd.path()).is_ok_and(|t| t.starts_with("/dev/dri/")))
        .map(|fd| fd.file_name())
        .collect())
}

/// Busy shares between `prev` and `cur`. A client new since `prev` shows no busy time this
/// round; one that went away is dropped.
pub fn usage(prev: &Sample, cur: &Sample, elapsed: Duration) -> IgpuUsage {
    let ns = elapsed.as_nanos() as f64;
    // Busy share per engine, per group and for the whole device.
    let mut groups = BTreeMap::<&GroupKey, (BTreeMap<&str, f64>, u64, u64)>::new();
    let mut device = BTreeMap::<&str, f64>::new();
    for (id, client) in &cur.clients {
        let (busy, memory, dedicated) = groups.entry(&client.group).or_default();
        *memory += client.memory;
        *dedicated += client.dedicated;
        let Some(before) = prev.clients.get(id) else {
            busy.entry("").or_default();
            continue;
        };
        for (engine, &(now, capacity)) in &client.engines {
            let then = before.engines.get(engine).map_or(now, |e| e.0);
            let share = if ns > 0.0 {
                now.saturating_sub(then) as f64 / ns / capacity.max(1) as f64
            } else {
                0.0
            };
            *busy.entry(engine).or_default() += share;
            *device.entry(engine).or_default() += share;
        }
    }
    let busiest = |engines: &BTreeMap<&str, f64>| {
        engines.values().fold(0.0, |a: f64, &b| a.max(b)).min(1.0) * 100.0
    };
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    let busy_percent = match (prev.whole, cur.whole) {
        (Some(Whole::IdleMs(then)), Some(Whole::IdleMs(now))) if elapsed_ms > 0.0 => {
            let idle = now.saturating_sub(then) as f64 / elapsed_ms;
            (1.0 - idle).clamp(0.0, 1.0) * 100.0
        }
        (_, Some(Whole::IdleMs(_))) => 0.0, // the first read: no interval yet
        (_, Some(Whole::BusyPercent(p))) => p.min(100) as f64,
        (_, None) => busiest(&device),
    };
    IgpuUsage {
        busy_percent,
        whole_device: cur.whole.is_some(),
        apps: groups
            .into_iter()
            .map(|(group, (busy, memory_bytes, dedicated_bytes))| {
                let usage = IgpuAppUsage {
                    busy_percent: busiest(&busy),
                    memory_bytes,
                    dedicated_bytes,
                };
                (group.clone(), usage)
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PDEV: &str = "0000:00:02.0";

    fn fdinfo(id: u64, render_ns: u64, video_ns: u64) -> String {
        format!(
            "pos:\t0\nflags:\t02100002\nmnt_id:\t43\nino:\t541\ndrm-driver:\ti915\n\
             drm-client-id:\t{id}\ndrm-pdev:\t{PDEV}\ndrm-total-system0:\t137616 KiB\n\
             drm-resident-system0:\t1024 KiB\ndrm-resident-stolen-system0:\t0\n\
             drm-engine-render:\t{render_ns} ns\ndrm-engine-copy:\t0 ns\n\
             drm-engine-video:\t{video_ns} ns\ndrm-engine-capacity-video:\t2\n"
        )
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("sebwatch-drm-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Fixture(dir)
        }

        /// A process in `group` with these fds: (fd number, device path, fdinfo text).
        fn process(&self, pid: u32, group: &str, fds: &[(u32, &str, &str)]) {
            let dir = self.0.join(pid.to_string());
            fs::create_dir_all(dir.join("fd")).unwrap();
            fs::create_dir_all(dir.join("fdinfo")).unwrap();
            fs::write(dir.join("cgroup"), format!("0::/{group}\n")).unwrap();
            for (fd, target, info) in fds {
                let link = dir.join("fd").join(fd.to_string());
                let _ = fs::remove_file(&link);
                std::os::unix::fs::symlink(target, link).unwrap();
                fs::write(dir.join("fdinfo").join(fd.to_string()), info).unwrap();
            }
        }

        fn sample(&self) -> Sample {
            let uid = fs::metadata(&self.0).unwrap().uid();
            let device = Device {
                pdev: PDEV.into(),
                vendor: "Intel",
                name: None,
                apu: false,
                whole: None,
                memory_total: None,
                memory_used_sources: Vec::new(),
            };
            Scanner::default().read(&self.0, uid, &device)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_engines_capacity_and_resident_memory() {
        let info = parse_fdinfo(&fdinfo(117, 3_039_526_672, 8), PDEV).unwrap();
        assert_eq!(info.id, 117);
        assert_eq!(info.engines["render"], (3_039_526_672, 1));
        assert_eq!(info.engines["video"], (8, 2));
        // Resident, not total: the total includes pages not in memory.
        assert_eq!(info.memory, 1024 * 1024);
        // Another GPU's client, or a file that isn't a DRM client.
        assert_eq!(parse_fdinfo(&fdinfo(1, 0, 0), "0000:01:00.0"), None);
        assert_eq!(parse_fdinfo("pos:\t0\nflags:\t02\n", PDEV), None);
        // amdgpu before 6.x: only drm-memory-*.
        let amd = "drm-driver:\tamdgpu\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t5\n\
                   drm-memory-vram:\t2 MiB\ndrm-memory-gtt:\t512 KiB\ndrm-engine-gfx:\t10 ns\n";
        let amd = parse_fdinfo(amd, PDEV).unwrap();
        // The VRAM part is the card's own.
        assert_eq!((amd.memory, amd.dedicated), (2560 * 1024, 2 << 20));
        // A discrete i915 card: local memory and its stolen part are its own.
        let dg2 = "drm-driver:\ti915\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t6\n\
                   drm-resident-system0:\t1 MiB\ndrm-resident-local0:\t2 MiB\n\
                   drm-resident-stolen-local0:\t1 MiB\n";
        assert_eq!(parse_fdinfo(dg2, PDEV).unwrap().dedicated, 3 << 20);
        // A driver that gives only totals: the total, summed over its regions.
        let total = "drm-driver:\txe\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t9\n\
                     drm-total-gtt:\t3 MiB\ndrm-total-system:\t1 MiB\n";
        let total = parse_fdinfo(total, PDEV).unwrap();
        assert_eq!((total.memory, total.dedicated), (4 << 20, 0));
    }

    #[test]
    fn a_client_on_two_fds_counts_once_and_busy_is_the_busiest_engine() {
        let fx = Fixture::new("busy");
        let (shell, game) = (
            "user.slice/plasmashell.service",
            "user.slice/app-game-1.scope",
        );
        let shell_fds = |ns| {
            let a = fdinfo(7, ns, 0);
            fx.process(
                10,
                shell,
                &[
                    (5, "/dev/dri/renderD128", &a),
                    (9, "/dev/dri/card1", &a),
                    (3, "/dev/null", ""),
                ],
            );
        };
        // The game's two processes share client 20 (fd passed on); the child also has its own.
        let game_fds = |shared: u64, own_video: u64| {
            let s = fdinfo(20, shared, 0);
            let own = fdinfo(21, 0, own_video);
            fx.process(30, game, &[(4, "/dev/dri/renderD128", &s)]);
            fx.process(
                31,
                game,
                &[
                    (4, "/dev/dri/renderD128", &s),
                    (6, "/dev/dri/renderD128", &own),
                ],
            );
        };
        shell_fds(1_000_000_000);
        game_fds(0, 0);
        let first = fx.sample();
        assert_eq!(first.clients.len(), 3);
        assert_eq!(first.clients[&20].group, GroupKey::from(game));

        // Over 2 s: the shell renders 0.2 s, the game 0.6 s, and its child decodes 1.6 s
        // on one of two video engines' worth (2 × 2 s).
        shell_fds(1_200_000_000);
        game_fds(600_000_000, 1_600_000_000);
        let second = fx.sample();
        let u = usage(&first, &second, Duration::from_secs(2));
        let percent = |g: &str| u.apps[&GroupKey::from(g)].busy_percent;
        assert!((percent(shell) - 10.0).abs() < 1e-9);
        // Render 30 %, video 40 %: the busiest engine.
        assert!((percent(game) - 40.0).abs() < 1e-9);
        assert_eq!(u.apps[&GroupKey::from(game)].memory_bytes, 2 * 1024 * 1024);
        // The device: render 10 + 30 = 40 %, video 40 %.
        assert!((u.busy_percent - 40.0).abs() < 1e-9);

        // On the first sample a client has no busy time yet, but its app is listed.
        let fresh = usage(&Sample::default(), &second, Duration::from_secs(2));
        assert_eq!(fresh.busy_percent, 0.0);
        assert_eq!(fresh.apps[&GroupKey::from(game)].busy_percent, 0.0);
    }

    #[test]
    fn the_whole_gpu_is_busy_while_it_is_out_of_rc6() {
        let at = |idle_ms| Sample {
            whole: Some(Whole::IdleMs(idle_ms)),
            ..Sample::default()
        };
        // 1.5 s of 2 s idle in RC6: 25 % busy, whatever the clients read say.
        let u = usage(&at(9_198_586), &at(9_200_086), Duration::from_secs(2));
        assert!((u.busy_percent - 25.0).abs() < 1e-9);
        assert!(u.whole_device);
        // Idle the whole time (a counter running a little ahead of our clock): 0, not below.
        let u = usage(&at(1_000), &at(3_010), Duration::from_secs(2));
        assert_eq!(u.busy_percent, 0.0);
        // The first read has no interval yet.
        assert_eq!(
            usage(&Sample::default(), &at(5), Duration::ZERO).busy_percent,
            0.0
        );
        // amdgpu says its busy % outright.
        let amd = Sample {
            whole: Some(Whole::BusyPercent(37)),
            ..Sample::default()
        };
        assert_eq!(usage(&amd, &amd, Duration::from_secs(2)).busy_percent, 37.0);
    }

    /// The flag as the kernel writes it: `ids_flags` 136 bytes in (checked against the UAPI
    /// header's `offsetof`), FUSION its lowest bit.
    #[test]
    fn an_apu_is_the_device_info_with_the_fusion_flag() {
        let mut info = [0u8; DEVICE_INFO];
        assert!(!fusion(&info));
        info[136..144].copy_from_slice(&0x5u64.to_ne_bytes());
        assert!(fusion(&info));
        info[136..144].copy_from_slice(&0x4u64.to_ne_bytes());
        assert!(!fusion(&info));
    }

    #[test]
    fn finds_the_rc6_counter_of_an_i915_card() {
        let fx = Fixture::new("sysfs");
        let card = fx.0.join("card1");
        fs::create_dir_all(card.join("gt/gt0")).unwrap();
        fs::write(card.join("gt/gt0/rc6_residency_ms"), "9198586\n").unwrap();
        let source = WholeSource::find(&card, "i915").unwrap();
        assert_eq!(
            source,
            WholeSource::IdleMs(card.join("gt/gt0/rc6_residency_ms"))
        );
        assert_eq!(source.read(), Some(Whole::IdleMs(9_198_586)));
        // No such file: the busy % falls back to the clients.
        assert_eq!(WholeSource::find(&card, "xe"), None);
    }

    #[test]
    fn reads_amd_sysfs_memory_totals_and_usage_and_falls_back_to_half_ram_on_intel() {
        let fx = Fixture::new("mem-total");
        let proc = fx.0.join("proc");
        fs::create_dir_all(&proc).unwrap();
        // 16 GiB RAM -> half is 8 GiB.
        fs::write(proc.join("meminfo"), "MemTotal:       16777216 kB\n").unwrap();

        // AMD APU: 512 MiB carve-out + 7.5 GiB GTT = 8 GiB total, with matching *_used counters.
        let amd_dev = fx.0.join("amd/device");
        fs::create_dir_all(&amd_dev).unwrap();
        let (vram_total, gtt_total) = (512u64 << 20, (7u64 << 30) + (512u64 << 20));
        let (vram_used, gtt_used) = (128u64 << 20, 400u64 << 20);
        fs::write(
            amd_dev.join("mem_info_vram_total"),
            format!("{vram_total}\n"),
        )
        .unwrap();
        fs::write(amd_dev.join("mem_info_gtt_total"), format!("{gtt_total}\n")).unwrap();
        fs::write(amd_dev.join("mem_info_vram_used"), format!("{vram_used}\n")).unwrap();
        fs::write(amd_dev.join("mem_info_gtt_used"), format!("{gtt_used}\n")).unwrap();
        let (total, used_sources) = memory_info(&amd_dev, &proc);
        assert_eq!(total, Some(8 << 30));
        assert_eq!(used_sources.len(), 2);
        assert_eq!(read_memory_used(&used_sources), Some(528 << 20));

        // Partial *_used (missing gtt_used): total is still read, whole-device used stays None.
        fs::remove_file(amd_dev.join("mem_info_gtt_used")).unwrap();
        let (total, used_sources) = memory_info(&amd_dev, &proc);
        assert_eq!(total, Some(8 << 30));
        assert!(used_sources.is_empty());
        assert_eq!(read_memory_used(&used_sources), None);

        // Intel i915/xe: no sysfs mem_info_* files -> half of system RAM (8 GiB), no used sources.
        let intel_dev = fx.0.join("intel/device");
        fs::create_dir_all(&intel_dev).unwrap();
        let (total, used_sources) = memory_info(&intel_dev, &proc);
        assert_eq!(total, Some(8 << 30));
        assert!(used_sources.is_empty());

        // Missing /proc/meminfo: gracefully returns None.
        let (total, used_sources) = memory_info(&intel_dev, &fx.0.join("missing-proc"));
        assert_eq!(total, None);
        assert!(used_sources.is_empty());
    }
}
