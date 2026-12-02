//! Memory on Windows: each app's RAM in use is its processes' private working sets; Compressed
//! memory is the `Memory Compression` process's working set (the compression store in RAM);
//! File cache is the standby list; Free is the free and zeroed lists; what is left of the RAM
//! Windows manages is Kernel, drivers and unattributed, so the parts sum to it. Windows doesn't
//! say how much of an app is in the page file or the cache, so apps have no swap or file cache.

use std::collections::HashMap;
use std::io;

use super::ntprocess::NtProcess;
use crate::accounting::fit_to_total;
use crate::model::{AppMemory, GroupKey, MemorySnapshot};

/// The system-wide figures, in bytes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct System {
    /// RAM Windows manages (`PhysicalTotal`).
    pub total: u64,
    /// Free, standby and zeroed pages (`PhysicalAvailable`).
    pub available: u64,
    /// The free and zeroed lists.
    pub free: u64,
    /// The standby list: file pages and pages of closed programs kept in case they are needed
    /// again, freed on demand.
    pub standby: u64,
    /// Changed pages waiting to be written to their file or the page file.
    pub modified: u64,
    pub nonpaged_pool: u64,
    /// The paged pool's part in RAM.
    pub paged_pool: u64,
}

/// System's PID.
const SYSTEM: u32 = 4;

/// The compression store's RAM: the working set of `Memory Compression`, System's child.
pub fn compressed(table: &[NtProcess]) -> u64 {
    table
        .iter()
        .filter(|p| p.parent == SYSTEM && p.name == "Memory Compression")
        .map(|p| p.working_set)
        .sum()
}

/// Memory by app: each group of `groups` is one app, named by its key.
pub fn snapshot(
    table: &[NtProcess],
    groups: &HashMap<u32, GroupKey>,
    system: &System,
) -> MemorySnapshot {
    let mut by_group: HashMap<&GroupKey, u64> = HashMap::new();
    for p in table {
        // The kernel's own processes have no group: they are in the remainder.
        if let Some(group) = groups.get(&p.pid) {
            *by_group.entry(group).or_default() += p.private_working_set;
        }
    }
    let compressed = compressed(table);
    let mut apps: Vec<AppMemory> = by_group
        .into_iter()
        .map(|(group, ram)| AppMemory {
            name: group.as_os_str().to_string_lossy().into_owned(),
            ram,
            file_cache: 0,
            swap: 0,
            groups: vec![group.clone()],
            exited: Vec::new(),
        })
        .collect();
    apps.sort_by(|a, b| b.ram.cmp(&a.ram).then_with(|| a.name.cmp(&b.name)));
    let apps_ram: u64 = apps.iter().map(|a| a.ram).sum();
    // The lists and the working sets are read moments apart and can claim more than there is.
    let (free, standby, kernel_and_drivers) = fit_to_total(
        system.total,
        system.free,
        system.standby,
        compressed + apps_ram,
    );
    MemorySnapshot {
        total: system.total,
        apps,
        free,
        zswap_pool: compressed,
        kernel_and_drivers,
        system_caches: standby,
        kernel_caches: 0,
        available: system.available,
        kernel_parts: vec![
            ("Nonpaged pool", system.nonpaged_pool),
            ("Paged pool", system.paged_pool),
            ("Modified pages", system.modified),
        ],
    }
}

/// `SystemPageFileInformation`.
pub const PAGE_FILE_INFORMATION: i32 = 18;

/// The English object name in `Perflib\009`.
const MEMORY_OBJECT: &str = "Memory";

/// The seven English counter names under [`MEMORY_OBJECT`], in the order [`system_from_counts`]
/// expects them.
const COUNTER_NAMES: [&str; 7] = [
    "Free & Zero Page List Bytes",
    "Standby Cache Reserve Bytes",
    "Standby Cache Normal Priority Bytes",
    "Standby Cache Core Bytes",
    "Modified Page List Bytes",
    "Pool Nonpaged Bytes",
    "Pool Paged Resident Bytes",
];

// Byte sizes and field masks from `winperf.h` (identical on x86, x64 and arm64; verified against
// `windows-sys` by `perf_struct_offsets_match_windows_sys` on Windows).
const PERF_DATA_BLOCK_SIZE: usize = 88;
const PERF_OBJECT_TYPE_SIZE: usize = 64;
const PERF_COUNTER_DEF_SIZE: usize = 40;
const PERF_COUNTER_BLOCK_SIZE: usize = 4;
const PERF_NO_INSTANCES_VAL: i32 = -1;
const PERF_SIZE_MASK: u32 = 0x300;
const PERF_SIZE_DWORD_BITS: u32 = 0x000;
const PERF_SIZE_LARGE_BITS: u32 = 0x100;

/// Numeric title indices for the `"Memory"` object and its seven counters, resolved once from
/// `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Perflib\009` (`Counter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryIndices {
    pub object: u32,
    pub counters: [u32; 7],
}

