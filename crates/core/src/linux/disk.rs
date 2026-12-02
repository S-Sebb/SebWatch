//! The disk filesystems mounted, from `/proc/self/mounts`, and the scan of one of them.

use std::collections::HashSet;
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

/// Disk filesystems in `/proc/self/mounts`: on a block device, not a loop device (snaps), each
/// device and btrfs subvolume once, at its first mount point (bind mounts share it), collapsing
/// child btrfs subvolumes mounted strictly under another mount of the same btrfs filesystem.
pub fn mounts() -> Vec<Mount> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let entries: Vec<(Mount, Option<[u8; 16]>)> = parse_mounts(&text)
        .into_iter()
        .filter_map(|(device, path, fs_type)| {
            let Space { used, total, id } = space(&path)?;
            if total < SMALLEST {
                return None;
            }
            let fsid = (fs_type == "btrfs")
                .then(|| open(&path).and_then(|fd| btrfs_fsid(fd.as_raw_fd())))
                .flatten();
            Some((
                Mount {
                    label: model(&device).unwrap_or(fs_type),
                    path,
                    used,
                    total,
                    id,
                },
                fsid,
            ))
        })
        .collect();
    collapse_btrfs_mounts(entries)
}

/// True when `path` sits strictly under `ancestor` (component-wise).
fn is_strict_child(path: &Path, ancestor: &Path) -> bool {
    path != ancestor && path.starts_with(ancestor)
}

/// Drops any btrfs mount whose path is strictly under another mount with the same 16-byte btrfs
/// filesystem UUID (handles multi-device btrfs or device path aliases in `/proc/self/mounts`).
fn collapse_btrfs_mounts(entries: Vec<(Mount, Option<[u8; 16]>)>) -> Vec<Mount> {
    let btrfs_paths: Vec<(&Path, [u8; 16])> = entries
        .iter()
        .filter_map(|(m, fsid)| fsid.map(|id| (m.path.as_path(), id)))
        .collect();
    entries
        .iter()
        .filter(|(m, fsid)| {
            !fsid.is_some_and(|id| {
                btrfs_paths
                    .iter()
                    .any(|&(other, other_id)| other_id == id && is_strict_child(&m.path, other))
            })
        })
        .map(|(m, _)| m.clone())
        .collect()
}

/// (device, mount point, type) of each disk filesystem, each device and subvolume once, omitting
/// btrfs subvolumes mounted strictly under another mount of the same btrfs device.
fn parse_mounts(text: &str) -> Vec<(String, PathBuf, String)> {
    let mut seen = HashSet::new();
    let mounts: Vec<(String, PathBuf, String)> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (device, path, fs_type) = (fields.next()?, fields.next()?, fields.next()?);
            let subvol = fields.next()?.split(',').find(|o| o.starts_with("subvol="));
            let disk = device.starts_with("/dev/") && !device.starts_with("/dev/loop");
            (disk && seen.insert((device, subvol))).then(|| {
                // Spaces in mount points are written as \040.
                let path = path.replace("\\040", " ");
                (device.into(), PathBuf::from(path), fs_type.into())
            })
        })
        .collect();
    mounts
        .iter()
        .filter(|(device, path, fs_type)| {
            if fs_type != "btrfs" {
                return true;
            }
            !mounts.iter().any(|(other_dev, other_path, other_fs)| {
                other_fs == "btrfs" && other_dev == device && is_strict_child(path, other_path)
            })
        })
        .cloned()
        .collect()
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
    // Kept open past the walk, which takes over `dir`, for the space at the end.
    let held = dir.try_clone().ok()?;
    let mut ctx = WalkContext {
        btrfs,
        linked: HashSet::new(),
        visited: HashSet::from([(root_st.st_dev, root_st.st_ino)]),
        progress,
    };
    let mut folder = walk(dir, root_st.st_dev, &mut ctx)?;
    folder.name = root.display().to_string();
    Some((folder, space_of(held.as_raw_fd())?))
}

struct WalkContext<'a> {
    /// For a Btrfs root, its 16-byte filesystem UUID so child subvolumes of the same filesystem
    /// are scanned despite having distinct synthetic `st_dev` values.
    btrfs: Option<[u8; 16]>,
    /// Hard-linked files already counted, keyed by `(st_dev, st_ino)` because inode numbers
    /// restart per Btrfs subvolume.
    linked: HashSet<(u64, u64)>,
    /// Directories already visited, keyed by `(st_dev, st_ino)`, guarding against bind-mount
    /// loops and duplicate subvolume mounts.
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
        if st.st_dev != device && !(is_dir && ctx.btrfs.is_some()) {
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
            let same_fs = sub_st.st_dev == device
                || ctx
                    .btrfs
                    .is_some_and(|fsid| btrfs_fsid(sub.as_raw_fd()) == Some(fsid));
            if !same_fs || !ctx.visited.insert((sub_st.st_dev, sub_st.st_ino)) {
                continue;
            }
            let mut sub = walk(sub, sub_st.st_dev, ctx)?;
            folder.size += sub.size;
            if sub.size >= KEPT {
                sub.name = String::from_utf8_lossy(name.to_bytes()).into();
                folder.folders.push(sub);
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
    }

    #[test]
    fn collapse_btrfs_mounts_handles_shared_fsid_across_devices() {
        let fsid_a = [1u8; 16];
        let fsid_b = [2u8; 16];
        let mount = |path: &str, id: u64| Mount {
            path: path.into(),
            label: "SSD".into(),
            used: 100,
            total: 1000,
            id,
        };
        let collapsed = collapse_btrfs_mounts(vec![
            (mount("/", 1), Some(fsid_a)),
            (mount("/home", 2), Some(fsid_a)),
            (mount("/mnt/Storage", 3), Some(fsid_b)),
            (mount("/boot", 4), None),
        ]);
        let paths: Vec<&Path> = collapsed.iter().map(|m| m.path.as_path()).collect();
        assert_eq!(
            paths,
            [
                Path::new("/"),
                Path::new("/mnt/Storage"),
                Path::new("/boot")
            ]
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
        assert_eq!(big.folders[0].name, "inner");
        assert!(big.folders[0].files >= 3 << 20 && big.folders[0].files < 4 << 20);
        assert_eq!(tree.files, 0);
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
