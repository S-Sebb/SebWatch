//! Mounted Windows drives (`C:\`, `D:\`, `E:\`, …) and folder-tree disk scanning.
//!
//! Drive string parsing, drive-type filtering, labeling, extended-path handling, directory-buffer
//! parsing, hard-link deduplication, and tree folding are plain Rust built and tested on every OS;
//! the Win32 calls live in `native` under `#[cfg(windows)]`.

use std::collections::HashSet;

use crate::disk::{Folder, KEPT};

/// Win32 `GetDriveTypeW` return values (verified against `windows-sys` on Windows).
pub const DRIVE_UNKNOWN: u32 = 0;
pub const DRIVE_NO_ROOT_DIR: u32 = 1;
pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_CDROM: u32 = 5;
pub const DRIVE_RAMDISK: u32 = 6;

/// Win32 `FILE_ATTRIBUTE_*` bitflags (verified against `windows-sys` on Windows).
pub const ATTR_DIRECTORY: u32 = 0x0000_0010;
pub const ATTR_SPARSE_FILE: u32 = 0x0000_0200;
pub const ATTR_REPARSE_POINT: u32 = 0x0000_0400;
pub const ATTR_COMPRESSED: u32 = 0x0000_0800;
pub const ATTR_OFFLINE: u32 = 0x0000_1000;
pub const ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Byte offset of `FileName` inside `FILE_ID_BOTH_DIR_INFO` on 64-bit Windows.
const DIR_INFO_HEADER_SIZE: usize = 104;

/// Parses the double-NUL-terminated UTF-16 buffer filled by `GetLogicalDriveStringsW` into drive
/// root strings (`["C:\\", "D:\\", …]`).
pub fn parse_drive_strings(buf: &[u16]) -> Vec<String> {
    let mut drives = Vec::new();
    for slice in buf.split(|&c| c == 0) {
        if slice.is_empty() {
            break;
        }
        drives.push(String::from_utf16_lossy(slice));
    }
    drives
}

/// True for local fixed and removable drives; skips optical, network, RAM disks, and invalid roots.
pub fn is_included_drive_type(drive_type: u32) -> bool {
    matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE)
}

/// Formats a Windows drive's display label from its volume label and filesystem name.
pub fn drive_label(volume_name: &str, fs_name: &str) -> String {
    let vol = volume_name.trim();
    if !vol.is_empty() {
        return vol.to_string();
    }
    let fs = fs_name.trim();
    if !fs.is_empty() {
        return fs.to_string();
    }
    "Local Disk".to_string()
}

/// True for a Windows drive root (`C:\` or `\\?\C:\`).
pub fn is_drive_root(path: &str) -> bool {
    let s = path.strip_prefix(r"\\?\").unwrap_or(path);
    let b = s.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// Converts an absolute Windows path to an extended-length `\\?\` path so Win32 APIs handle paths
/// longer than `MAX_PATH` (260 chars), preserving trailing `\` only on volume/share roots.
pub fn to_extended_path(path: &str) -> String {
    let mut out = if path.starts_with(r"\\?\") {
        path.to_string()
    } else if let Some(unc) = path.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{path}")
    };
    while out.ends_with('\\') && !is_drive_root(&out) && !is_unc_share_root(&out) {
        out.pop();
    }
    out
}

/// True for a UNC share root like `\\?\UNC\server\share\`.
fn is_unc_share_root(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(r"\\?\UNC\") else {
        return false;
    };
    let rest = rest.strip_suffix('\\').unwrap_or(rest);
    let mut parts = rest.split('\\');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(server), Some(share), None) if !server.is_empty() && !share.is_empty()
    )
}

/// Joins a child entry name onto an extended-length directory path without duplicating `\`.
pub fn join_extended_path(dir: &str, name: &str) -> String {
    if dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!(r"{dir}\{name}")
    }
}

/// Joins a UTF-16 child name onto a UTF-16 extended-length directory path without duplicating `\`.
pub fn join_extended_wide(dir: &[u16], name: &[u16]) -> Vec<u16> {
    let sep = u16::from(b'\\');
    let needs_sep = dir.last().copied() != Some(sep);
    let mut out = Vec::with_capacity(dir.len() + usize::from(needs_sep) + name.len());
    out.extend_from_slice(dir);
    if needs_sep {
        out.push(sep);
    }
    out.extend_from_slice(name);
    out
}

/// Normalizes a 64-bit NTFS/Windows `FileId`: `0` and `-1` (`FILE_INVALID_FILE_ID`) mean the
/// filesystem did not provide a usable unique file identifier.
pub fn valid_file_id(file_id: i64) -> Option<u64> {
    (file_id != 0 && file_id != -1).then_some(file_id as u64)
}

/// True if this file should be counted (first time seeing a valid `file_id`, or no `file_id`
/// available). Hard links on the same NTFS volume share a `file_id` and count once.
pub fn should_count_file(seen: &mut HashSet<u64>, file_id: Option<u64>) -> bool {
    file_id.is_none_or(|id| seen.insert(id))
}