/// Parses the `REG_MULTI_SZ` UTF-16 `Counter` table from `Perflib\009` (`<index>\0<name>\0...`)
/// and resolves the `"Memory"` object and its seven page-list/pool counter indices.
pub fn parse_perflib_indices(words: &[u16]) -> io::Result<MemoryIndices> {
    let mut object = None;
    let mut counters = [None; 7];
    let mut parts = words.split(|&w| w == 0).take_while(|s| !s.is_empty());
    while let (Some(idx_w), Some(name_w)) = (parts.next(), parts.next()) {
        let Some(idx) = parse_u32_utf16(idx_w) else {
            continue;
        };
        if object.is_none() && eq_utf16_ignore_ascii_case(name_w, MEMORY_OBJECT) {
            object = Some(idx);
        }
        for (slot, want) in counters.iter_mut().zip(COUNTER_NAMES) {
            if slot.is_none() && eq_utf16_ignore_ascii_case(name_w, want) {
                *slot = Some(idx);
            }
        }
    }
    let object = object.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("Perflib\\009 missing object {MEMORY_OBJECT:?}"),
        )
    })?;
    let mut resolved = [0u32; 7];
    for (i, slot) in counters.into_iter().enumerate() {
        resolved[i] = slot.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Perflib\\009 missing counter {:?}", COUNTER_NAMES[i]),
            )
        })?;
    }
    Ok(MemoryIndices {
        object,
        counters: resolved,
    })
}

fn parse_u32_utf16(words: &[u16]) -> Option<u32> {
    if words.is_empty() {
        return None;
    }
    let mut n = 0u32;
    for &w in words {
        let d = w.checked_sub(u16::from(b'0'))?;
        if d > 9 {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(u32::from(d))?;
    }
    Some(n)
}

fn eq_utf16_ignore_ascii_case(words: &[u16], ascii: &str) -> bool {
    words.len() == ascii.len()
        && words
            .iter()
            .zip(ascii.bytes())
            .all(|(&w, b)| u8::try_from(w).is_ok_and(|c| c.eq_ignore_ascii_case(&b)))
}

/// Parses a `PERF_DATA_BLOCK` returned by `RegQueryValueExW(HKEY_PERFORMANCE_DATA, ...)` for the
/// singleton `"Memory"` object and extracts the seven counter values in [`COUNTER_NAMES`] order.
pub fn parse_perf_memory(buf: &[u8], indices: &MemoryIndices) -> io::Result<[u64; 7]> {
    let bad = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg);
    if buf.len() < PERF_DATA_BLOCK_SIZE {
        return Err(bad("PERF_DATA_BLOCK truncated"));
    }
    if &buf[0..8] != b"P\0E\0R\0F\0" {
        return Err(bad("PERF_DATA_BLOCK bad signature"));
    }
    if u32_le(buf, 8)? != 1 {
        return Err(bad("PERF_DATA_BLOCK not little-endian"));
    }
    let total_len = u32_le(buf, 20)? as usize;
    let header_len = u32_le(buf, 24)? as usize;
    let num_objects = u32_le(buf, 28)?;
    if total_len > buf.len() || header_len < PERF_DATA_BLOCK_SIZE || header_len > total_len {
        return Err(bad("PERF_DATA_BLOCK invalid lengths"));
    }
    let data = &buf[..total_len];

    let mut obj_off = header_len;
    for _ in 0..num_objects {
        if obj_off
            .checked_add(PERF_OBJECT_TYPE_SIZE)
            .is_none_or(|e| e > total_len)
        {
            return Err(bad("PERF_OBJECT_TYPE truncated"));
        }
        let obj_total_len = u32_le(data, obj_off)? as usize;
        let def_len = u32_le(data, obj_off + 4)? as usize;
        let obj_hdr_len = u32_le(data, obj_off + 8)? as usize;
        let obj_title_idx = u32_le(data, obj_off + 12)?;
        let num_counters = u32_le(data, obj_off + 32)?;
        let num_instances = i32_le(data, obj_off + 40)?;

        let obj_end = if obj_total_len == 0 {
            total_len
        } else {
            let end = obj_off
                .checked_add(obj_total_len)
                .ok_or_else(|| bad("PERF_OBJECT_TYPE length overflow"))?;
            if end > total_len {
                return Err(bad("PERF_OBJECT_TYPE past buffer"));
            }
            end
        };
        if obj_hdr_len < PERF_OBJECT_TYPE_SIZE || def_len < obj_hdr_len {
            return Err(bad("PERF_OBJECT_TYPE invalid header lengths"));
        }
        let defs_end = obj_off
            .checked_add(def_len)
            .ok_or_else(|| bad("PERF_OBJECT_TYPE definition length overflow"))?;
        if defs_end > obj_end {
            return Err(bad("PERF_OBJECT_TYPE definitions past object"));
        }

        if obj_title_idx != indices.object {
            if obj_total_len == 0 {
                break;
            }
            obj_off = obj_end;
            continue;
        }

        // The Memory object is singleton (`PERF_NO_INSTANCES == -1`): its counter block sits
        // directly after the counter definitions without instance headers.
        if num_instances != PERF_NO_INSTANCES_VAL {
            return Err(bad("Memory PERF_OBJECT_TYPE unexpected NumInstances"));
        }
        if defs_end
            .checked_add(PERF_COUNTER_BLOCK_SIZE)
            .is_none_or(|e| e > obj_end)
        {
            return Err(bad("PERF_COUNTER_BLOCK truncated"));
        }
        let cb_len = u32_le(data, defs_end)? as usize;
        if cb_len < PERF_COUNTER_BLOCK_SIZE {
            return Err(bad("PERF_COUNTER_BLOCK too small"));
        }
        let cb_end = defs_end
            .checked_add(cb_len)
            .ok_or_else(|| bad("PERF_COUNTER_BLOCK length overflow"))?;
        if cb_end > obj_end {
            return Err(bad("PERF_COUNTER_BLOCK past object"));
        }
        let cb = &data[defs_end..cb_end];

        let mut values = [None; 7];
        let mut def_off = obj_off + obj_hdr_len;
        for _ in 0..num_counters {
            if def_off
                .checked_add(PERF_COUNTER_DEF_SIZE)
                .is_none_or(|e| e > defs_end)
            {
                return Err(bad("PERF_COUNTER_DEFINITION truncated"));
            }
            let byte_len = u32_le(data, def_off)? as usize;
            if byte_len < PERF_COUNTER_DEF_SIZE {
                return Err(bad("PERF_COUNTER_DEFINITION too small"));
            }
            let next_def = def_off
                .checked_add(byte_len)
                .ok_or_else(|| bad("PERF_COUNTER_DEFINITION length overflow"))?;
            if next_def > defs_end {
                return Err(bad("PERF_COUNTER_DEFINITION past definitions"));
            }

            let title_idx = u32_le(data, def_off + 4)?;
            let counter_type = u32_le(data, def_off + 28)?;
            let counter_size = u32_le(data, def_off + 32)? as usize;
            let counter_offset = u32_le(data, def_off + 36)? as usize;

            for (slot, &want) in values.iter_mut().zip(&indices.counters) {
                if title_idx == want && slot.is_none() {
                    let val = read_counter_value(cb, counter_type, counter_size, counter_offset)?;
                    *slot = Some(val);
                }
            }
            def_off = next_def;
        }

        let mut out = [0u64; 7];
        for (i, slot) in values.into_iter().enumerate() {
            out[i] = slot.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("PERF_DATA_BLOCK missing counter {:?}", COUNTER_NAMES[i]),
                )
            })?;
        }
        return Ok(out);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "PERF_DATA_BLOCK missing Memory object",
    ))
}

