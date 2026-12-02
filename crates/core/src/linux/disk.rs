//! The disk filesystems mounted, from `/proc/self/mounts`, and the scan of one of them.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, OsStr};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::disk::{Folder, KEPT, Mount, Progress, Space};
use crate::model::DiskCounter;

/// Filesystems smaller than this aren't worth a picture.
const SMALLEST: u64 = 1 << 30;

/// Boot and EFI system partitions aren't user-facing drives on the Disk page regardless of size
/// (e.g. Fedora/Nobara's 2 GB `/boot`).
fn is_boot_mount(path: &Path) -> bool {
    path.starts_with("/boot") || path.starts_with("/efi")
}

/// Btrfs superblock magic (`BTRFS_SUPER_MAGIC` in `linux/magic.h`).
const BTRFS_SUPER_MAGIC: u64 = 0x9123_683e;

/// `_IOR(0x94, 31, struct btrfs_ioctl_fs_info_args)` in `linux/btrfs.h`.
const BTRFS_IOC_FS_INFO: libc::Ioctl = 0x8400_941f_u32 as libc::Ioctl;

#[repr(C)]
struct BtrfsFsInfoArgs {
    max_id: u64,
    num_devices: u64,
    fsid: [u8; 16],
    reserved: [u8; 992],
}

const _: () = assert!(std::mem::size_of::<BtrfsFsInfoArgs>() == 1024);

/// One line parsed from `/proc/self/mounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MountEntry {
    device: String,
    path: PathBuf,
    fs_type: String,
    subvol: Option<String>,
    subvolid: Option<u64>,
}

/// True for a Btrfs top-level root tree mount (`subvolid=5` or `subvol=/`).
fn is_top_level_subvol(entry: &MountEntry) -> bool {
    entry.subvolid == Some(5) || entry.subvol.as_deref() == Some("/")
}

/// Parses every mount line in `/proc/self/mounts` (including virtual/non-disk filesystems, needed
/// to detect intervening mounts between a Btrfs parent and a child subvolume mount).
fn parse_all_mounts(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (device, path, fs_type, opts) = (
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            );
            let mut subvol = None;
            let mut subvolid = None;
            for opt in opts.split(',') {
                if let Some(v) = opt.strip_prefix("subvol=") {
                    subvol = Some(v.to_string());
                } else if let Some(v) = opt.strip_prefix("subvolid=") {
                    subvolid = v.parse().ok();
                }
            }
            // Spaces in mount points are written as \040.
            let path = path.replace("\\040", " ");
            Some(MountEntry {
                device: device.into(),
                path: PathBuf::from(path),
                fs_type: fs_type.into(),
                subvol,
                subvolid,
            })
        })
        .collect()
}

/// Disk mounts from `all_mounts`: on a block device, not a loop device (snaps), each
/// `(device, subvol)` once at its first mount point (bind mounts share it).
fn disk_mounts(all_mounts: &[MountEntry]) -> Vec<MountEntry> {
    let mut seen = HashSet::new();
    all_mounts
        .iter()
        .filter(|m| {
            let disk = m.device.starts_with("/dev/") && !m.device.starts_with("/dev/loop");
            disk && seen.insert((m.device.as_str(), m.subvol.as_deref()))
        })
        .cloned()
        .collect()
}

/// True when `path` sits strictly under `ancestor` (component-wise).
fn is_strict_child(path: &Path, ancestor: &Path) -> bool {
    path != ancestor && path.starts_with(ancestor)
}

/// True when some mount in `all_mounts` sits strictly between `ancestor` and `child` and is not
/// accepted by `same_fs` (e.g. an ext4 `/srv` between Btrfs `/` and Btrfs `/srv/work`).
fn has_intervening_mount(
    child: &Path,
    ancestor: &Path,
    all_mounts: &[MountEntry],
    mut same_fs: impl FnMut(&MountEntry) -> bool,
) -> bool {
    all_mounts.iter().any(|mid| {
        is_strict_child(&mid.path, ancestor) && is_strict_child(child, &mid.path) && !same_fs(mid)
    })
}

/// Intermediate directories strictly between `ancestor` and `child`, from shallowest to deepest.
fn intermediate_dirs(ancestor: &Path, child: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut cur = child.parent();
    while let Some(p) = cur {
        if !is_strict_child(p, ancestor) {
            break;
        }
        dirs.push(p.to_path_buf());
        cur = p.parent();
    }
    dirs.reverse();
    dirs
}

/// `lstat(path).st_dev` without following symlinks (and without opening the directory).
fn lstat_dev(path: &Path) -> Option<u64> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a writable stat.
    (unsafe { libc::lstat(c.as_ptr(), &mut st) } == 0).then_some(st.st_dev)
}

/// One candidate mount evaluated by [`collapse_btrfs_mounts`].
struct MountCandidate {
    mount: Mount,
    fsid: Option<[u8; 16]>,
    top_level: bool,
}

/// Disk filesystems in `/proc/self/mounts`: on a block device, not a loop device (snaps),
/// excluding `/boot` and `/efi` mounts, each device and btrfs subvolume once, at its first mount
/// point (bind mounts share it), collapsing child btrfs subvolumes mounted strictly under another
/// mount of the same btrfs filesystem when scanning the parent will reach them.
pub fn mounts() -> Vec<Mount> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    collect_mounts(
        &text,
        space,
        model,
        |path| open(path).and_then(|fd| btrfs_fsid(fd.as_raw_fd())),
        lstat_dev,
    )
}

fn collect_mounts(
    text: &str,
    space_of: impl Fn(&Path) -> Option<Space>,
    model_of: impl Fn(&str) -> Option<String>,
    fsid_of: impl Fn(&Path) -> Option<[u8; 16]>,
    stat_dev: impl FnMut(&Path) -> Option<u64>,
) -> Vec<Mount> {
    let all_mounts = parse_all_mounts(text);
    let entries: Vec<MountCandidate> = disk_mounts(&all_mounts)
        .into_iter()
        .filter(|entry| !is_boot_mount(&entry.path))
        .filter_map(|entry| {
            let Space { used, total, id } = space_of(&entry.path)?;
            if total < SMALLEST {
                return None;
            }
            let top_level = entry.fs_type == "btrfs" && is_top_level_subvol(&entry);
            let fsid = (entry.fs_type == "btrfs")
                .then(|| fsid_of(&entry.path))
                .flatten();
            Some(MountCandidate {
                mount: Mount {
                    label: model_of(&entry.device).unwrap_or(entry.fs_type),
                    path: entry.path,
                    used,
                    total,
                    id,
                },
                fsid,
                top_level,
            })
        })
        .collect();
    let known: HashMap<PathBuf, [u8; 16]> = entries
        .iter()
        .filter_map(|c| c.fsid.map(|id| (c.mount.path.clone(), id)))
        .collect();
    collapse_btrfs_mounts(
        entries,
        &all_mounts,
        |mid, id| {
            mid.fs_type == "btrfs"
                && !is_top_level_subvol(mid)
                && known.get(&mid.path).copied().or_else(|| fsid_of(&mid.path)) == Some(id)
        },
        stat_dev,
    )
}

