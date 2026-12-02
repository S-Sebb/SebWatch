//! The disk filesystems mounted, from `/proc/self/mounts`, and the scan of one of them.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::disk::{Folder, KEPT, Mount, Progress, Space};

/// Filesystems smaller than this (an EFI partition, `/boot`) aren't worth a picture.
const SMALLEST: u64 = 1 << 30;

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

/// Disk filesystems in `/proc/self/mounts`: on a block device, not a loop device (snaps), each
/// device and btrfs subvolume once, at its first mount point (bind mounts share it), collapsing
/// child btrfs subvolumes mounted strictly under another mount of the same btrfs filesystem when
/// no intervening mount of another filesystem sits between them.
pub fn mounts() -> Vec<Mount> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let all_mounts = parse_all_mounts(&text);
    let entries: Vec<(Mount, Option<[u8; 16]>)> = disk_mounts(&all_mounts)
        .into_iter()
        .filter_map(|entry| {
            let Space { used, total, id } = space(&entry.path)?;
            if total < SMALLEST {
                return None;
            }
            let fsid = (entry.fs_type == "btrfs")
                .then(|| open(&entry.path).and_then(|fd| btrfs_fsid(fd.as_raw_fd())))
                .flatten();
            Some((
                Mount {
                    label: model(&entry.device).unwrap_or(entry.fs_type),
                    path: entry.path,
                    used,
                    total,
                    id,
                },
                fsid,
            ))
        })
        .collect();
    let known: HashMap<PathBuf, [u8; 16]> = entries
        .iter()
        .filter_map(|(m, fsid)| fsid.map(|id| (m.path.clone(), id)))
        .collect();
    collapse_btrfs_mounts(entries, &all_mounts, |mid, id| {
        mid.fs_type == "btrfs"
            && !is_top_level_subvol(mid)
            && (known.get(&mid.path) == Some(&id)
                || open(&mid.path).and_then(|fd| btrfs_fsid(fd.as_raw_fd())) == Some(id))
    })
}

/// Drops any btrfs mount whose path is strictly under another mount with the same 16-byte btrfs
/// filesystem UUID (both confirmed via `Some(fsid)`), provided no intervening mount of a different
/// filesystem sits between them in `all_mounts`.
fn collapse_btrfs_mounts(
    entries: Vec<(Mount, Option<[u8; 16]>)>,
    all_mounts: &[MountEntry],
    mut mid_same_fs: impl FnMut(&MountEntry, [u8; 16]) -> bool,
) -> Vec<Mount> {
    let btrfs_paths: Vec<(&Path, [u8; 16])> = entries
        .iter()
        .filter_map(|(m, fsid)| fsid.map(|id| (m.path.as_path(), id)))
        .collect();
    entries
        .iter()
        .filter(|(m, fsid)| {
            !fsid.is_some_and(|id| {
                btrfs_paths.iter().any(|&(anc, anc_id)| {
                    anc_id == id
                        && is_strict_child(&m.path, anc)
                        && !has_intervening_mount(&m.path, anc, all_mounts, |mid| {
                            mid_same_fs(mid, id)
                        })
                })
            })
        })
        .map(|(m, _)| m.clone())
        .collect()
}