fn read_counter_value(
    cb: &[u8],
    counter_type: u32,
    counter_size: usize,
    counter_offset: usize,
) -> io::Result<u64> {
    let bad = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg);
    if counter_offset < PERF_COUNTER_BLOCK_SIZE {
        return Err(bad("counter offset inside PERF_COUNTER_BLOCK header"));
    }
    let end = counter_offset
        .checked_add(counter_size)
        .ok_or_else(|| bad("counter offset overflow"))?;
    let bytes = cb
        .get(counter_offset..end)
        .ok_or_else(|| bad("counter value past PERF_COUNTER_BLOCK"))?;
    match (counter_type & PERF_SIZE_MASK, counter_size) {
        (PERF_SIZE_DWORD_BITS, 4) => Ok(u64::from(u32::from_le_bytes(bytes.try_into().unwrap()))),
        (PERF_SIZE_LARGE_BITS, 8) => Ok(u64::from_le_bytes(bytes.try_into().unwrap())),
        _ => Err(bad("unsupported Memory counter size or type")),
    }
}

fn u32_le(buf: &[u8], off: usize) -> io::Result<u32> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "truncated u32"))?;
    Ok(u32::from_le_bytes(bytes))
}

fn i32_le(buf: &[u8], off: usize) -> io::Result<i32> {
    Ok(u32_le(buf, off)? as i32)
}

#[cfg(windows)]
fn system_from_counts(total: u64, available: u64, c: [u64; 7]) -> System {
    System {
        total,
        available,
        free: c[0],
        standby: c[1] + c[2] + c[3],
        modified: c[4],
        nonpaged_pool: c[5],
        paged_pool: c[6],
    }
}