/// On-disk bytes for a regular (non-sparse, non-compressed) file from `FILE_ID_BOTH_DIR_INFO`:
/// prefers `AllocationSize` when positive (matching actual cluster allocation), falling back to
/// `EndOfFile` for small MFT-resident files or fallback `FindFirstFileExW` listings.
pub fn effective_file_size(allocation_size: i64, end_of_file: i64) -> u64 {
    let alloc = allocation_size.max(0) as u64;
    let eof = end_of_file.max(0) as u64;
    if alloc > 0 { alloc } else { eof }
}

/// How the scanner handles one directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Skip,
    Directory,
    File { query_compressed_size: bool },
}

/// Classifies a directory entry from its dot-name check and Win32 `FileAttributes`:
/// skips `.`, `..`, all reparse points (junctions, symlinks, volume mount points, app aliases,
/// cloud reparse points), and dehydrated cloud placeholders.
pub fn classify_entry_flags(is_dot: bool, attrs: u32) -> EntryKind {
    if is_dot || (attrs & ATTR_REPARSE_POINT != 0) {
        return EntryKind::Skip;
    }
    if attrs & ATTR_DIRECTORY != 0 {
        return EntryKind::Directory;
    }
    if attrs & (ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS) != 0 {
        return EntryKind::Skip;
    }
    EntryKind::File {
        query_compressed_size: attrs & (ATTR_SPARSE_FILE | ATTR_COMPRESSED) != 0,
    }
}

/// Convenience wrapper for [`classify_entry_flags`] when a UTF-8 entry name is in hand.
pub fn classify_entry(name: &str, attrs: u32) -> EntryKind {
    classify_entry_flags(matches!(name, "." | ".."), attrs)
}

/// One parsed entry borrowed directly from a `FILE_ID_BOTH_DIR_INFO` buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawDirEntry<'a> {
    pub name_bytes: &'a [u8],
    pub attrs: u32,
    pub end_of_file: i64,
    pub allocation_size: i64,
    pub file_id: i64,
}

/// True when `name_bytes` (little-endian UTF-16) is `"."` or `".."`.
pub fn raw_entry_is_dot(name_bytes: &[u8]) -> bool {
    name_bytes == [b'.', 0] || name_bytes == [b'.', 0, b'.', 0]
}

/// Decodes little-endian UTF-16 `name_bytes` into code units.
pub fn raw_entry_utf16(name_bytes: &[u8]) -> Vec<u16> {
    name_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect()
}

/// Zero-allocation iterator over a `FILE_ID_BOTH_DIR_INFO` buffer returned by
/// `GetFileInformationByHandleEx`.
pub struct DirInfoIter<'a> {
    buf: &'a [u8],
    offset: usize,
    done: bool,
}

/// Iterates every `FILE_ID_BOTH_DIR_INFO` record in `buf`, stopping at `NextEntryOffset == 0` or
/// any truncated/out-of-bounds record.
pub fn iter_dir_info_chunk(buf: &[u8]) -> DirInfoIter<'_> {
    DirInfoIter {
        buf,
        offset: 0,
        done: buf.len() < DIR_INFO_HEADER_SIZE,
    }
}

impl<'a> Iterator for DirInfoIter<'a> {
    type Item = RawDirEntry<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let header = self
            .buf
            .get(self.offset..self.offset + DIR_INFO_HEADER_SIZE)?;
        let u32_at = |o: usize| u32::from_le_bytes(header[o..o + 4].try_into().unwrap());
        let i64_at = |o: usize| i64::from_le_bytes(header[o..o + 8].try_into().unwrap());

        let next_offset = u32_at(0) as usize;
        let end_of_file = i64_at(40);
        let allocation_size = i64_at(48);
        let attrs = u32_at(56);
        let name_len = u32_at(60) as usize;
        let file_id = i64_at(96);

        if !name_len.is_multiple_of(2) {
            self.done = true;
            return None;
        }
        let name_start = self.offset + DIR_INFO_HEADER_SIZE;
        let name_end = name_start.checked_add(name_len)?;
        let name_bytes = self.buf.get(name_start..name_end)?;

        if next_offset == 0 {
            self.done = true;
        } else if let Some(next) = self.offset.checked_add(next_offset)
            && next <= self.buf.len()
        {
            self.offset = next;
        } else {
            self.done = true;
        }

        Some(RawDirEntry {
            name_bytes,
            attrs,
            end_of_file,
            allocation_size,
            file_id,
        })
    }
}

/// Folds a scanned child folder into `parent`, keeping children of at least [`KEPT`] bytes and
/// marking `small_folders` when smaller non-empty children are omitted.
pub fn fold_child(parent: &mut Folder, name: String, mut child: Folder) {
    parent.size += child.size;
    if child.size >= KEPT {
        child.name = name;
        parent.folders.push(child);
    } else if child.size > 0 {
        parent.small_folders = true;
    }
}