/// True when walking from `anc` to `child` does not cross any unmounted subvolume or device
/// boundary whose intermediate directory isn't an allowed mounted Btrfs child subvolume.
fn path_reachable_without_unmounted_boundary(
    anc: &Path,
    child: &Path,
    fsid: [u8; 16],
    all_mounts: &[MountEntry],
    mid_same_fs: &mut impl FnMut(&MountEntry, [u8; 16]) -> bool,
    stat_dev: &mut impl FnMut(&Path) -> Option<u64>,
) -> bool {
    let dirs = intermediate_dirs(anc, child);
    if dirs.is_empty() {
        return true;
    }
    let Some(mut cur_dev) = stat_dev(anc) else {
        return false;
    };
    for dir in dirs {
        let Some(dev) = stat_dev(&dir) else {
            return false;
        };
        if dev != cur_dev {
            let allowed_mount = all_mounts
                .iter()
                .any(|m| m.path == dir && mid_same_fs(m, fsid));
            if !allowed_mount {
                return false;
            }
            cur_dev = dev;
        }
    }
    true
}

/// Drops any non-top-level btrfs mount whose path is strictly under another mount with the same
/// 16-byte btrfs filesystem UUID (both confirmed via `Some(fsid)`), provided no intervening mount
/// of a different filesystem or unmounted native subvolume boundary sits between them.
fn collapse_btrfs_mounts(
    entries: Vec<MountCandidate>,
    all_mounts: &[MountEntry],
    mut mid_same_fs: impl FnMut(&MountEntry, [u8; 16]) -> bool,
    mut stat_dev: impl FnMut(&Path) -> Option<u64>,
) -> Vec<Mount> {
    let btrfs_paths: Vec<(&Path, [u8; 16])> = entries
        .iter()
        .filter_map(|c| c.fsid.map(|id| (c.mount.path.as_path(), id)))
        .collect();
    entries
        .iter()
        .filter(|c| {
            if c.top_level {
                return true;
            }
            !c.fsid.is_some_and(|id| {
                btrfs_paths.iter().any(|&(anc, anc_id)| {
                    anc_id == id
                        && is_strict_child(&c.mount.path, anc)
                        && !has_intervening_mount(&c.mount.path, anc, all_mounts, |mid| {
                            mid_same_fs(mid, id)
                        })
                        && path_reachable_without_unmounted_boundary(
                            anc,
                            &c.mount.path,
                            id,
                            all_mounts,
                            &mut mid_same_fs,
                            &mut stat_dev,
                        )
                })
            })
        })
        .map(|c| c.mount.clone())
        .collect()
}

/// Pure-string mount parsing (for tests): `(device, mount point, type)` of each disk filesystem,
/// each device and subvolume once, omitting non-top-level btrfs subvolumes mounted strictly under
/// another mount of the same btrfs device when no intervening mount of another filesystem sits
/// between them.
#[cfg(test)]
fn parse_mounts(text: &str) -> Vec<(String, PathBuf, String)> {
    let all_mounts = parse_all_mounts(text);
    let mounts: Vec<MountEntry> = disk_mounts(&all_mounts)
        .into_iter()
        .filter(|m| !is_boot_mount(&m.path))
        .collect();
    mounts
        .iter()
        .filter(|m| {
            if m.fs_type != "btrfs" || is_top_level_subvol(m) {
                return true;
            }
            !mounts.iter().any(|anc| {
                anc.fs_type == "btrfs"
                    && anc.device == m.device
                    && is_strict_child(&m.path, &anc.path)
                    && !has_intervening_mount(&m.path, &anc.path, &all_mounts, |mid| {
                        mid.fs_type == "btrfs"
                            && mid.device == anc.device
                            && !is_top_level_subvol(mid)
                    })
            })
        })
        .map(|m| (m.device.clone(), m.path.clone(), m.fs_type.clone()))
        .collect()
}

/// Candidate mounted Btrfs child subvolume paths strictly under `root` in `all_mounts`: skips
/// `subvol=/` / `subvolid=5` top-level re-mounts (which would loop or double-count) and skips any
/// child mount blocked by an intervening non-Btrfs or top-level mount.
fn candidate_btrfs_children<'a>(root: &Path, all_mounts: &'a [MountEntry]) -> Vec<&'a MountEntry> {
    all_mounts
        .iter()
        .filter(|m| {
            m.fs_type == "btrfs"
                && is_strict_child(&m.path, root)
                && !is_top_level_subvol(m)
                && !has_intervening_mount(&m.path, root, all_mounts, |mid| {
                    mid.fs_type == "btrfs" && !is_top_level_subvol(mid)
                })
        })
        .collect()
}

/// Collects the mount paths of currently mounted Btrfs child subvolumes strictly under `root`
/// that belong to `root_fsid` and are reachable without crossing another filesystem.
/// Matching by exact mount path ensures unmounted nested subvolumes (snapper snapshots, Docker
/// btrfs subvolumes, or native subvolumes sharing `st_dev` with a bind mount elsewhere),
/// automounts, and top-level `subvolid=5` re-mounts are never opened by `walk`.
fn mounted_btrfs_subvol_paths(root: &Path, root_fsid: [u8; 16]) -> HashSet<PathBuf> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let all_mounts = parse_all_mounts(&text);
    let mut paths = HashSet::new();
    for m in candidate_btrfs_children(root, &all_mounts) {
        // Also ensure every intervening Btrfs mount between `root` and `m` belongs to `root_fsid`.
        if has_intervening_mount(&m.path, root, &all_mounts, |mid| {
            mid.fs_type == "btrfs"
                && !is_top_level_subvol(mid)
                && open(&mid.path).and_then(|fd| btrfs_fsid(fd.as_raw_fd())) == Some(root_fsid)
        }) {
            continue;
        }
        let Some(fd) = open(&m.path) else {
            continue;
        };
        if btrfs_fsid(fd.as_raw_fd()) != Some(root_fsid) {
            continue;
        }
        paths.insert(m.path.clone());
    }
    paths
}

