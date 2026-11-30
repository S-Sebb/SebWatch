//! Disk space by folder, for the Disk page: the disk filesystems mounted, and a scan of one of
//! them that adds up each folder's files as the space they take on disk, staying on that
//! filesystem.

use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A mounted disk filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub path: PathBuf,
    /// The drive's model ("Samsung SSD 980"), else the filesystem type ("ext4").
    pub label: String,
    pub used: u64,
    pub total: u64,
    /// The filesystem's id (`f_fsid`): another filesystem mounted at the same path has another.
    pub id: u64,
}

/// Filesystems smaller than this (an EFI partition, `/boot`) aren't worth a picture.
const SMALLEST: u64 = 1 << 30;

/// Disk filesystems in `/proc/self/mounts`: on a block device, not a loop device (snaps), each
/// device and btrfs subvolume once, at its first mount point (bind mounts share it).
pub fn mounts() -> Vec<Mount> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    parse_mounts(&text)
        .into_iter()
        .filter_map(|(device, path, fs_type)| {
            let Space { used, total, id } = space(&path)?;
            (total >= SMALLEST).then(|| Mount {
                label: model(&device).unwrap_or(fs_type),
                path,
                used,
                total,
                id,
            })
        })
        .collect()
}

/// (device, mount point, type) of each disk filesystem, each device and subvolume once.
fn parse_mounts(text: &str) -> Vec<(String, PathBuf, String)> {
    let mut seen = HashSet::new();
    text.lines()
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

/// A filesystem's used and total bytes, and its id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Space {
    pub used: u64,
    pub total: u64,
    /// `f_fsid`: from the filesystem's UUID, and on btrfs its subvolume too.
    pub id: u64,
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
    let block = st.f_frsize as u64;
    let total = st.f_blocks as u64 * block;
    Space {
        used: total - st.f_bfree as u64 * block,
        total,
        id: st.f_fsid as u64,
    }
}

/// A folder and the space everything in it takes. Its folders are the ones kept (at least
/// [`KEPT`]), biggest first; the rest of its size is its files and the folders left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    pub size: u64,
    pub folders: Vec<Folder>,
}

/// Folders smaller than this aren't kept as their own, only in their parent's size: a scan of a
/// whole system disk keeps a few thousand folders instead of half a million.
pub const KEPT: u64 = 1 << 20;

/// A scan's progress, read by the window while it runs, and its Cancel.
#[derive(Debug, Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub cancel: AtomicBool,
}

/// Every file and folder under `root` on `root`'s filesystem (mount points of other filesystems
/// are left out), as the space it takes on disk; a file with several hard links counts once.
/// Folders that can't be read count as empty. With it, the filesystem's space and id as read on
/// the scan's own handle at its end, whatever is mounted at `root` by then. None if cancelled,
/// or if `root` is a link.
///
/// The root and each folder are opened without following links, each from its parent's open
/// handle, and their filesystem checked on that handle: run as root, a folder swapped for a link
/// mid-scan can't lead the scan elsewhere.
pub fn scan(root: &Path, progress: &Progress) -> Option<(Folder, Space)> {
    let dir = open(root)?;
    let fd = dir.as_raw_fd();
    let device = stat(fd, None)?.st_dev;
    // Kept open past the walk, which takes over `dir`, for the space at the end.
    let held = dir.try_clone().ok()?;
    let mut linked = HashSet::new();
    let mut folder = walk(dir, device, &mut linked, progress)?;
    folder.name = root.display().to_string();
    Some((folder, space_of(held.as_raw_fd())?))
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

fn walk(
    dir: OwnedFd,
    device: u64,
    linked: &mut HashSet<u64>,
    progress: &Progress,
) -> Option<Folder> {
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
        if progress.cancel.load(Ordering::Relaxed) {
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
        if st.st_dev != device {
            continue;
        }
        if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            // SAFETY: `fd` is open and `name` a valid C string; a returned fd is ours.
            let sub = unsafe { libc::openat(fd, name.as_ptr(), flags) };
            if sub < 0 {
                continue;
            }
            let sub = unsafe { OwnedFd::from_raw_fd(sub) };
            // What was opened, not what was listed: it may have been swapped since.
            if stat(sub.as_raw_fd(), None).is_none_or(|s| s.st_dev != device) {
                continue;
            }
            let mut sub = walk(sub, device, linked, progress)?;
            folder.size += sub.size;
            if sub.size >= KEPT {
                sub.name = String::from_utf8_lossy(name.to_bytes()).into();
                folder.folders.push(sub);
            }
        } else if st.st_nlink < 2 || linked.insert(st.st_ino) {
            let size = st.st_blocks as u64 * 512;
            folder.size += size;
            progress.files.fetch_add(1, Ordering::Relaxed);
            progress.bytes.fetch_add(size, Ordering::Relaxed);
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
        assert_eq!(big.folders[0].name, "inner");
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
        let device = stat(open(root).unwrap().as_raw_fd(), None).unwrap().st_dev;
        // Not `/proc/self`: a link, which the root isn't opened through.
        let proc_dir = open(Path::new(&format!("/proc/{}", std::process::id()))).unwrap();
        assert_ne!(stat(proc_dir.as_raw_fd(), None).unwrap().st_dev, device);
        // Only the top level: walking all of `/` would take seconds.
        let mut linked = HashSet::new();
        let proc_dir = walk(proc_dir, device, &mut linked, &progress).unwrap();
        assert_eq!(
            proc_dir.size, 0,
            "nothing in /proc/<pid> is on /'s filesystem"
        );
        assert!(proc_dir.folders.is_empty());
    }
}