/// Sorts `folder.folders` largest-first and trims spare capacity.
pub fn finish_folder(folder: &mut Folder) {
    folder.folders.sort_by_key(|f| std::cmp::Reverse(f.size));
    folder.folders.shrink_to_fit();
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use std::collections::HashSet;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::Ordering;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_COMPRESSED,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, FileIdBothDirectoryInfo, FindClose,
        FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        GetCompressedFileSizeW, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandle,
        GetFileInformationByHandleEx, GetFullPathNameW, GetLogicalDriveStringsW,
        GetVolumeInformationW, GetVolumePathNameW, INVALID_FILE_SIZE, OPEN_EXISTING,
        WIN32_FIND_DATAW,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SetThreadErrorMode,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM as WIN_DRIVE_CDROM, DRIVE_FIXED as WIN_DRIVE_FIXED,
        DRIVE_NO_ROOT_DIR as WIN_DRIVE_NO_ROOT_DIR, DRIVE_RAMDISK as WIN_DRIVE_RAMDISK,
        DRIVE_REMOTE as WIN_DRIVE_REMOTE, DRIVE_REMOVABLE as WIN_DRIVE_REMOVABLE,
        DRIVE_UNKNOWN as WIN_DRIVE_UNKNOWN,
    };

    use super::{
        ATTR_COMPRESSED, ATTR_DIRECTORY, ATTR_OFFLINE, ATTR_RECALL_ON_DATA_ACCESS,
        ATTR_RECALL_ON_OPEN, ATTR_REPARSE_POINT, ATTR_SPARSE_FILE, DIR_INFO_HEADER_SIZE,
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_NO_ROOT_DIR, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
        DRIVE_UNKNOWN, EntryKind, classify_entry_flags, drive_label, effective_file_size,
        finish_folder, fold_child, is_drive_root, is_included_drive_type, iter_dir_info_chunk,
        join_extended_wide, parse_drive_strings, raw_entry_is_dot, raw_entry_utf16,
        should_count_file, to_extended_path, valid_file_id,
    };
    use crate::disk::{Folder, Mount, Progress, Space};

    // Statically verify our pure-Rust constants and struct offsets match `windows-sys`.
    const _: () = assert!(DRIVE_UNKNOWN == WIN_DRIVE_UNKNOWN);
    const _: () = assert!(DRIVE_NO_ROOT_DIR == WIN_DRIVE_NO_ROOT_DIR);
    const _: () = assert!(DRIVE_REMOVABLE == WIN_DRIVE_REMOVABLE);
    const _: () = assert!(DRIVE_FIXED == WIN_DRIVE_FIXED);
    const _: () = assert!(DRIVE_REMOTE == WIN_DRIVE_REMOTE);
    const _: () = assert!(DRIVE_CDROM == WIN_DRIVE_CDROM);
    const _: () = assert!(DRIVE_RAMDISK == WIN_DRIVE_RAMDISK);
    const _: () = assert!(ATTR_DIRECTORY == FILE_ATTRIBUTE_DIRECTORY);
    const _: () = assert!(ATTR_SPARSE_FILE == FILE_ATTRIBUTE_SPARSE_FILE);
    const _: () = assert!(ATTR_REPARSE_POINT == FILE_ATTRIBUTE_REPARSE_POINT);
    const _: () = assert!(ATTR_COMPRESSED == FILE_ATTRIBUTE_COMPRESSED);
    const _: () = assert!(ATTR_OFFLINE == FILE_ATTRIBUTE_OFFLINE);
    const _: () = assert!(ATTR_RECALL_ON_OPEN == FILE_ATTRIBUTE_RECALL_ON_OPEN);
    const _: () = assert!(ATTR_RECALL_ON_DATA_ACCESS == FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, NextEntryOffset) == 0);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, EndOfFile) == 40);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, AllocationSize) == 48);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileAttributes) == 56);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength) == 60);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileId) == 96);
    const _: () =
        assert!(std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName) == DIR_INFO_HEADER_SIZE);

    /// Suppresses Windows critical-error dialogs (e.g. empty card-reader slots) on this thread
    /// until dropped.
    struct ErrorModeGuard {
        prev: u32,
        set: bool,
    }

    impl ErrorModeGuard {
        fn suppress_critical() -> Self {
            let mut prev = 0u32;
            // SAFETY: valid writable pointer for previous thread error mode.
            let set = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut prev) } != 0;
            Self { prev, set }
        }
    }

    impl Drop for ErrorModeGuard {
        fn drop(&mut self) {
            if self.set {
                // SAFETY: restores the mode saved by `SetThreadErrorMode` on this thread.
                unsafe { SetThreadErrorMode(self.prev, null_mut()) };
            }
        }
    }

    /// An open Win32 handle; closed on drop.
    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: valid handle owned exclusively by this guard.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// An open `FindFirstFileExW` search handle; closed on drop.
    struct FindHandle(HANDLE);

    impl Drop for FindHandle {
        fn drop(&mut self) {
            // SAFETY: valid search handle owned exclusively by this guard.
            unsafe { FindClose(self.0) };
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn wide_with_nul(s: &[u16]) -> Vec<u16> {
        let mut out = Vec::with_capacity(s.len() + 1);
        out.extend_from_slice(s);
        out.push(0);
        out
    }

    fn path_to_wide_nul(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    fn utf16_nul_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// Reads `(used, total)` bytes for `path_nul` via `GetDiskFreeSpaceExW`.
    fn disk_free_space(path_nul: &[u16]) -> Option<(u64, u64)> {
        let mut total = 0u64;
        let mut total_free = 0u64;
        // SAFETY: `path_nul` is NUL-terminated; out pointers are valid writable `u64`s.
        let ok = unsafe {
            GetDiskFreeSpaceExW(path_nul.as_ptr(), null_mut(), &mut total, &mut total_free)
        };
        (ok != 0).then(|| (total.saturating_sub(total_free), total))
    }

    /// Reads `(volume_name, fs_name, serial)` for a volume root path (`C:\`).
    fn volume_info(root_nul: &[u16]) -> Option<(String, String, u32)> {
        let mut vol_name = [0u16; 261];
        let mut fs_name = [0u16; 261];
        let mut serial = 0u32;
        // SAFETY: `root_nul` is NUL-terminated; buffers have their stated lengths.
        let ok = unsafe {
            GetVolumeInformationW(
                root_nul.as_ptr(),
                vol_name.as_mut_ptr(),
                vol_name.len() as u32,
                &mut serial,
                null_mut(),
                null_mut(),
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            )
        };
        (ok != 0).then(|| {
            (
                utf16_nul_to_string(&vol_name),
                utf16_nul_to_string(&fs_name),
                serial,
            )
        })
    }

    /// Resolves the volume mount root (e.g. `C:\`) holding `path_nul`.
    fn volume_path_name(path_nul: &[u16]) -> Option<Vec<u16>> {
        let mut buf = vec![0u16; path_nul.len().max(261)];
        // SAFETY: `path_nul` is NUL-terminated; `buf` holds `buf.len()` `u16`s.
        let ok =
            unsafe { GetVolumePathNameW(path_nul.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        buf.truncate(len + 1);
        if buf.last().copied() != Some(0) {
            buf.push(0);
        }
        Some(buf)
    }

    /// Resolves `path` to an absolute path without following symlinks at the end.
    fn full_path(path: &Path) -> Option<String> {
        let wide = path_to_wide_nul(path);
        let mut buf = vec![0u16; 260];
        loop {
            // SAFETY: `wide` is NUL-terminated; `buf` holds `buf.len()` `u16`s.
            let n = unsafe {
                GetFullPathNameW(
                    wide.as_ptr(),
                    buf.len() as u32,
                    buf.as_mut_ptr(),
                    null_mut(),
                )
            } as usize;
            if n == 0 {
                return None;
            }
            if n >= buf.len() {
                buf.resize(n + 1, 0);
                continue;
            }
            return Some(String::from_utf16_lossy(&buf[..n]));
        }
    }

    /// Opens a directory for listing and attribute queries without following reparse points.
    fn open_dir(path_nul: &[u16]) -> Option<Handle> {
        // SAFETY: `path_nul` is NUL-terminated; returned handle is owned by `Handle`.
        let handle = unsafe {
            CreateFileW(
                path_nul.as_ptr(),
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Handle(handle))
    }

    fn file_info(handle: HANDLE) -> Option<BY_HANDLE_FILE_INFORMATION> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `handle` is open and `info` is a writable struct.
        let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
        (ok != 0).then_some(info)
    }

    /// Actual on-disk bytes for sparse or NTFS-compressed files.
    fn compressed_file_size(path_nul: &[u16]) -> Option<u64> {
        let mut high = 0u32;
        // SAFETY: `path_nul` is NUL-terminated and `high` is writable.
        let low = unsafe { GetCompressedFileSizeW(path_nul.as_ptr(), &mut high) };
        if low == INVALID_FILE_SIZE {
            // SAFETY: reads thread-local Win32 error set by `GetCompressedFileSizeW`.
            if unsafe { GetLastError() } != NO_ERROR {
                return None;
            }
        }
        Some((u64::from(high) << 32) | u64::from(low))
    }

    /// Mounted fixed and removable Windows drives (`C:\`, `D:\`, `E:\`, …) with live used/total
    /// space, volume label (or filesystem fallback), and volume serial number as `Mount::id`.
    pub fn mounts() -> Vec<Mount> {
        let _guard = ErrorModeGuard::suppress_critical();
        let mut buf = vec![0u16; 256];
        let len = loop {
            // SAFETY: `buf` holds `buf.len()` `u16`s.
            let n = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
            if n == 0 {
                return Vec::new();
            }
            if n >= buf.len() {
                buf.resize(n + 1, 0);
                continue;
            }
            break n;
        };
        let mut out = Vec::new();
        for drive in parse_drive_strings(&buf[..len]) {
            let wide = to_wide_nul(&drive);
            // SAFETY: `wide` is a NUL-terminated root path.
            let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if !is_included_drive_type(drive_type) {
                continue;
            }
            let Some((used, total)) = disk_free_space(&wide) else {
                continue;
            };
            if total == 0 {
                continue;
            }
            let (vol_name, fs_name, serial) = volume_info(&wide).unwrap_or_default();
            out.push(Mount {
                path: PathBuf::from(drive),
                label: drive_label(&vol_name, &fs_name),
                used,
                total,
                id: u64::from(serial),
            });
        }
        out
    }

    /// The volume's used/total space and serial number for `path` (drive root or subdirectory).
    pub fn space(path: &Path) -> Option<Space> {
        let _guard = ErrorModeGuard::suppress_critical();
        let wide = path_to_wide_nul(path);
        let (used, total) = disk_free_space(&wide)?;
        let vol_root = volume_path_name(&wide).unwrap_or(wide);
        let (_, _, serial) = volume_info(&vol_root).unwrap_or_default();
        Some(Space {
            used,
            total,
            id: u64::from(serial),
        })
    }

    struct WalkContext<'a> {
        root_vol_serial: u32,
        /// 64-bit NTFS `FileId`s already counted, so hard links count once.
        seen_files: HashSet<u64>,
        /// Visited directory `FileId`s on `root_vol_serial`, guarding against loops.
        visited_dirs: HashSet<u64>,
        /// Reusable 8-byte-aligned 64 KiB buffer for `GetFileInformationByHandleEx`.
        buf: Vec<u64>,
        progress: &'a Progress,
    }

    /// Every file and folder under `root` on `root`'s volume, skipping reparse points (symlinks,
    /// directory junctions, volume mount points) and cloud placeholders, counting hard-linked
    /// files once, and folding subfolders smaller than [`crate::disk::KEPT`].
    pub fn scan(root: &Path, progress: &Progress) -> Option<(Folder, Space)> {
        if progress.cancel.load(Ordering::Relaxed) {
            return None;
        }
        let _guard = ErrorModeGuard::suppress_critical();
        let full = full_path(root)?;
        let extended = to_extended_path(&full);
        let is_root = is_drive_root(&extended);
        let extended_wide: Vec<u16> = extended.encode_utf16().collect();
        let root_handle = open_dir(&wide_with_nul(&extended_wide))?;
        let root_info = file_info(root_handle.0)?;
        if root_info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return None;
        }
        if !is_root && (root_info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0) {
            return None;
        }
        let root_file_id =
            (u64::from(root_info.nFileIndexHigh) << 32) | u64::from(root_info.nFileIndexLow);
        let mut visited_dirs = HashSet::new();
        if let Some(id) = valid_file_id(root_file_id as i64) {
            visited_dirs.insert(id);
        }
        let mut ctx = WalkContext {
            root_vol_serial: root_info.dwVolumeSerialNumber,
            seen_files: HashSet::new(),
            visited_dirs,
            buf: vec![0u64; 8192],
            progress,
        };
        let mut folder = walk_dir(&extended_wide, root_handle, &mut ctx)?;
        folder.name = root.display().to_string();
        Some((folder, space(root)?))
    }

    /// Lists `handle` via `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` (zero per-file
    /// opens, with 64-bit `FileId` for hard-link deduplication), falling back to
    /// `FindFirstFileExW` on filesystems that don't support `FileIdBothDirectoryInfo`.
    fn walk_dir(dir_path: &[u16], handle: Handle, ctx: &mut WalkContext<'_>) -> Option<Folder> {
        let mut folder = Folder::default();
        let mut subdirs: Vec<Vec<u16>> = Vec::new();
        let listed_via_ex = list_dir_ex(dir_path, handle.0, &mut folder, &mut subdirs, ctx)?;
        // Drop the directory handle before recursing so only one handle is open at a time.
        drop(handle);
        if !listed_via_ex {
            list_dir_find_fallback(dir_path, &mut folder, &mut subdirs, ctx)?;
        }

        for name in subdirs {
            if ctx.progress.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let child_wide = join_extended_wide(dir_path, &name);
            let Some(child_handle) = open_dir(&wide_with_nul(&child_wide)) else {
                continue;
            };
            let Some(child_info) = file_info(child_handle.0) else {
                continue;
            };
            if child_info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
                || child_info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
                || child_info.dwVolumeSerialNumber != ctx.root_vol_serial
            {
                continue;
            }
            let child_id =
                (u64::from(child_info.nFileIndexHigh) << 32) | u64::from(child_info.nFileIndexLow);
            if let Some(id) = valid_file_id(child_id as i64)
                && !ctx.visited_dirs.insert(id)
            {
                continue;
            }
            let sub = walk_dir(&child_wide, child_handle, ctx)?;
            fold_child(&mut folder, String::from_utf16_lossy(&name), sub);
        }

        finish_folder(&mut folder);
        Some(folder)
    }

    /// Returns `Some(true)` if `FileIdBothDirectoryInfo` succeeded, `Some(false)` if unsupported
    /// (caller should fall back to `FindFirstFileExW`), or `None` if cancelled.
    fn list_dir_ex(
        dir_path: &[u16],
        handle: HANDLE,
        folder: &mut Folder,
        subdirs: &mut Vec<Vec<u16>>,
        ctx: &mut WalkContext<'_>,
    ) -> Option<bool> {
        let mut got_chunk = false;
        loop {
            if ctx.progress.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let byte_len = (ctx.buf.len() * size_of::<u64>()) as u32;
            // SAFETY: `handle` is an open directory; `ctx.buf` is 8-byte aligned and `byte_len`
            // bytes long.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    handle,
                    FileIdBothDirectoryInfo,
                    ctx.buf.as_mut_ptr().cast(),
                    byte_len,
                )
            };
            if ok == 0 {
                // SAFETY: reads thread-local Win32 error set by `GetFileInformationByHandleEx`.
                let err = unsafe { GetLastError() };
                if err == ERROR_NO_MORE_FILES {
                    return Some(true);
                }
                return Some(got_chunk);
            }
            got_chunk = true;
            // SAFETY: `ctx.buf` is initialized `u64` words; reinterpreting as bytes is sound.
            let bytes = unsafe {
                std::slice::from_raw_parts(ctx.buf.as_ptr().cast::<u8>(), byte_len as usize)
            };
            for entry in iter_dir_info_chunk(bytes) {
                if ctx.progress.cancel.load(Ordering::Relaxed) {
                    return None;
                }
                match classify_entry_flags(raw_entry_is_dot(entry.name_bytes), entry.attrs) {
                    EntryKind::Skip => {}
                    EntryKind::Directory => subdirs.push(raw_entry_utf16(entry.name_bytes)),
                    EntryKind::File {
                        query_compressed_size,
                    } => {
                        if !should_count_file(&mut ctx.seen_files, valid_file_id(entry.file_id)) {
                            continue;
                        }
                        let size = if query_compressed_size {
                            let child =
                                join_extended_wide(dir_path, &raw_entry_utf16(entry.name_bytes));
                            compressed_file_size(&wide_with_nul(&child)).unwrap_or_else(|| {
                                effective_file_size(entry.allocation_size, entry.end_of_file)
                            })
                        } else {
                            effective_file_size(entry.allocation_size, entry.end_of_file)
                        };
                        folder.size += size;
                        folder.files += size;
                        ctx.progress.files.fetch_add(1, Ordering::Relaxed);
                        ctx.progress.bytes.fetch_add(size, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// Fallback directory listing using `FindFirstFileExW` (`FindExInfoBasic` +
    /// `FIND_FIRST_EX_LARGE_FETCH`) for filesystems without `FileIdBothDirectoryInfo`.
    fn list_dir_find_fallback(
        dir_path: &[u16],
        folder: &mut Folder,
        subdirs: &mut Vec<Vec<u16>>,
        ctx: &mut WalkContext<'_>,
    ) -> Option<()> {
        let pattern = wide_with_nul(&join_extended_wide(dir_path, &[u16::from(b'*')]));
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `pattern` is NUL-terminated and `data` is a writable `WIN32_FIND_DATAW`.
        let handle = unsafe {
            FindFirstFileExW(
                pattern.as_ptr(),
                FindExInfoBasic,
                (&raw mut data).cast(),
                FindExSearchNameMatch,
                null(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Some(());
        }
        let handle = FindHandle(handle);
        loop {
            if ctx.progress.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let len = data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(data.cFileName.len());
            let name = &data.cFileName[..len];
            let is_dot = name == [u16::from(b'.')] || name == [u16::from(b'.'), u16::from(b'.')];
            match classify_entry_flags(is_dot, data.dwFileAttributes) {
                EntryKind::Skip => {}
                EntryKind::Directory => subdirs.push(name.to_vec()),
                EntryKind::File {
                    query_compressed_size,
                } => {
                    let eof = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
                    let size = if query_compressed_size {
                        let child = join_extended_wide(dir_path, name);
                        compressed_file_size(&wide_with_nul(&child)).unwrap_or(eof)
                    } else {
                        eof
                    };
                    folder.size += size;
                    folder.files += size;
                    ctx.progress.files.fetch_add(1, Ordering::Relaxed);
                    ctx.progress.bytes.fetch_add(size, Ordering::Relaxed);
                }
            }
            // SAFETY: `handle.0` is an open search handle and `data` is writable.
            if unsafe { FindNextFileW(handle.0, &mut data) } == 0 {
                break;
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_logical_drive_strings() {
        let mut buf: Vec<u16> = Vec::new();
        for s in [r"C:\", r"D:\", r"E:\"] {
            buf.extend(s.encode_utf16());
            buf.push(0);
        }
        buf.push(0);
        assert_eq!(parse_drive_strings(&buf), [r"C:\", r"D:\", r"E:\"]);
        // Also stops at the first double-NUL if trailing garbage sits in the buffer.
        buf.extend(r"Z:\".encode_utf16());
        buf.push(0);
        assert_eq!(parse_drive_strings(&buf), [r"C:\", r"D:\", r"E:\"]);
        assert!(parse_drive_strings(&[0]).is_empty());
        assert!(parse_drive_strings(&[]).is_empty());
    }

    #[test]
    fn filters_included_drive_types() {
        assert!(is_included_drive_type(DRIVE_FIXED));
        assert!(is_included_drive_type(DRIVE_REMOVABLE));
        assert!(!is_included_drive_type(DRIVE_UNKNOWN));
        assert!(!is_included_drive_type(DRIVE_NO_ROOT_DIR));
        assert!(!is_included_drive_type(DRIVE_REMOTE));
        assert!(!is_included_drive_type(DRIVE_CDROM));
        assert!(!is_included_drive_type(DRIVE_RAMDISK));
    }

    #[test]
    fn formats_drive_labels_with_fallbacks() {
        assert_eq!(drive_label("Windows", "NTFS"), "Windows");
        assert_eq!(drive_label(" Games ", "NTFS"), "Games");
        assert_eq!(drive_label("", "NTFS"), "NTFS");
        assert_eq!(drive_label("   ", "exFAT"), "exFAT");
        assert_eq!(drive_label("", ""), "Local Disk");
    }

    #[test]
    fn normalizes_and_joins_extended_paths() {
        assert!(is_drive_root(r"C:\"));
        assert!(is_drive_root(r"\\?\D:\"));
        assert!(!is_drive_root(r"C:\Users"));
        assert!(!is_drive_root(r"\\?\C:\Users"));

        assert_eq!(to_extended_path(r"C:\"), r"\\?\C:\");
        assert_eq!(to_extended_path(r"C:\Users\"), r"\\?\C:\Users");
        assert_eq!(to_extended_path(r"C:\Users\tony"), r"\\?\C:\Users\tony");
        assert_eq!(to_extended_path(r"\\?\C:\"), r"\\?\C:\");
        assert_eq!(to_extended_path(r"\\?\C:\Users\"), r"\\?\C:\Users");
        assert_eq!(
            to_extended_path(r"\\server\share\"),
            r"\\?\UNC\server\share\"
        );
        assert_eq!(
            to_extended_path(r"\\server\share\dir\"),
            r"\\?\UNC\server\share\dir"
        );

        assert_eq!(join_extended_path(r"\\?\C:\", "Users"), r"\\?\C:\Users");
        assert_eq!(
            join_extended_path(r"\\?\C:\Users", "tony"),
            r"\\?\C:\Users\tony"
        );

        let dir: Vec<u16> = r"\\?\C:\".encode_utf16().collect();
        let name: Vec<u16> = "Users".encode_utf16().collect();
        assert_eq!(
            String::from_utf16_lossy(&join_extended_wide(&dir, &name)),
            r"\\?\C:\Users"
        );
        let dir2: Vec<u16> = r"\\?\C:\Users".encode_utf16().collect();
        let name2: Vec<u16> = "tony".encode_utf16().collect();
        assert_eq!(
            String::from_utf16_lossy(&join_extended_wide(&dir2, &name2)),
            r"\\?\C:\Users\tony"
        );
    }

    #[test]
    fn classifies_directories_files_reparse_points_and_cloud_placeholders() {
        assert_eq!(classify_entry(".", ATTR_DIRECTORY), EntryKind::Skip);
        assert_eq!(classify_entry("..", ATTR_DIRECTORY), EntryKind::Skip);
        // Directory junctions / symlinks / mount points are skipped.
        assert_eq!(
            classify_entry(
                "Documents and Settings",
                ATTR_DIRECTORY | ATTR_REPARSE_POINT
            ),
            EntryKind::Skip
        );
        // File symlinks / app execution aliases / cloud reparse points are skipped.
        assert_eq!(
            classify_entry("python.exe", ATTR_REPARSE_POINT),
            EntryKind::Skip
        );
        // Dehydrated cloud files are skipped so we never trigger downloads or count phantom size.
        assert_eq!(
            classify_entry("cloud.zip", ATTR_RECALL_ON_DATA_ACCESS),
            EntryKind::Skip
        );
        assert_eq!(classify_entry("offline.bin", ATTR_OFFLINE), EntryKind::Skip);
        assert_eq!(
            classify_entry("recall.bin", ATTR_RECALL_ON_OPEN),
            EntryKind::Skip
        );
        // Real directories and regular/sparse/compressed files.
        assert_eq!(
            classify_entry("Users", ATTR_DIRECTORY),
            EntryKind::Directory
        );
        assert_eq!(
            classify_entry("data.bin", 0),
            EntryKind::File {
                query_compressed_size: false
            }
        );
        assert_eq!(
            classify_entry("ext4.vhdx", ATTR_SPARSE_FILE),
            EntryKind::File {
                query_compressed_size: true
            }
        );
        assert_eq!(
            classify_entry("archive.log", ATTR_COMPRESSED),
            EntryKind::File {
                query_compressed_size: true
            }
        );
    }

    #[test]
    fn deduplicates_hard_links_by_valid_file_id_and_computes_effective_size() {
        assert_eq!(valid_file_id(0), None);
        assert_eq!(valid_file_id(-1), None);
        assert_eq!(valid_file_id(42), Some(42));

        let mut seen = HashSet::new();
        assert!(should_count_file(&mut seen, valid_file_id(100)));
        assert!(!should_count_file(&mut seen, valid_file_id(100)));
        assert!(should_count_file(&mut seen, valid_file_id(101)));
        // Missing/invalid file IDs always count without colliding.
        assert!(should_count_file(&mut seen, valid_file_id(0)));
        assert!(should_count_file(&mut seen, valid_file_id(0)));

        assert_eq!(effective_file_size(4096, 1200), 4096);
        assert_eq!(effective_file_size(0, 200), 200);
        assert_eq!(effective_file_size(0, 0), 0);
        assert_eq!(effective_file_size(-1, 512), 512);
    }

    #[test]
    fn parses_file_id_both_dir_info_chunks() {
        let make_record = |name: &str,
                           eof: i64,
                           alloc: i64,
                           attrs: u32,
                           file_id: i64,
                           has_next: bool|
         -> Vec<u8> {
            let name_u16: Vec<u16> = name.encode_utf16().collect();
            let name_bytes: Vec<u8> = name_u16.iter().flat_map(|u| u.to_le_bytes()).collect();
            let total = (DIR_INFO_HEADER_SIZE + name_bytes.len()).next_multiple_of(8);
            let mut rec = vec![0u8; total];
            if has_next {
                rec[0..4].copy_from_slice(&(total as u32).to_le_bytes());
            }
            rec[40..48].copy_from_slice(&eof.to_le_bytes());
            rec[48..56].copy_from_slice(&alloc.to_le_bytes());
            rec[56..60].copy_from_slice(&attrs.to_le_bytes());
            rec[60..64].copy_from_slice(&(name_bytes.len() as u32).to_le_bytes());
            rec[96..104].copy_from_slice(&file_id.to_le_bytes());
            rec[DIR_INFO_HEADER_SIZE..DIR_INFO_HEADER_SIZE + name_bytes.len()]
                .copy_from_slice(&name_bytes);
            rec
        };

        let mut buf = Vec::new();
        buf.extend(make_record(".", 0, 0, ATTR_DIRECTORY, 5, true));
        buf.extend(make_record("Program Files", 0, 0, ATTR_DIRECTORY, 99, true));
        buf.extend(make_record("pagefile.sys", 8 << 30, 8 << 30, 0, 777, false));

        let entries: Vec<(String, bool, u32, i64, i64, i64)> = iter_dir_info_chunk(&buf)
            .map(|e| {
                (
                    String::from_utf16_lossy(&raw_entry_utf16(e.name_bytes)),
                    raw_entry_is_dot(e.name_bytes),
                    e.attrs,
                    e.end_of_file,
                    e.allocation_size,
                    e.file_id,
                )
            })
            .collect();
        assert_eq!(
            entries,
            [
                (".".into(), true, ATTR_DIRECTORY, 0, 0, 5),
                ("Program Files".into(), false, ATTR_DIRECTORY, 0, 0, 99),
                ("pagefile.sys".into(), false, 0, 8 << 30, 8 << 30, 777),
            ]
        );
    }

    #[test]
    fn folds_subfolders_using_kept_threshold() {
        let mut parent = Folder::default();
        fold_child(
            &mut parent,
            "tiny".into(),
            Folder {
                size: KEPT - 1,
                files: KEPT - 1,
                ..Default::default()
            },
        );
        fold_child(
            &mut parent,
            "small_kept".into(),
            Folder {
                size: KEPT,
                files: KEPT,
                ..Default::default()
            },
        );
        fold_child(
            &mut parent,
            "big".into(),
            Folder {
                size: 5 * KEPT,
                files: 5 * KEPT,
                ..Default::default()
            },
        );
        finish_folder(&mut parent);

        assert!(parent.small_folders);
        assert_eq!(parent.size, 7 * KEPT - 1);
        let names: Vec<&str> = parent.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["big", "small_kept"]);
    }

    #[cfg(windows)]
    #[test]
    fn scan_adds_up_folders_counts_hard_links_once_and_keeps_big_folders() {
        use crate::disk::Progress;
        use std::sync::atomic::Ordering;

        let root = tempfile::tempdir().unwrap();
        let big = root.path().join("big").join("inner");
        std::fs::create_dir_all(&big).unwrap();
        std::fs::create_dir(root.path().join("small")).unwrap();
        std::fs::write(big.join("data"), vec![1u8; 3 << 20]).unwrap();
        std::fs::write(root.path().join("small").join("note"), "hi").unwrap();
        std::fs::hard_link(big.join("data"), big.join("link")).unwrap();

        let progress = Progress::default();
        let (tree, sp) = scan(root.path(), &progress).unwrap();
        assert_eq!(sp.id, space(root.path()).unwrap().id);
        let names: Vec<&str> = tree.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["big"]);
        let big_folder = &tree.folders[0];
        assert!(
            big_folder.size >= 3 << 20 && big_folder.size < 4 << 20,
            "{}",
            big_folder.size
        );
        assert_eq!(big_folder.files, 0);
        assert!(!big_folder.small_folders);
        assert_eq!(big_folder.folders[0].name, "inner");
        assert!(big_folder.folders[0].files >= 3 << 20 && big_folder.folders[0].files < 4 << 20);
        assert!(tree.small_folders);
        assert_eq!(progress.files.load(Ordering::Relaxed), 2);

        progress.cancel.store(true, Ordering::Relaxed);
        assert_eq!(scan(root.path(), &progress), None);
    }
}