/// Reads cumulative read/write byte counters for every real physical whole-disk block device from
/// `/proc/diskstats` and `/sys/block/<dev>/device`, labelled by primary mount point (`"/"`,
/// `"Storage"`, etc.) or short device name (`"nvme0"`, `"sda"`) when unmounted.
pub fn read_disks() -> Option<Vec<DiskCounter>> {
    let diskstats = fs::read_to_string("/proc/diskstats").ok()?;
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    Some(collect_disks(
        &diskstats,
        &mounts,
        Path::new("/sys/block"),
        Path::new("/sys/class/block"),
    ))
}

fn collect_disks(
    diskstats: &str,
    mounts_text: &str,
    sys_block: &Path,
    sys_class_block: &Path,
) -> Vec<DiskCounter> {
    let physical: Vec<(String, u64, u64)> = parse_diskstats(diskstats)
        .into_iter()
        .filter(|(name, _, _)| is_physical_disk(name, sys_block))
        .collect();
    let physical_names: HashSet<&str> = physical.iter().map(|(n, _, _)| n.as_str()).collect();
    let mounts_by_disk =
        map_mounts_to_disks(mounts_text, &physical_names, sys_block, sys_class_block);

    let mut disks: Vec<DiskCounter> = physical
        .into_iter()
        .map(|(id, read_bytes, write_bytes)| {
            let label = mounts_by_disk
                .get(&id)
                .and_then(|ms| pick_primary_mount(ms))
                .map(mount_label)
                .unwrap_or_else(|| short_disk_name(&id));
            DiskCounter {
                id,
                label,
                read_bytes,
                write_bytes,
            }
        })
        .collect();

    // Put the root disk ("/") first, then mounted disks before unmounted ones, preserving stable
    // device order within each tier.
    disks.sort_by_key(|d| {
        let tier = if d.label == "/" {
            0
        } else if mounts_by_disk.contains_key(&d.id) {
            1
        } else {
            2
        };
        (tier, d.id.clone())
    });
    disks
}

/// Parses `/proc/diskstats` lines into `(device_name, read_bytes, write_bytes)` using 512-byte
/// sectors (kernel `iostats.rst`: field 5 = sectors read, field 9 = sectors written).
pub(crate) fn parse_diskstats(text: &str) -> Vec<(String, u64, u64)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _major = fields.next()?;
            let _minor = fields.next()?;
            let name = fields.next()?;
            // fields after name: 0=reads_completed, 1=reads_merged, 2=sectors_read,
            // 3=read_ms, 4=writes_completed, 5=writes_merged, 6=sectors_written.
            let sectors_read: u64 = fields.nth(2)?.parse().ok()?;
            let sectors_written: u64 = fields.nth(3)?.parse().ok()?;
            Some((
                name.to_string(),
                sectors_read.saturating_mul(512),
                sectors_written.saturating_mul(512),
            ))
        })
        .collect()
}

/// A real physical whole-disk block device: has `/sys/block/<dev>/device`, is not an optical or
/// floppy drive (`sr*`, `fd*`), and has non-zero size when sysfs reports one (skips empty
/// removable card-reader slots).
fn is_physical_disk(name: &str, sys_block: &Path) -> bool {
    if name.starts_with("sr") || name.starts_with("fd") {
        return false;
    }
    let dir = sys_block.join(name);
    if !dir.join("device").exists() {
        return false;
    }
    if let Ok(size) = fs::read_to_string(dir.join("size"))
        && size.trim() == "0"
    {
        return false;
    }
    true
}

/// Maps each mounted block device in `/proc/self/mounts` back to its underlying physical disk(s).
fn map_mounts_to_disks(
    mounts_text: &str,
    physical: &HashSet<&str>,
    sys_block: &Path,
    sys_class_block: &Path,
) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let all_mounts = parse_all_mounts(mounts_text);
    for entry in disk_mounts(&all_mounts) {
        let resolved =
            fs::canonicalize(&entry.device).unwrap_or_else(|_| PathBuf::from(&entry.device));
        let Some(dev_name) = resolved.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let mut roots = Vec::new();
        resolve_physical_disks(
            dev_name,
            physical,
            sys_block,
            sys_class_block,
            0,
            &mut roots,
        );
        let mount_str = entry.path.to_string_lossy().into_owned();
        for disk in roots {
            let bucket = map.entry(disk).or_default();
            if !bucket.contains(&mount_str) {
                bucket.push(mount_str.clone());
            }
        }
    }
    map
}

fn resolve_physical_disks(
    dev_name: &str,
    physical: &HashSet<&str>,
    sys_block: &Path,
    sys_class_block: &Path,
    depth: u8,
    out: &mut Vec<String>,
) {
    if depth > 4 {
        return;
    }
    if physical.contains(dev_name) {
        if !out.iter().any(|d| d == dev_name) {
            out.push(dev_name.to_string());
        }
        return;
    }
    // Check sysfs partition parent (e.g. `/sys/class/block/nvme0n1p4` -> `.../nvme0n1/nvme0n1p4`).
    if let Ok(canon) = fs::canonicalize(sys_class_block.join(dev_name))
        && let Some(parent) = canon
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
        && physical.contains(parent)
    {
        if !out.iter().any(|d| d == parent) {
            out.push(parent.to_string());
        }
        return;
    }
    // Follow device-mapper / md RAID slaves (e.g. LUKS/LVM `/sys/block/dm-0/slaves/*`).
    if let Ok(entries) = fs::read_dir(sys_block.join(dev_name).join("slaves")) {
        let mut found = false;
        for entry in entries.flatten() {
            if let Some(slave) = entry.file_name().to_str() {
                found = true;
                resolve_physical_disks(slave, physical, sys_block, sys_class_block, depth + 1, out);
            }
        }
        if found {
            return;
        }
    }
    // Pure partition-name fallback (used in tests without `/sys/class/block` symlinks).
    if let Some(parent) = physical
        .iter()
        .copied()
        .find(|disk| is_partition_of(dev_name, disk))
        && !out.iter().any(|d| d == parent)
    {
        out.push(parent.to_string());
    }
}