/// Pure-string mount parsing (for tests): `(device, mount point, type)` of each disk filesystem,
/// each device and subvolume once, omitting btrfs subvolumes mounted strictly under another mount
/// of the same btrfs device when no intervening mount of another filesystem sits between them.
#[cfg(test)]
fn parse_mounts(text: &str) -> Vec<(String, PathBuf, String)> {
    let all_mounts = parse_all_mounts(text);
    let mounts = disk_mounts(&all_mounts);
    mounts
        .iter()
        .filter(|m| {
            if m.fs_type != "btrfs" {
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

/// Collects the `st_dev` values of currently mounted Btrfs child subvolumes strictly under `root`
/// that belong to `root_fsid` and are reachable without crossing another filesystem.
/// Unmounted nested subvolumes (snapper snapshots, Docker btrfs subvolumes), automounts, and
/// top-level `subvolid=5` re-mounts are excluded, so `walk` never calls `openat` on them.
fn mounted_btrfs_subvol_devs(root: &Path, root_fsid: [u8; 16]) -> HashSet<u64> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let all_mounts = parse_all_mounts(&text);
    let mut devs = HashSet::new();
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
        if let Some(st) = stat(fd.as_raw_fd(), None) {
            devs.insert(st.st_dev);
        }
    }
    devs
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
        .map(|fsid| mounted_btrfs_subvol_devs(root, fsid))
        .unwrap_or_default();
    // Kept open past the walk, which takes over `dir`, for the space at the end.
    let held = dir.try_clone().ok()?;
    let mut ctx = WalkContext {
        btrfs,
        allowed_subvols,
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
    /// `st_dev` values of currently mounted child Btrfs subvolumes of the same filesystem
    /// reachable under the scan root without crossing another filesystem.
    allowed_subvols: HashSet<u64>,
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
        if st.st_dev != device && !(is_dir && ctx.allowed_subvols.contains(&st.st_dev)) {
            continue;
        }
        if is_dir {
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            // SAFETY: `fd` is open and `name` a valid C string; a returned fd is ours.
            let sub = unsafe { libc::openat(fd, name.as_ptr(), flags) };
            if sub < 0 {
                continue;
            }
            let sub = unsafe { OwnedFd::from_raw_fd(sub) };
            // What was opened, not what was listed: it may have been swapped since.
            let Some(sub_st) = stat(sub.as_raw_fd(), None) else {
                continue;
            };
            if sub_st.st_dev != device {
                let allowed = ctx.allowed_subvols.contains(&sub_st.st_dev)
                    && ctx
                        .btrfs
                        .is_some_and(|fsid| btrfs_fsid(sub.as_raw_fd()) == Some(fsid));
                if !allowed || !ctx.visited.insert((sub_st.st_dev, sub_st.st_ino)) {
                    continue;
                }
            } else if ctx.visited.contains(&(sub_st.st_dev, sub_st.st_ino)) {
                continue;
            }
            let mut sub = walk(sub, sub_st.st_dev, ctx)?;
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
        // while /boot (ext4) and /mnt/Storage (another device) stay.
        let text = "/dev/nvme0n1p3 / btrfs rw,subvol=/@ 0 0\n\
                    /dev/nvme0n1p3 /home btrfs rw,subvol=/@home 0 0\n\
                    /dev/nvme0n1p3 /swap btrfs rw,subvol=/@swap 0 0\n\
                    /dev/nvme0n1p2 /boot ext4 rw 0 0\n\
                    /dev/sda1 /mnt/Storage btrfs rw,subvol=/ 0 0\n";
        assert_eq!(
            parse_mounts(text),
            [
                ("/dev/nvme0n1p3".into(), "/".into(), "btrfs".into()),
                ("/dev/nvme0n1p2".into(), "/boot".into(), "ext4".into()),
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
    }

    #[test]
    fn collapse_btrfs_mounts_checks_shared_fsid_and_intervening_mounts() {
        let fsid_a = [1u8; 16];
        let fsid_b = [2u8; 16];
        let mount = |path: &str, id: u64| Mount {
            path: path.into(),
            label: "SSD".into(),
            used: 100,
            total: 1000,
            id,
        };
        let all = parse_all_mounts(
            "/dev/sda1 / btrfs rw,subvol=/@ 0 0\n\
             /dev/sdb1 /home btrfs rw,subvol=/@home 0 0\n\
             /dev/sdc1 /srv ext4 rw 0 0\n\
             /dev/sda1 /srv/work btrfs rw,subvol=/@work 0 0\n\
             /dev/sdd1 /mnt/Storage btrfs rw,subvol=/ 0 0\n\
             /dev/sda2 /boot ext4 rw 0 0\n",
        );
        let collapsed = collapse_btrfs_mounts(
            vec![
                (mount("/", 1), Some(fsid_a)),
                (mount("/home", 2), Some(fsid_a)),
                (mount("/srv", 3), None),
                (mount("/srv/work", 4), Some(fsid_a)),
                (mount("/mnt/Storage", 5), Some(fsid_b)),
                (mount("/boot", 6), None),
            ],
            &all,
            |mid, id| mid.fs_type == "btrfs" && mid.path == Path::new("/home") && id == fsid_a,
        );
        let paths: Vec<&Path> = collapsed.iter().map(|m| m.path.as_path()).collect();
        // /home collapses under /, while /srv/work is kept because ext4 /srv sits between them.
        assert_eq!(
            paths,
            [
                Path::new("/"),
                Path::new("/srv"),
                Path::new("/srv/work"),
                Path::new("/mnt/Storage"),
                Path::new("/boot")
            ]
        );

        // If the parent's fsid couldn't be identified (None), children are NOT collapsed.
        let unidentifiable = collapse_btrfs_mounts(
            vec![(mount("/", 1), None), (mount("/home", 2), Some(fsid_a))],
            &all,
            |_, _| false,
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
        let proc_dir = open(Path::new(&format!("/proc/{}", std::process::id()))).unwrap();
        assert_ne!(
            stat(proc_dir.as_raw_fd(), None).unwrap().st_dev,
            root_st.st_dev
        );
        // Only the top level: walking all of `/` would take seconds.
        let mut ctx = WalkContext {
            btrfs,
            allowed_subvols: HashSet::new(),
            linked: HashSet::new(),
            visited: HashSet::from([(root_st.st_dev, root_st.st_ino)]),
            progress: &progress,
        };
        let proc_dir = walk(proc_dir, root_st.st_dev, &mut ctx).unwrap();
        assert_eq!(
            proc_dir.size, 0,
            "nothing in /proc/<pid> is on /'s filesystem"
        );
        assert!(proc_dir.folders.is_empty());
    }
}
