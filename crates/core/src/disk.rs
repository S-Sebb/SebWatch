//! Disk space by folder, for the Disk page: the disk filesystems mounted, and a scan of one of
//! them that adds up each folder's files as the space they take on disk, staying on that
//! filesystem. The readers are the platform's ([`crate::host::Host::mounts`] and
//! [`crate::host::Host::scan`]).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};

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

/// A filesystem's used and total bytes, and its id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Space {
    pub used: u64,
    pub total: u64,
    /// `f_fsid`: from the filesystem's UUID, and on btrfs its subvolume too.
    pub id: u64,
}

/// A folder and the space everything in it takes. Its folders are the ones kept (at least
/// [`KEPT`]), biggest first; `files` is the space taken by files directly inside it (not in
/// subfolders), `small_folders` records whether any subfolder smaller than [`KEPT`] contributed
/// space without being kept in `folders`, and the rest of `size` is directory metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    pub size: u64,
    pub files: u64,
    pub small_folders: bool,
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