fn is_partition_of(part: &str, disk: &str) -> bool {
    let Some(rest) = part.strip_prefix(disk) else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    // nvme0n1p1 / mmcblk0p2 vs sda1 / vda1.
    let digits = if disk.as_bytes().last().is_some_and(u8::is_ascii_digit) {
        rest.strip_prefix('p').unwrap_or("")
    } else {
        rest
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Chooses the best mount point to name a physical disk: `"/"` always wins, then user-facing
/// mounts (skipping `/boot*`, `/efi`, `/snap/*`, `/var/snap/*` when another mount exists),
/// preferring `/home` and shorter paths.
fn pick_primary_mount(mounts: &[String]) -> Option<&str> {
    if mounts.iter().any(|m| m == "/") {
        return Some("/");
    }
    let is_system_submount = |m: &str| {
        m == "/boot"
            || m.starts_with("/boot/")
            || m == "/efi"
            || m.starts_with("/efi/")
            || m.starts_with("/snap/")
            || m.starts_with("/var/snap/")
    };
    mounts
        .iter()
        .min_by_key(|m| (is_system_submount(m), *m != "/home", m.len(), m.as_str()))
        .map(String::as_str)
}

/// Turns a primary mount point into a short Disk-tile label: `"/"` stays `"/"`, `"/mnt/Storage"`
/// becomes `"Storage"`, `"/media/ssd1"` becomes `"ssd1"`.
fn mount_label(mount: &str) -> String {
    if mount == "/" {
        return "/".to_string();
    }
    Path::new(mount)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| mount.to_string())
}

/// Short device name when a physical disk is unmounted: `"nvme0n1"` -> `"nvme0"`, `"sda"` ->
/// `"sda"`.
fn short_disk_name(dev: &str) -> String {
    if let Some(stem) = dev.strip_suffix("n1")
        && stem.starts_with("nvme")
        && stem.len() > 4
        && stem[4..].bytes().all(|b| b.is_ascii_digit())
    {
        return stem.to_string();
    }
    dev.to_string()
}

/// The model of the drive holding `device` (`/dev/nvme0n1p2`), from sysfs; None for a device
/// mapper (LUKS, LVM) or a drive without one.
fn model(device: &str) -> Option<String> {
    let name = Path::new(device).file_name()?;
    // A partition's sysfs folder sits inside its drive's.
    let dir = fs::canonicalize(Path::new("/sys/class/block").join(name)).ok()?;
    [dir.join("device/model"), dir.parent()?.join("device/model")]
        .iter()
        .find_map(|f| fs::read_to_string(f).ok())
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
}

/// The filesystem holding `path`.
pub fn space(path: &Path) -> Option<Space> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(of(&st))
}

/// The filesystem `fd` is open on.
fn space_of(fd: i32) -> Option<Space> {
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `st` a writable statvfs.
    (unsafe { libc::fstatvfs(fd, &mut st) } == 0).then(|| of(&st))
}

fn of(st: &libc::statvfs) -> Space {
    let block = st.f_frsize;
    let total = st.f_blocks * block;
    Space {
        used: total - st.f_bfree * block,
        total,
        id: st.f_fsid,
    }
}

