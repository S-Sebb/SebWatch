//! Disk space by folder, for the Disk page: the disk filesystems mounted, and a scan of one of
//! them that adds up each folder's files as the space they take on disk, staying on that
//! filesystem.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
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
            let (used, total) = space(&path)?;
            (total >= SMALLEST).then(|| Mount {
                label: model(&device).unwrap_or(fs_type),
                path,
                used,
                total,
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

/// Used and total bytes of the filesystem holding `path`.
pub fn space(path: &Path) -> Option<(u64, u64)> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let block = st.f_frsize as u64;
    let total = st.f_blocks as u64 * block;
    Some((total - st.f_bfree as u64 * block, total))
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
/// Folders that can't be read count as empty. None if cancelled.
pub fn scan(root: &Path, progress: &Progress) -> Option<Folder> {
    let device = fs::symlink_metadata(root).ok()?.dev();
    let mut linked = HashSet::new();
    let mut folder = walk(root, device, &mut linked, progress)?;
    folder.name = root.display().to_string();
    Some(folder)
}

fn walk(dir: &Path, device: u64, linked: &mut HashSet<u64>, progress: &Progress) -> Option<Folder> {
    let mut folder = Folder {
        // `/` has no file name; `scan` names the top folder anyway.
        name: dir.file_name().unwrap_or_default().to_string_lossy().into(),
        ..Folder::default()
    };
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        // Per entry: a folder of a million files alone takes seconds.
        if progress.cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.dev() != device {
            continue;
        }
        if meta.is_dir() {
            let sub = walk(&entry.path(), device, linked, progress)?;
            folder.size += sub.size;
            if sub.size >= KEPT {
                folder.folders.push(sub);
            }
        } else if meta.nlink() < 2 || linked.insert(meta.ino()) {
            let size = meta.blocks() * 512;
            folder.size += size;
            progress.files.fetch_add(1, Ordering::Relaxed);
            progress.bytes.fetch_add(size, Ordering::Relaxed);
        }
    }
    // The folder's own entries take space too.
    if let Ok(meta) = fs::symlink_metadata(dir) {
        folder.size += meta.blocks() * 512;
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
        let tree = scan(root.path(), &progress).unwrap();
        let names: Vec<&str> = tree.folders.iter().map(|f| f.name.as_str()).collect();
        // "small" holds only a few KB, under KEPT; "big" counts its data once, not per link.
        assert_eq!(names, ["big"]);
        let big = &tree.folders[0];
        assert!(big.size >= 3 << 20 && big.size < 4 << 20, "{}", big.size);
        assert_eq!(big.folders[0].name, "inner");
        assert!(tree.size > big.size && tree.size < big.size + (1 << 20));
        assert_eq!(progress.files.load(Ordering::Relaxed), 2);

        progress.cancel.store(true, Ordering::Relaxed);
        assert_eq!(scan(root.path(), &progress), None);
    }

    /// Entries on another filesystem are skipped: walking `/proc/self` as if it were on `/`'s
    /// filesystem finds nothing to count.
    #[test]
    fn scan_stays_on_its_filesystem() {
        let root = Path::new("/");
        let progress = Progress::default();
        let device = fs::metadata(root).unwrap().dev();
        assert_ne!(fs::metadata("/proc").unwrap().dev(), device);
        // Only the top level: walking all of `/` would take seconds.
        let mut linked = HashSet::new();
        let proc_dir = walk(Path::new("/proc/self"), device, &mut linked, &progress).unwrap();
        assert_eq!(
            proc_dir.size, 0,
            "nothing in /proc/self is on /'s filesystem"
        );
        assert!(proc_dir.folders.is_empty());
    }
}