/// The page files' size and use in bytes, summed, from a `SystemPageFileInformation` buffer
/// (x64 `SYSTEM_PAGEFILE_INFORMATION` entries, sizes in pages); empty without a page file.
pub fn page_files(buf: &[u8], page_size: u64) -> io::Result<(u64, u64)> {
    let (mut size, mut used, mut at) = (0, 0, 0usize);
    while !buf.is_empty() {
        let entry = buf.get(at..at + 32).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "page file entry past the buffer",
            )
        })?;
        let u32_at = |o: usize| u32::from_le_bytes(entry[o..o + 4].try_into().unwrap());
        size += u64::from(u32_at(4)) * page_size;
        used += u64::from(u32_at(8)) * page_size;
        match u32_at(0) as usize {
            0 => break,
            next => at += next,
        }
    }
    Ok((size, used))
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use std::io;
    use std::sync::Mutex;

    use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
    use windows_sys::Win32::Foundation::{
        ERROR_MORE_DATA, ERROR_SUCCESS, STATUS_INFO_LENGTH_MISMATCH,
    };
    use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, HKEY_PERFORMANCE_DATA, KEY_READ, REG_MULTI_SZ, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW,
    };

    use super::{
        MemoryIndices, PAGE_FILE_INFORMATION, System, page_files, parse_perf_memory,
        parse_perflib_indices, system_from_counts,
    };
    use crate::windows::pdh::{PDH_FMT_LARGE, Query};

    /// The page lists and pools no other call gives without administrator rights (PDH fallback).
    const COUNTERS: [&str; 7] = [
        r"\Memory\Free & Zero Page List Bytes",
        r"\Memory\Standby Cache Reserve Bytes",
        r"\Memory\Standby Cache Normal Priority Bytes",
        r"\Memory\Standby Cache Core Bytes",
        r"\Memory\Modified Page List Bytes",
        r"\Memory\Pool Nonpaged Bytes",
        r"\Memory\Pool Paged Resident Bytes",
    ];

    const PERFLIB_009: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Perflib\009";
    /// Initial `HKEY_PERFORMANCE_DATA` buffer: 16 KiB (`u64`-aligned; Memory alone is ~2–4 KiB).
    const INITIAL_PERF_WORDS: usize = 2048;
    /// Cap growth at 16 MiB so a broken provider cannot loop forever.
    const MAX_PERF_WORDS: usize = 2 * 1024 * 1024;

    struct RegKey(HKEY);

    impl Drop for RegKey {
        fn drop(&mut self) {
            // SAFETY: opened with `RegOpenKeyExW`, closed once.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn read_perflib_indices() -> io::Result<MemoryIndices> {
        let subkey: Vec<u16> = PERFLIB_009.encode_utf16().chain([0]).collect();
        let value: Vec<u16> = "Counter".encode_utf16().chain([0]).collect();
        let mut raw_key = std::ptr::null_mut();
        // SAFETY: `subkey` is NUL-terminated; `raw_key` receives the opened handle.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                0,
                KEY_READ,
                &mut raw_key,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let key = RegKey(raw_key);

        let mut kind = 0u32;
        let mut bytes = 0u32;
        // SAFETY: querying required byte length with a null data pointer.
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                value.as_ptr(),
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        if kind != REG_MULTI_SZ {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Perflib\\009 Counter has unexpected type {kind}"),
            ));
        }
        if !bytes.is_multiple_of(2) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Perflib\\009 Counter has odd byte length {bytes}"),
            ));
        }
        let word_count = (bytes as usize) / 2;
        if word_count > MAX_PERF_WORDS {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "Perflib\\009 Counter table exceeded limit",
            ));
        }
        let mut words = vec![0u16; word_count.max(1)];
        loop {
            let mut len = (words.len() * 2) as u32;
            // SAFETY: `words` holds `len` bytes.
            let status = unsafe {
                RegQueryValueExW(
                    key.0,
                    value.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    words.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            if status == ERROR_MORE_DATA {
                if !len.is_multiple_of(2) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Perflib\\009 Counter has odd byte length {len}"),
                    ));
                }
                let next = ((len as usize) / 2).max(words.len() * 2);
                if next > MAX_PERF_WORDS {
                    return Err(io::Error::new(
                        io::ErrorKind::OutOfMemory,
                        "Perflib\\009 Counter table exceeded limit",
                    ));
                }
                words.resize(next, 0);
                continue;
            }
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            if kind != REG_MULTI_SZ {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Perflib\\009 Counter has unexpected type {kind}"),
                ));
            }
            if !len.is_multiple_of(2) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Perflib\\009 Counter has odd byte length {len}"),
                ));
            }
            let word_len = ((len as usize) / 2).min(words.len());
            return parse_perflib_indices(&words[..word_len]);
        }
    }

    /// Coordinates `RegCloseKey(HKEY_PERFORMANCE_DATA)` across live [`PerfMemory`] instances so
    /// the process-wide predefined handle is only closed when the last queried reader drops, and
    /// cannot race with a newly registering reader.
    static ACTIVE_PERF_READERS: Mutex<usize> = Mutex::new(0);

    /// Direct `HKEY_PERFORMANCE_DATA` reader for the `"Memory"` object alone (~0.5 ms init,
    /// avoiding PDH's ~1 s system-wide Perflib initialization).
    pub struct PerfMemory {
        indices: MemoryIndices,
        /// NUL-terminated UTF-16 decimal object index (e.g. `"4\0"`).
        query: Vec<u16>,
        /// Reused 8-byte-aligned buffer so steady-state refreshes allocate zero bytes.
        buf: Vec<u64>,
        queried: bool,
    }

    impl PerfMemory {
        pub fn new() -> io::Result<Self> {
            let indices = read_perflib_indices()?;
            let query = format!("{}\0", indices.object).encode_utf16().collect();
            Ok(Self {
                indices,
                query,
                buf: vec![0u64; INITIAL_PERF_WORDS],
                queried: false,
            })
        }

        pub fn read(&mut self) -> io::Result<[u64; 7]> {
            if !self.queried {
                let mut active = ACTIVE_PERF_READERS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *active += 1;
                self.queried = true;
            }
            loop {
                let mut kind = 0u32;
                let mut len = (self.buf.len() * 8) as u32;
                // SAFETY: `self.query` is NUL-terminated and `self.buf` holds `len` bytes.
                let status = unsafe {
                    RegQueryValueExW(
                        HKEY_PERFORMANCE_DATA,
                        self.query.as_ptr(),
                        std::ptr::null(),
                        &mut kind,
                        self.buf.as_mut_ptr().cast(),
                        &mut len,
                    )
                };
                if status == ERROR_MORE_DATA {
                    if self.buf.len() >= MAX_PERF_WORDS {
                        return Err(io::Error::new(
                            io::ErrorKind::OutOfMemory,
                            "HKEY_PERFORMANCE_DATA Memory buffer exceeded limit",
                        ));
                    }
                    self.buf.resize((self.buf.len() * 2).min(MAX_PERF_WORDS), 0);
                    continue;
                }
                if status != ERROR_SUCCESS {
                    return Err(io::Error::from_raw_os_error(status as i32));
                }
                let byte_len = (len as usize).min(self.buf.len() * 8);
                // SAFETY: `self.buf` is initialized and `byte_len <= self.buf.len() * 8`.
                let bytes =
                    unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), byte_len) };
                return parse_perf_memory(bytes, &self.indices);
            }
        }

        pub fn system(&mut self, perf: &Performance) -> io::Result<System> {
            let counts = self.read()?;
            Ok(system_from_counts(perf.total, perf.available, counts))
        }
    }

    impl Drop for PerfMemory {
        fn drop(&mut self) {
            if self.queried {
                let mut active = ACTIVE_PERF_READERS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *active = active.saturating_sub(1);
                if *active == 0 {
                    // SAFETY: MSDN recommends closing `HKEY_PERFORMANCE_DATA` when finished so
                    // perf counter DLLs are not kept loaded; held under the lock so no new
                    // reader can register while closing.
                    unsafe { RegCloseKey(HKEY_PERFORMANCE_DATA) };
                }
            }
        }
    }

    enum Backend {
        Perf(PerfMemory),
        Pdh(Query),
    }

    /// Reads the seven Windows Memory page-list and pool counters: directly via `Perflib\009` +
    /// `HKEY_PERFORMANCE_DATA` (fast), falling back to a PDH [`Query`] if that fails.
    pub struct Counters(Backend);

    impl Counters {
        pub fn new() -> io::Result<Self> {
            match PerfMemory::new() {
                Ok(perf) => Ok(Self(Backend::Perf(perf))),
                Err(_) => Query::new(&COUNTERS).map(Backend::Pdh).map(Self),
            }
        }

        /// The system-wide figures now, with `perf` read just before.
        pub fn system(&mut self, perf: &Performance) -> io::Result<System> {
            match &mut self.0 {
                Backend::Perf(reader) => match reader.system(perf) {
                    Ok(sys) => Ok(sys),
                    Err(_) => {
                        let mut query = Query::new(&COUNTERS)?;
                        let sys = pdh_system(&mut query, perf)?;
                        self.0 = Backend::Pdh(query);
                        Ok(sys)
                    }
                },
                Backend::Pdh(query) => pdh_system(query, perf),
            }
        }
    }

    fn pdh_system(query: &mut Query, perf: &Performance) -> io::Result<System> {
        query.collect()?;
        let mut counts = [0u64; 7];
        for (i, slot) in counts.iter_mut().enumerate() {
            let value = query.value(i, PDH_FMT_LARGE)?;
            // SAFETY: PDH_FMT_LARGE fills `largeValue`.
            *slot = unsafe { value.Anonymous.largeValue }.max(0) as u64;
        }
        Ok(system_from_counts(perf.total, perf.available, counts))
    }

    /// `GetPerformanceInfo`'s figures, in bytes.
    #[derive(Debug, Clone, Copy)]
    pub struct Performance {
        pub page_size: u64,
        /// RAM Windows manages.
        pub total: u64,
        /// Free, zeroed and standby pages.
        pub available: u64,
        pub commit: u64,
        pub commit_limit: u64,
    }

    pub fn performance() -> io::Result<Performance> {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is the size `cb` says.
        if unsafe { GetPerformanceInfo(&mut info, info.cb) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let page = info.PageSize as u64;
        Ok(Performance {
            page_size: page,
            total: info.PhysicalTotal as u64 * page,
            available: info.PhysicalAvailable as u64 * page,
            commit: info.CommitTotal as u64 * page,
            commit_limit: info.CommitLimit as u64 * page,
        })
    }

    /// The page files' size and use in bytes, summed.
    pub fn page_file(page_size: u64) -> io::Result<(u64, u64)> {
        // 8-byte aligned for the entries' name pointers; grown to what the call asks.
        let mut words = vec![0u64; 512];
        loop {
            let mut needed = 0u32;
            // SAFETY: the buffer is the size given and the call writes at most that.
            let status = unsafe {
                NtQuerySystemInformation(
                    PAGE_FILE_INFORMATION,
                    words.as_mut_ptr().cast(),
                    (words.len() * 8) as u32,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH && words.len() < 1 << 16 {
                words.resize(words.len() * 4, 0);
                continue;
            }
            if status < 0 {
                return Err(io::Error::other(format!(
                    "NtQuerySystemInformation: {status:#x}"
                )));
            }
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            return page_files(&bytes[..(needed as usize).min(bytes.len())], page_size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32, name: &str, private: u64, all: u64) -> NtProcess {
        NtProcess {
            pid,
            parent,
            session: 1,
            create_time: 0,
            threads: 1,
            exited: false,
            name: name.into(),
            private_working_set: private,
            working_set: all,
            private_bytes: 0,
            cpu_time: 0,
            read_bytes: 0,
            write_bytes: 0,
            other_bytes: 0,
        }
    }

    #[test]
    fn parts_sum_to_total_ram() {
        let table = [
            process(0, 0, "", 0, 0),
            process(4, 0, "System", 100, 900),
            process(90, 4, "Memory Compression", 700, 700),
            process(10, 1, "chrome.exe", 300, 500),
            process(11, 10, "chrome.exe", 200, 400),
            process(20, 1, "notepad.exe", 50, 80),
        ];
        let chrome = GroupKey::from(r"exe:c:\chrome.exe");
        let notepad = GroupKey::from("exe:notepad.exe");
        let groups = HashMap::from([
            (10, chrome.clone()),
            (11, chrome.clone()),
            (20, notepad.clone()),
        ]);
        let system = System {
            total: 10_000,
            available: 4_500,
            free: 1_500,
            standby: 3_000,
            modified: 200,
            nonpaged_pool: 400,
            paged_pool: 300,
        };
        let m = snapshot(&table, &groups, &system);

        // Private working sets only: shared pages stay in the remainder.
        let apps: Vec<_> = m.apps.iter().map(|a| (a.name.as_str(), a.ram)).collect();
        assert_eq!(apps, [(r"exe:c:\chrome.exe", 500), ("exe:notepad.exe", 50)]);
        assert_eq!(m.apps[0].groups, [chrome]);
        assert_eq!(m.zswap_pool, 700);
        assert_eq!(m.system_caches, 3_000);
        assert_eq!(m.kernel_and_drivers, 10_000 - 1_500 - 3_000 - 700 - 550);
        let parts = |m: &MemorySnapshot| {
            let apps: u64 = m.apps.iter().map(|a| a.ram).sum();
            apps + m.free + m.zswap_pool + m.system_caches + m.kernel_and_drivers
        };
        assert_eq!(parts(&m), m.total);

        // Counters read moments apart can claim more than there is: the excess comes off Free,
        // then File cache.
        let over = |free, standby| {
            let m = snapshot(
                &table,
                &groups,
                &System {
                    free,
                    standby,
                    ..system.clone()
                },
            );
            assert_eq!(parts(&m), 10_000);
            assert_eq!(m.kernel_and_drivers, 0);
            (m.free, m.system_caches)
        };
        assert_eq!(over(9_000, 3_000), (9_000 - 3_250, 3_000));
        assert_eq!(over(1_000, 9_000), (0, 9_000 - 250));
    }

    #[test]
    fn page_files_sum_their_entries() {
        let entry = |next: u32, size: u32, used: u32| {
            let mut e = vec![0u8; 32];
            e[0..4].copy_from_slice(&next.to_le_bytes());
            e[4..8].copy_from_slice(&size.to_le_bytes());
            e[8..12].copy_from_slice(&used.to_le_bytes());
            e
        };
        // Each entry is followed by its file name.
        let mut buf = entry(64, 1000, 300);
        buf.resize(64, 0);
        buf.extend(entry(0, 500, 100));
        assert_eq!(page_files(&buf, 4096).unwrap(), (1500 * 4096, 400 * 4096));
        assert_eq!(page_files(&[], 4096).unwrap(), (0, 0));
        assert!(page_files(&buf[..40], 4096).is_err());
    }

    fn multi_sz(items: &[&str]) -> Vec<u16> {
        let mut out = Vec::new();
        for item in items {
            out.extend(item.encode_utf16());
            out.push(0);
        }
        out.push(0);
        out
    }

    #[test]
    fn perflib_indices_resolves_memory_and_counters() {
        let table = multi_sz(&[
            "1",
            "1860",
            "2",
            "System",
            "4",
            "Memory",
            "58",
            "Pool Nonpaged Bytes",
            "308",
            "Pool Paged Resident Bytes",
            "1852",
            "Modified Page List Bytes",
            "1854",
            "Standby Cache Core Bytes",
            "1856",
            "Standby Cache Normal Priority Bytes",
            "1858",
            "Standby Cache Reserve Bytes",
            "1860",
            "free & zero page list bytes", // case-insensitive match
            // Duplicate later entry must not override the built-in OS index.
            "9999",
            "Memory",
            "9998",
            "Pool Nonpaged Bytes",
        ]);
        let idx = parse_perflib_indices(&table).unwrap();
        assert_eq!(
            idx,
            MemoryIndices {
                object: 4,
                counters: [1860, 1858, 1856, 1854, 1852, 58, 308],
            }
        );

        // Missing counter returns NotFound.
        let missing = multi_sz(&["4", "Memory", "58", "Pool Nonpaged Bytes"]);
        let err = parse_perflib_indices(&missing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        // Missing Memory object returns NotFound.
        let no_obj = multi_sz(&["2", "System"]);
        assert_eq!(
            parse_perflib_indices(&no_obj).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    /// Builds a synthetic `PERF_DATA_BLOCK` containing optional preceding objects and a singleton
    /// target object with the given `(title_index, counter_type, counter_size, value)` definitions.
    fn build_perf_block(
        preceding_object_index: Option<u32>,
        object_index: u32,
        num_instances: i32,
        counters: &[(u32, u32, u32, u64)],
        zero_last_obj_len: bool,
    ) -> Vec<u8> {
        let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };

        // Build target object: header + definitions + counter block.
        let mut cb = vec![0u8; PERF_COUNTER_BLOCK_SIZE];
        let mut defs = Vec::new();
        for &(title, ctype, csize, val) in counters {
            // Pad 8-byte values to 8-byte boundary inside the counter block.
            if csize == 8 && !cb.len().is_multiple_of(8) {
                cb.resize(cb.len().next_multiple_of(8), 0);
            }
            let offset = cb.len() as u32;
            match csize {
                4 => cb.extend_from_slice(&(val as u32).to_le_bytes()),
                8 => cb.extend_from_slice(&val.to_le_bytes()),
                n => cb.resize(cb.len() + n as usize, 0),
            }
            let mut def = vec![0u8; PERF_COUNTER_DEF_SIZE];
            put_u32(&mut def, 0, PERF_COUNTER_DEF_SIZE as u32);
            put_u32(&mut def, 4, title);
            put_u32(&mut def, 28, ctype);
            put_u32(&mut def, 32, csize);
            put_u32(&mut def, 36, offset);
            defs.extend_from_slice(&def);
        }
        let cb_len = cb.len() as u32;
        put_u32(&mut cb, 0, cb_len);

        let def_len = (PERF_OBJECT_TYPE_SIZE + defs.len()) as u32;
        let obj_total = def_len + cb_len;
        let mut obj = vec![0u8; PERF_OBJECT_TYPE_SIZE];
        put_u32(&mut obj, 0, if zero_last_obj_len { 0 } else { obj_total });
        put_u32(&mut obj, 4, def_len);
        put_u32(&mut obj, 8, PERF_OBJECT_TYPE_SIZE as u32);
        put_u32(&mut obj, 12, object_index);
        put_u32(&mut obj, 32, counters.len() as u32);
        put_u32(&mut obj, 40, num_instances as u32);
        obj.extend_from_slice(&defs);
        obj.extend_from_slice(&cb);

        let mut objects = Vec::new();
        let mut num_objects = 1u32;
        if let Some(other_idx) = preceding_object_index {
            let mut other = vec![0u8; PERF_OBJECT_TYPE_SIZE + PERF_COUNTER_BLOCK_SIZE];
            let other_len = other.len() as u32;
            put_u32(&mut other, 0, other_len);
            put_u32(&mut other, 4, PERF_OBJECT_TYPE_SIZE as u32);
            put_u32(&mut other, 8, PERF_OBJECT_TYPE_SIZE as u32);
            put_u32(&mut other, 12, other_idx);
            put_u32(&mut other, 32, 0);
            put_u32(&mut other, 40, (-1i32) as u32);
            put_u32(
                &mut other,
                PERF_OBJECT_TYPE_SIZE,
                PERF_COUNTER_BLOCK_SIZE as u32,
            );
            objects.extend_from_slice(&other);
            num_objects += 1;
        }
        objects.extend_from_slice(&obj);

        // Include a 16-byte system name after the 88-byte PERF_DATA_BLOCK header.
        let header_len = PERF_DATA_BLOCK_SIZE + 16;
        let total_len = header_len + objects.len();
        let mut buf = vec![0u8; header_len];
        buf[0..8].copy_from_slice(b"P\0E\0R\0F\0");
        put_u32(&mut buf, 8, 1); // LittleEndian
        put_u32(&mut buf, 20, total_len as u32);
        put_u32(&mut buf, 24, header_len as u32);
        put_u32(&mut buf, 28, num_objects);
        buf.extend_from_slice(&objects);
        buf
    }

    #[test]
    fn perf_memory_parses_64_and_32_bit_counters() {
        const LARGE: u32 = 0x0001_0000 | PERF_SIZE_LARGE_BITS;
        const DWORD: u32 = 0x0001_0000 | PERF_SIZE_DWORD_BITS;
        let indices = MemoryIndices {
            object: 4,
            counters: [100, 102, 104, 106, 108, 110, 112],
        };
        let expected = [
            5_000_000_000u64, // > 4 GiB 64-bit
            1_200_000_000,
            3_400_000_000,
            600_000_000,
            250_000_000, // tested as 32-bit DWORD
            410_000_000,
            780_000_000,
        ];
        let defs = [
            (999, LARGE, 8, 12345), // unrelated counter
            (100, LARGE, 8, expected[0]),
            (102, LARGE, 8, expected[1]),
            (104, LARGE, 8, expected[2]),
            (106, LARGE, 8, expected[3]),
            (108, DWORD, 4, expected[4]),
            (110, LARGE, 8, expected[5]),
            (112, LARGE, 8, expected[6]),
        ];

        // Preceding unrelated object + trailing slack bytes (reused buffer).
        let mut buf = build_perf_block(Some(2), 4, -1, &defs, false);
        buf.extend_from_slice(&[0xAA; 64]);
        assert_eq!(parse_perf_memory(&buf, &indices).unwrap(), expected);

        // Last object with TotalByteLength == 0 also parses cleanly.
        let buf_zero = build_perf_block(None, 4, -1, &defs, true);
        assert_eq!(parse_perf_memory(&buf_zero, &indices).unwrap(), expected);
    }

    #[test]
    fn perf_memory_rejects_bad_signature_truncation_and_missing_counter() {
        const LARGE: u32 = 0x0001_0000 | PERF_SIZE_LARGE_BITS;
        let indices = MemoryIndices {
            object: 4,
            counters: [100, 102, 104, 106, 108, 110, 112],
        };
        let defs = [
            (100, LARGE, 8, 1),
            (102, LARGE, 8, 2),
            (104, LARGE, 8, 3),
            (106, LARGE, 8, 4),
            (108, LARGE, 8, 5),
            (110, LARGE, 8, 6),
            (112, LARGE, 8, 7),
        ];
        let valid = build_perf_block(None, 4, -1, &defs, false);

        // Bad signature.
        let mut bad_sig = valid.clone();
        bad_sig[0] = b'X';
        assert_eq!(
            parse_perf_memory(&bad_sig, &indices).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        // Truncated at every prefix.
        for cut in [0, 8, 40, PERF_DATA_BLOCK_SIZE, valid.len() - 1] {
            assert!(
                parse_perf_memory(&valid[..cut], &indices).is_err(),
                "expected error for truncation at {cut}"
            );
        }

        // Missing one counter.
        let missing_one = build_perf_block(None, 4, -1, &defs[..6], false);
        assert_eq!(
            parse_perf_memory(&missing_one, &indices)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );

        // Missing Memory object.
        let wrong_obj = build_perf_block(None, 2, -1, &defs, false);
        assert_eq!(
            parse_perf_memory(&wrong_obj, &indices).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        // Unexpected NumInstances (both >= 0 and invalid negative values other than -1).
        for bad_instances in [0, 1, -2] {
            let with_inst = build_perf_block(None, 4, bad_instances, &defs, false);
            assert_eq!(
                parse_perf_memory(&with_inst, &indices).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }

        // Mismatched counter type vs size (DWORD flag with 8-byte size).
        let mut bad_size_defs = defs;
        bad_size_defs[0].1 = 0x0001_0000 | PERF_SIZE_DWORD_BITS;
        let bad_size = build_perf_block(None, 4, -1, &bad_size_defs, false);
        assert_eq!(
            parse_perf_memory(&bad_size, &indices).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(windows)]
    #[test]
    fn perf_struct_offsets_match_windows_sys() {
        use std::mem::{offset_of, size_of};
        use windows_sys::Win32::System::Performance::{
            PERF_COUNTER_BLOCK, PERF_COUNTER_DEFINITION, PERF_DATA_BLOCK, PERF_NO_INSTANCES,
            PERF_OBJECT_TYPE, PERF_SIZE_DWORD, PERF_SIZE_LARGE,
        };

        assert_eq!(size_of::<PERF_DATA_BLOCK>(), PERF_DATA_BLOCK_SIZE);
        assert_eq!(offset_of!(PERF_DATA_BLOCK, Signature), 0);
        assert_eq!(offset_of!(PERF_DATA_BLOCK, LittleEndian), 8);
        assert_eq!(offset_of!(PERF_DATA_BLOCK, TotalByteLength), 20);
        assert_eq!(offset_of!(PERF_DATA_BLOCK, HeaderLength), 24);
        assert_eq!(offset_of!(PERF_DATA_BLOCK, NumObjectTypes), 28);

        assert_eq!(size_of::<PERF_OBJECT_TYPE>(), PERF_OBJECT_TYPE_SIZE);
        assert_eq!(offset_of!(PERF_OBJECT_TYPE, TotalByteLength), 0);
        assert_eq!(offset_of!(PERF_OBJECT_TYPE, DefinitionLength), 4);
        assert_eq!(offset_of!(PERF_OBJECT_TYPE, HeaderLength), 8);
        assert_eq!(offset_of!(PERF_OBJECT_TYPE, ObjectNameTitleIndex), 12);
        assert_eq!(offset_of!(PERF_OBJECT_TYPE, NumCounters), 32);
        assert_eq!(offset_of!(PERF_OBJECT_TYPE, NumInstances), 40);

        assert_eq!(size_of::<PERF_COUNTER_DEFINITION>(), PERF_COUNTER_DEF_SIZE);
        assert_eq!(offset_of!(PERF_COUNTER_DEFINITION, ByteLength), 0);
        assert_eq!(
            offset_of!(PERF_COUNTER_DEFINITION, CounterNameTitleIndex),
            4
        );
        assert_eq!(offset_of!(PERF_COUNTER_DEFINITION, CounterType), 28);
        assert_eq!(offset_of!(PERF_COUNTER_DEFINITION, CounterSize), 32);
        assert_eq!(offset_of!(PERF_COUNTER_DEFINITION, CounterOffset), 36);

        assert_eq!(size_of::<PERF_COUNTER_BLOCK>(), PERF_COUNTER_BLOCK_SIZE);
        assert_eq!(offset_of!(PERF_COUNTER_BLOCK, ByteLength), 0);

        assert_eq!(PERF_NO_INSTANCES, PERF_NO_INSTANCES_VAL);
        assert_eq!(PERF_SIZE_DWORD, PERF_SIZE_DWORD_BITS);
        assert_eq!(PERF_SIZE_LARGE, PERF_SIZE_LARGE_BITS);
    }

    #[cfg(windows)]
    #[test]
    fn live_perf_memory_matches_performance_info() {
        let mut reader = PerfMemory::new().expect("PerfMemory::new");
        for _ in 0..2 {
            let perf = performance().expect("GetPerformanceInfo");
            let sys = reader.system(&perf).expect("PerfMemory::system");
            assert!(sys.total > 0);
            assert!(sys.free + sys.standby > 0);
            assert!(
                (sys.free + sys.standby).abs_diff(sys.available) <= sys.total / 20,
                "free ({}) + standby ({}) diverged from available ({}) of total ({})",
                sys.free,
                sys.standby,
                sys.available,
                sys.total
            );
            assert!(sys.nonpaged_pool > 0);
            assert!(sys.paged_pool > 0);
            assert!(sys.nonpaged_pool + sys.paged_pool + sys.modified < sys.total);
        }
    }
}