/// The 16-byte Btrfs filesystem UUID (`fsid`) of `fd`, shared by every subvolume of the same
/// Btrfs filesystem (unlike `statvfs::f_fsid`, into which the kernel XORs each subvolume's root
/// object id). `None` if `fd` is not on Btrfs or the query fails.
fn btrfs_fsid(fd: i32) -> Option<[u8; 16]> {
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `st` a writable statfs.
    if unsafe { libc::fstatfs(fd, &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    if st.f_type as u64 != BTRFS_SUPER_MAGIC {
        return None;
    }
    let mut args: BtrfsFsInfoArgs = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open on Btrfs and `args` matches `struct btrfs_ioctl_fs_info_args`.
    if unsafe { libc::ioctl(fd, BTRFS_IOC_FS_INFO, &mut args) } != 0 {
        return None;
    }
    Some(args.fsid)
}

/// Every file and folder under `root` on `root`'s filesystem (including child Btrfs subvolumes of
/// the same filesystem, while leaving out mount points of other filesystems), as the space it
/// takes on disk; a file with several hard links counts once. Folders that can't be read count as
/// empty. With it, the filesystem's space and id as read on the scan's own handle at its end,
/// whatever is mounted at `root` by then. None if cancelled, or if `root` is a link.
///
/// The root and each folder are opened without following links, each from its parent's open
/// handle, and their filesystem checked on that handle: run as root, a folder swapped for a link
/// mid-scan can't lead the scan elsewhere.
pub fn scan(root: &Path, progress: &Progress) -> Option<(Folder, Space)> {
    let dir = open(root)?;
    let fd = dir.as_raw_fd();
    let root_st = stat(fd, None)?;
    let btrfs = btrfs_fsid(fd);
    let allowed_subvols = btrfs
        .map(|fsid| mounted_btrfs_subvol_paths(root, fsid))
        .unwrap_or_default();
    // Kept open past the walk, which takes over `dir`, for the space at the end.
    let held = dir.try_clone().ok()?;
    let mut ctx = WalkContext {
        btrfs,
        allowed_subvols,
        path: root.to_path_buf(),
        linked: HashSet::new(),
        visited: HashSet::from([(root_st.st_dev, root_st.st_ino)]),
        progress,
    };
    let mut folder = walk(dir, root_st.st_dev, &mut ctx)?;
    folder.name = root.display().to_string();
    Some((folder, space_of(held.as_raw_fd())?))
}

struct WalkContext<'a> {
    /// For a Btrfs root, its 16-byte filesystem UUID for open-fd TOCTOU verification when crossing
    /// into a mounted child subvolume.
    btrfs: Option<[u8; 16]>,
    /// Exact mount paths of currently mounted child Btrfs subvolumes of the same filesystem
    /// reachable under the scan root without crossing another filesystem.
    allowed_subvols: HashSet<PathBuf>,
    /// Current directory path during `walk`, maintained only while `allowed_subvols` is non-empty.
    path: PathBuf,
    /// Hard-linked files already counted, keyed by `(st_dev, st_ino)` because inode numbers
    /// restart per Btrfs subvolume.
    linked: HashSet<(u64, u64)>,
    /// Root and crossed subvolume roots already visited, keyed by `(st_dev, st_ino)`, guarding
    /// against bind-mount loops and duplicate subvolume mounts without storing every directory.
    visited: HashSet<(u64, u64)>,
    progress: &'a Progress,
}

/// Whether a file with `(st_dev, st_ino)` and `st_nlink` should be counted.
fn should_count_file(linked: &mut HashSet<(u64, u64)>, dev: u64, ino: u64, nlink: u64) -> bool {
    nlink < 2 || linked.insert((dev, ino))
}

/// `path` opened as a folder, not through a link at its end.
fn open(path: &Path) -> Option<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `c` is a valid C string; a returned fd is ours.
    let fd = unsafe { libc::open(c.as_ptr(), flags) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `fstat` of `dir` itself (`name` None), else `fstatat` of `name` in it, not following links.
fn stat(dir: i32, name: Option<&CStr>) -> Option<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is an open fd, `name` a valid C string and `st` a writable stat.
    let done = match name {
        None => unsafe { libc::fstat(dir, &mut st) },
        Some(name) => unsafe {
            libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        },
    };
    (done == 0).then_some(st)
}

/// An open folder being listed; closed on drop.
struct Listing(*mut libc::DIR);

impl Drop for Listing {
    fn drop(&mut self) {
        // SAFETY: from fdopendir, closed only here.
        unsafe { libc::closedir(self.0) };
    }
}

fn walk(dir: OwnedFd, device: u64, ctx: &mut WalkContext<'_>) -> Option<Folder> {
    let mut folder = Folder::default();
    // The folder's own entries take space too.
    if let Some(st) = stat(dir.as_raw_fd(), None) {
        folder.size += st.st_blocks as u64 * 512;
    }
    // SAFETY: fdopendir takes over the fd; Listing closes it.
    let listing = unsafe { libc::fdopendir(dir.into_raw_fd()) };
    if listing.is_null() {
        return Some(folder);
    }
    let listing = Listing(listing);
    // SAFETY: an open DIR.
    let fd = unsafe { libc::dirfd(listing.0) };
    loop {
        // Per entry: a folder of a million files alone takes seconds.
        if ctx.progress.cancel.load(Ordering::Relaxed) {
            return None;
        }
        // SAFETY: an open DIR; the entry stays valid until the next readdir.
        let entry = unsafe { libc::readdir(listing.0) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let Some(st) = stat(fd, Some(name)) else {
            continue;
        };
        let is_dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
        let maybe_cross = st.st_dev != device;
        if maybe_cross && (!is_dir || ctx.allowed_subvols.is_empty()) {
            continue;
        }
        if is_dir {
            let track_path = !ctx.allowed_subvols.is_empty();
            if track_path {
                ctx.path.push(OsStr::from_bytes(name.to_bytes()));
            }
            if maybe_cross && !ctx.allowed_subvols.contains(&ctx.path) {
                if track_path {
                    ctx.path.pop();
                }
                continue;
            }
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            // SAFETY: `fd` is open and `name` a valid C string; a returned fd is ours.
            let sub = unsafe { libc::openat(fd, name.as_ptr(), flags) };
            if sub < 0 {
                if track_path {
                    ctx.path.pop();
                }
                continue;
            }
            let sub = unsafe { OwnedFd::from_raw_fd(sub) };
            // What was opened, not what was listed: it may have been swapped since.
            let Some(sub_st) = stat(sub.as_raw_fd(), None) else {
                if track_path {
                    ctx.path.pop();
                }
                continue;
            };
            let ok = if sub_st.st_dev != device {
                let allowed = ctx.allowed_subvols.contains(&ctx.path)
                    && ctx
                        .btrfs
                        .is_some_and(|fsid| btrfs_fsid(sub.as_raw_fd()) == Some(fsid));
                allowed && ctx.visited.insert((sub_st.st_dev, sub_st.st_ino))
            } else {
                !ctx.visited.contains(&(sub_st.st_dev, sub_st.st_ino))
            };
            if !ok {
                if track_path {
                    ctx.path.pop();
                }
                continue;
            }
            let sub = walk(sub, sub_st.st_dev, ctx);
            if track_path {
                ctx.path.pop();
            }
            let mut sub = sub?;
            folder.size += sub.size;
            if sub.size >= KEPT {
                sub.name = String::from_utf8_lossy(name.to_bytes()).into();
                folder.folders.push(sub);
            } else if sub.size > 0 {
                folder.small_folders = true;
            }
        } else if should_count_file(&mut ctx.linked, st.st_dev, st.st_ino, st.st_nlink) {
            let size = st.st_blocks as u64 * 512;
            folder.size += size;
            folder.files += size;
            ctx.progress.files.fetch_add(1, Ordering::Relaxed);
            ctx.progress.bytes.fetch_add(size, Ordering::Relaxed);
        }
    }
    folder.folders.sort_by_key(|f| std::cmp::Reverse(f.size));
    folder.folders.shrink_to_fit();
    Some(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_lists_each_disk_once_without_loops_or_virtual_filesystems() {
        let text = "proc /proc proc rw 0 0\n\
                    /dev/nvme0n1p2 / ext4 rw 0 0\n\
                    tmpfs /tmp tmpfs rw 0 0\n\
                    /dev/loop3 /snap/core22/1 squashfs ro 0 0\n\
                    /dev/sda1 /mnt/My\\040Disk btrfs rw,subvol=/@ 0 0\n\
                    /dev/sda1 /home btrfs rw,subvol=/@home 0 0\n\
                    /dev/sda1 /srv/home btrfs rw,subvol=/@home 0 0\n\
                    /dev/nvme0n1p2 /var/bind ext4 rw 0 0\n";
        assert_eq!(
            parse_mounts(text),
            [
                ("/dev/nvme0n1p2".into(), "/".into(), "ext4".into()),
                ("/dev/sda1".into(), "/mnt/My Disk".into(), "btrfs".into()),
                ("/dev/sda1".into(), "/home".into(), "btrfs".into()),
            ]
        );
    }

    #[test]
    fn btrfs_child_subvolumes_collapse_under_parent_mount() {
        // Standard Btrfs layout: /, /home, /swap on the same partition collapse to /,
        // /boot (ext4) is excluded as a boot mount, and /mnt/Storage (another device) stays.
        let text = "/dev/nvme0n1p3 / btrfs rw,subvol=/@ 0 0\n\
                    /dev/nvme0n1p3 /home btrfs rw,subvol=/@home 0 0\n\
                    /dev/nvme0n1p3 /swap btrfs rw,subvol=/@swap 0 0\n\
                    /dev/nvme0n1p2 /boot ext4 rw 0 0\n\
                    /dev/sda1 /mnt/Storage btrfs rw,subvol=/ 0 0\n";
        assert_eq!(
            parse_mounts(text),
            [
                ("/dev/nvme0n1p3".into(), "/".into(), "btrfs".into()),
                ("/dev/sda1".into(), "/mnt/Storage".into(), "btrfs".into()),
            ]
        );

        // Order doesn't matter: /home listed before / still collapses under /.
        let reversed = "/dev/nvme0n1p3 /home btrfs rw,subvol=/@home 0 0\n\
                        /dev/nvme0n1p3 / btrfs rw,subvol=/@ 0 0\n";
        assert_eq!(
            parse_mounts(reversed),
            [("/dev/nvme0n1p3".into(), "/".into(), "btrfs".into())]
        );

        // Standalone subvolumes with no common parent mount are both kept, including prefix traps.
        let standalone = "/dev/sda1 /mnt/a btrfs rw,subvol=/@a 0 0\n\
                          /dev/sda1 /mnt/ab btrfs rw,subvol=/@ab 0 0\n\
                          /dev/sda1 /mnt/b btrfs rw,subvol=/@b 0 0\n\
                          /dev/sda1 /mnt/a/nested btrfs rw,subvol=/@nested 0 0\n";
        assert_eq!(
            parse_mounts(standalone),
            [
                ("/dev/sda1".into(), "/mnt/a".into(), "btrfs".into()),
                ("/dev/sda1".into(), "/mnt/ab".into(), "btrfs".into()),
                ("/dev/sda1".into(), "/mnt/b".into(), "btrfs".into()),
            ]
        );

        // Separate ext4 /home partition under a Btrfs / is untouched.
        let separate_home = "/dev/nvme0n1p3 / btrfs rw,subvol=/@ 0 0\n\
                             /dev/nvme0n1p4 /home ext4 rw 0 0\n";
        assert_eq!(
            parse_mounts(separate_home),
            [
                ("/dev/nvme0n1p3".into(), "/".into(), "btrfs".into()),
                ("/dev/nvme0n1p4".into(), "/home".into(), "ext4".into()),
            ]
        );

        // An intervening mount of a different filesystem (ext4 /srv or tmpfs /run) blocks
        // collapsing a Btrfs subvolume mounted underneath it.
        let intervening = "/dev/nvme0n1p3 / btrfs rw,subvol=/@ 0 0\n\
                           /dev/sdb1 /srv ext4 rw 0 0\n\
                           /dev/nvme0n1p3 /srv/work btrfs rw,subvol=/@work 0 0\n\
                           tmpfs /run tmpfs rw 0 0\n\
                           /dev/nvme0n1p3 /run/sub btrfs rw,subvol=/@run 0 0\n";
        assert_eq!(
            parse_mounts(intervening),
            [
                ("/dev/nvme0n1p3".into(), "/".into(), "btrfs".into()),
                ("/dev/sdb1".into(), "/srv".into(), "ext4".into()),
                ("/dev/nvme0n1p3".into(), "/srv/work".into(), "btrfs".into()),
                ("/dev/nvme0n1p3".into(), "/run/sub".into(), "btrfs".into()),
            ]
        );

        // Top-level subvol=/ or subvolid=5 child mounts under a non-top-level / are NOT collapsed
        // (the scanner skips them to avoid loops/double-counting).
        let top_level_child = "/dev/nvme0n1p3 / btrfs rw,subvolid=256,subvol=/@ 0 0\n\
                               /dev/nvme0n1p3 /home btrfs rw,subvolid=257,subvol=/@home 0 0\n\
                               /dev/nvme0n1p3 /mnt/btrfs-root btrfs rw,subvolid=5,subvol=/ 0 0\n\
                               /dev/nvme0n1p3 /mnt/top-by-id btrfs rw,subvolid=5 0 0\n";
        assert_eq!(
            parse_mounts(top_level_child),
            [
                ("/dev/nvme0n1p3".into(), "/".into(), "btrfs".into()),
                (
                    "/dev/nvme0n1p3".into(),
                    "/mnt/btrfs-root".into(),
                    "btrfs".into()
                ),
                (
                    "/dev/nvme0n1p3".into(),
                    "/mnt/top-by-id".into(),
                    "btrfs".into()
                ),
            ]
        );

        // Conversely, a top-level / parent still collapses non-top-level child subvolumes.
        let top_level_parent = "/dev/nvme0n1p3 / btrfs rw,subvolid=5,subvol=/ 0 0\n\
                                /dev/nvme0n1p3 /home btrfs rw,subvolid=257,subvol=/@home 0 0\n";
        assert_eq!(
            parse_mounts(top_level_parent),
            [("/dev/nvme0n1p3".into(), "/".into(), "btrfs".into())]
        );
    }

    #[test]
    fn mounts_excludes_boot_and_efi_regardless_of_size() {
        const GIB: u64 = 1 << 30;
        let text = "/dev/nvme0n1p1 /boot/efi vfat rw 0 0\n\
                    /dev/nvme0n1p2 /boot ext4 rw 0 0\n\
                    /dev/nvme0n1p3 /efi vfat rw 0 0\n\
                    /dev/nvme0n1p4 / btrfs rw,subvol=/@ 0 0\n\
                    /dev/nvme0n1p4 /home btrfs rw,subvol=/@home 0 0\n\
                    /dev/sda1 /mnt/Storage ext4 rw 0 0\n\
                    /dev/sdb1 /boot2 ext4 rw 0 0\n\
                    /dev/sdc1 /mnt/tiny ext4 rw 0 0\n";
        let spaces = HashMap::from([
            (
                Path::new("/boot/efi"),
                Space {
                    used: GIB / 2,
                    total: 2 * GIB,
                    id: 1,
                },
            ),
            (
                Path::new("/boot"),
                Space {
                    used: 400 << 20,
                    total: 2 * GIB,
                    id: 2,
                },
            ),
            (
                Path::new("/efi"),
                Space {
                    used: 100 << 20,
                    total: 2 * GIB,
                    id: 3,
                },
            ),
            (
                Path::new("/"),
                Space {
                    used: 200 * GIB,
                    total: 500 * GIB,
                    id: 4,
                },
            ),
            (
                Path::new("/home"),
                Space {
                    used: 200 * GIB,
                    total: 500 * GIB,
                    id: 5,
                },
            ),
            (
                Path::new("/mnt/Storage"),
                Space {
                    used: 800 * GIB,
                    total: 2000 * GIB,
                    id: 6,
                },
            ),
            (
                Path::new("/boot2"),
                Space {
                    used: GIB,
                    total: 10 * GIB,
                    id: 7,
                },
            ),
            (
                Path::new("/mnt/tiny"),
                Space {
                    used: 100 << 20,
                    total: 512 << 20,
                    id: 8,
                },
            ),
        ]);
        let fsid_root = [7u8; 16];
        let mounts = collect_mounts(
            text,
            |p| spaces.get(p).copied(),
            |_| Some("SSD".into()),
            |p| matches!(p.to_str(), Some("/" | "/home")).then_some(fsid_root),
            |_| Some(30),
        );
        let paths: Vec<&Path> = mounts.iter().map(|m| m.path.as_path()).collect();
        // 2 GiB /boot, /boot/efi, and /efi are excluded; /mnt/tiny (< 1 GiB) is excluded;
        // /home collapses under /; /, /mnt/Storage, and prefix-trap /boot2 remain.
        assert_eq!(
            paths,
            [
                Path::new("/"),
                Path::new("/mnt/Storage"),
                Path::new("/boot2")
            ]
        );
    }

    #[test]
    fn intermediate_dirs_lists_strict_parents_shallowest_first() {
        assert!(intermediate_dirs(Path::new("/"), Path::new("/home")).is_empty());
        assert_eq!(
            intermediate_dirs(Path::new("/"), Path::new("/a/b/c")),
            [PathBuf::from("/a"), PathBuf::from("/a/b")]
        );
        assert_eq!(
            intermediate_dirs(Path::new("/mnt"), Path::new("/mnt/a/b")),
            [PathBuf::from("/mnt/a")]
        );
    }

    #[test]
    fn collapse_btrfs_mounts_checks_shared_fsid_intervening_top_level_and_unmounted_subvols() {
        let fsid_a = [1u8; 16];
        let fsid_b = [2u8; 16];
        let cand = |path: &str, id: u64, fsid: Option<[u8; 16]>, top_level: bool| MountCandidate {
            mount: Mount {
                path: path.into(),
                label: "SSD".into(),
                used: 100,
                total: 1000,
                id,
            },
            fsid,
            top_level,
        };
        let all = parse_all_mounts(
            "/dev/sda1 / btrfs rw,subvolid=256,subvol=/@ 0 0\n\
             /dev/sdb1 /home btrfs rw,subvolid=257,subvol=/@home 0 0\n\
             /dev/sda1 /var btrfs rw,subvolid=258,subvol=/@var 0 0\n\
             /dev/sda1 /var/log btrfs rw,subvolid=259,subvol=/@log 0 0\n\
             /dev/sda1 /data/projects btrfs rw,subvolid=260,subvol=/@projects 0 0\n\
             /dev/sda1 /mnt/btrfs-root btrfs rw,subvolid=5,subvol=/ 0 0\n\
             /dev/sdc1 /srv ext4 rw 0 0\n\
             /dev/sda1 /srv/work btrfs rw,subvolid=261,subvol=/@work 0 0\n\
             /dev/sdd1 /mnt/Storage btrfs rw,subvol=/ 0 0\n\
             /dev/sda2 /boot ext4 rw 0 0\n",
        );
        // Simulate st_dev: / is 30, /var is mounted subvol 31, /data is an UNMOUNTED native
        // subvol 32 (not in `all`), /mnt is a plain dir on / (30).
        let devs = HashMap::from([
            (Path::new("/"), 30u64),
            (Path::new("/var"), 31),
            (Path::new("/data"), 32),
            (Path::new("/mnt"), 30),
        ]);
        let collapsed = collapse_btrfs_mounts(
            vec![
                cand("/", 1, Some(fsid_a), false),
                cand("/home", 2, Some(fsid_a), false),
                cand("/var", 3, Some(fsid_a), false),
                cand("/var/log", 4, Some(fsid_a), false),
                cand("/data/projects", 5, Some(fsid_a), false),
                cand("/mnt/btrfs-root", 6, Some(fsid_a), true),
                cand("/srv", 7, None, false),
                cand("/srv/work", 8, Some(fsid_a), false),
                cand("/mnt/Storage", 9, Some(fsid_b), true),
                cand("/boot", 10, None, false),
            ],
            &all,
            |mid, id| {
                mid.fs_type == "btrfs"
                    && !is_top_level_subvol(mid)
                    && matches!(mid.path.to_str(), Some("/home" | "/var"))
                    && id == fsid_a
            },
            |p| devs.get(p).copied(),
        );
        let paths: Vec<&Path> = collapsed.iter().map(|m| m.path.as_path()).collect();
        // /home, /var, and /var/log collapse under /.
        // /data/projects stays because unmounted native subvolume /data sits between / and it.
        // /mnt/btrfs-root stays because it is a top-level subvol=/ mount.
        // /srv/work stays because ext4 /srv sits between / and it.
        assert_eq!(
            paths,
            [
                Path::new("/"),
                Path::new("/data/projects"),
                Path::new("/mnt/btrfs-root"),
                Path::new("/srv"),
                Path::new("/srv/work"),
                Path::new("/mnt/Storage"),
                Path::new("/boot"),
            ]
        );

        // If the parent's fsid couldn't be identified (None), children are NOT collapsed.
        let unidentifiable = collapse_btrfs_mounts(
            vec![
                cand("/", 1, None, false),
                cand("/home", 2, Some(fsid_a), false),
            ],
            &all,
            |_, _| false,
            |_| Some(30),
        );
        let paths: Vec<&Path> = unidentifiable.iter().map(|m| m.path.as_path()).collect();
        assert_eq!(paths, [Path::new("/"), Path::new("/home")]);
    }

    #[test]
    fn candidate_btrfs_children_skips_top_level_and_intervening_mounts() {
        let all = parse_all_mounts(
            "/dev/nvme0n1p3 / btrfs rw,subvolid=256,subvol=/@ 0 0\n\
             /dev/nvme0n1p3 /home btrfs rw,subvolid=257,subvol=/@home 0 0\n\
             /dev/nvme0n1p3 /var btrfs rw,subvolid=258,subvol=/@var 0 0\n\
             /dev/nvme0n1p3 /var/log btrfs rw,subvolid=259,subvol=/@log 0 0\n\
             /dev/nvme0n1p3 /mnt/btrfs-root btrfs rw,subvolid=5,subvol=/ 0 0\n\
             /dev/nvme0n1p3 /mnt/top-by-id btrfs rw,subvolid=5 0 0\n\
             /dev/sdb1 /srv ext4 rw 0 0\n\
             /dev/nvme0n1p3 /srv/work btrfs rw,subvolid=260,subvol=/@work 0 0\n\
             systemd-1 /media/NAS autofs rw 0 0\n",
        );
        let paths: Vec<&Path> = candidate_btrfs_children(Path::new("/"), &all)
            .into_iter()
            .map(|m| m.path.as_path())
            .collect();
        assert_eq!(
            paths,
            [Path::new("/home"), Path::new("/var"), Path::new("/var/log"),]
        );
    }

    #[test]
    fn hardlinks_are_deduplicated_per_device_and_inode() {
        let mut linked = HashSet::new();
        // Same inode on two different Btrfs subvolumes (distinct st_dev) must both count.
        assert!(should_count_file(&mut linked, 30, 256, 2));
        assert!(should_count_file(&mut linked, 31, 256, 2));
        // Second hard link on the same subvolume is deduplicated.
        assert!(!should_count_file(&mut linked, 30, 256, 2));
        assert!(!should_count_file(&mut linked, 31, 256, 2));
        // Files with a single link always count without entering the set.
        assert!(should_count_file(&mut linked, 30, 999, 1));
        assert!(should_count_file(&mut linked, 30, 999, 1));
    }

    #[test]
    fn scan_adds_up_folders_counts_hard_links_once_and_keeps_big_folders() {
        let root = tempfile::tempdir().unwrap();
        let big = root.path().join("big/inner");
        fs::create_dir_all(&big).unwrap();
        fs::create_dir(root.path().join("small")).unwrap();
        fs::write(big.join("data"), vec![1u8; 3 << 20]).unwrap();
        fs::write(root.path().join("small/note"), "hi").unwrap();
        fs::hard_link(big.join("data"), big.join("link")).unwrap();

        let progress = Progress::default();
        let (tree, space) = scan(root.path(), &progress).unwrap();
        assert_eq!(space.id, self::space(root.path()).unwrap().id);
        let names: Vec<&str> = tree.folders.iter().map(|f| f.name.as_str()).collect();
        // "small" holds only a few KB, under KEPT; "big" counts its data once, not per link.
        assert_eq!(names, ["big"]);
        let big = &tree.folders[0];
        assert!(big.size >= 3 << 20 && big.size < 4 << 20, "{}", big.size);
        assert_eq!(big.files, 0);
        assert!(!big.small_folders);
        assert_eq!(big.folders[0].name, "inner");
        assert!(big.folders[0].files >= 3 << 20 && big.folders[0].files < 4 << 20);
        assert!(!big.folders[0].small_folders);
        assert_eq!(tree.files, 0);
        assert!(tree.small_folders);
        assert!(tree.size > big.size && tree.size < big.size + (1 << 20));
        assert_eq!(progress.files.load(Ordering::Relaxed), 2);

        // A link at the root isn't followed.
        let link = root.path().join("link");
        std::os::unix::fs::symlink(root.path().join("big"), &link).unwrap();
        assert_eq!(scan(&link, &Progress::default()), None);

        progress.cancel.store(true, Ordering::Relaxed);
        assert_eq!(scan(root.path(), &progress), None);
    }

    /// Entries on another filesystem are skipped: walking this process's `/proc` folder as if
    /// it were on `/`'s filesystem finds nothing to count.
    #[test]
    fn scan_stays_on_its_filesystem() {
        let root = Path::new("/");
        let progress = Progress::default();
        let root_fd = open(root).unwrap();
        let root_st = stat(root_fd.as_raw_fd(), None).unwrap();
        let btrfs = btrfs_fsid(root_fd.as_raw_fd());
        // Not `/proc/self`: a link, which the root isn't opened through.
        let proc_path = PathBuf::from(format!("/proc/{}", std::process::id()));
        let proc_dir = open(&proc_path).unwrap();
        assert_ne!(
            stat(proc_dir.as_raw_fd(), None).unwrap().st_dev,
            root_st.st_dev
        );
        // Only the top level: walking all of `/` would take seconds.
        // Also populate `allowed_subvols` with an unrelated path so path-tracking and exact
        // mount-path filtering are both exercised.
        let mut ctx = WalkContext {
            btrfs,
            allowed_subvols: HashSet::from([PathBuf::from("/unrelated/subvol")]),
            path: proc_path.clone(),
            linked: HashSet::new(),
            visited: HashSet::from([(root_st.st_dev, root_st.st_ino)]),
            progress: &progress,
        };
        let proc_dir = walk(proc_dir, root_st.st_dev, &mut ctx).unwrap();
        assert_eq!(ctx.path, proc_path);
        assert_eq!(
            proc_dir.size, 0,
            "nothing in /proc/<pid> is on /'s filesystem"
        );
        assert!(proc_dir.folders.is_empty());
    }

    #[test]
    fn parses_diskstats_filters_physical_disks_and_labels_from_mounts() {
        let root = tempfile::tempdir().unwrap();
        let sys_block = root.path().join("block");
        let sys_class = root.path().join("class_block");
        fs::create_dir_all(&sys_class).unwrap();
        for (dev, has_device, size) in [
            ("loop0", false, "102400"),
            ("dm-0", false, "500000"),
            ("nvme0n1", true, "1875385008"),
            ("nvme1n1", true, "15002931888"),
            ("sda", true, "1000000"),
            ("sdb", true, "0"),
            ("sr0", true, "2097151"),
        ] {
            let dir = sys_block.join(dev);
            fs::create_dir_all(&dir).unwrap();
            if has_device {
                fs::create_dir_all(dir.join("device")).unwrap();
            }
            fs::write(dir.join("size"), format!("{size}\n")).unwrap();
        }

        let diskstats = "\
   7       0 loop0 80 0 100 10 0 0 200 0 0 10 10 0 0 0 0 0 0
 253       0 dm-0 10 0 50 1 0 0 60 0 0 1 1 0 0 0 0 0 0
 259       0 nvme0n1 100 0 1000 10 50 0 2000 20 0 10 30 0 0 0 0 0 0
 259       1 nvme0n1p1 10 0 100 1 5 0 200 2 0 1 3 0 0 0 0 0 0
 259       2 nvme0n1p4 90 0 900 9 45 0 1800 18 0 9 27 0 0 0 0 0 0
 259       5 nvme1n1 200 0 3000 30 100 0 4000 40 0 20 70 0 0 0 0 0 0
   8       0 sda 10 0 20 1 5 0 40 2 0 1 3 0 0 0 0 0 0
   8      16 sdb 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
  11       0 sr0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
";
        let mounts = "\
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
/dev/nvme0n1p4 / ext4 rw 0 0
/dev/nvme1n1 /mnt/Storage ext4 rw 0 0
";
        let disks = collect_disks(diskstats, mounts, &sys_block, &sys_class);
        assert_eq!(
            disks,
            [
                DiskCounter {
                    id: "nvme0n1".into(),
                    label: "/".into(),
                    read_bytes: 1000 * 512,
                    write_bytes: 2000 * 512,
                },
                DiskCounter {
                    id: "nvme1n1".into(),
                    label: "Storage".into(),
                    read_bytes: 3000 * 512,
                    write_bytes: 4000 * 512,
                },
                DiskCounter {
                    id: "sda".into(),
                    label: "sda".into(),
                    read_bytes: 20 * 512,
                    write_bytes: 40 * 512,
                },
            ]
        );
        assert_eq!(short_disk_name("nvme0n1"), "nvme0");
        assert_eq!(short_disk_name("nvme1n2"), "nvme1n2");
        assert_eq!(short_disk_name("sda"), "sda");
    }
}
