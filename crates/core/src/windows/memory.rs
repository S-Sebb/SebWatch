//! Memory on Windows: each app's RAM in use is its processes' private working sets; Compressed
//! memory is the `Memory Compression` process's working set (the compression store in RAM);
//! File cache is the standby list; Free is the free and zeroed lists; what is left of the RAM
//! Windows manages is Kernel, drivers and unattributed, so the parts sum to it. Windows doesn't
//! say how much of an app is in the page file or the cache, so apps have no swap or file cache.

use std::collections::HashMap;
use std::io;

use super::ntprocess::NtProcess;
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
    // The lists and the working sets are read moments apart and can claim more than there is:
    // the excess comes off Free, then File cache, so the parts still sum to the total.
    let claimed = system.free + system.standby + compressed + apps_ram;
    let excess = claimed.saturating_sub(system.total);
    let free = system.free.saturating_sub(excess);
    let standby = system.standby - excess.saturating_sub(system.free).min(system.standby);
    MemorySnapshot {
        total: system.total,
        apps,
        free,
        zswap_pool: compressed,
        kernel_and_drivers: system.total.saturating_sub(claimed),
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

    use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
    use windows_sys::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
        PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
    };
    use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};

    use super::{PAGE_FILE_INFORMATION, System, page_files};

    /// The page lists and pools no other call gives without administrator rights.
    const COUNTERS: [&str; 7] = [
        r"\Memory\Free & Zero Page List Bytes",
        r"\Memory\Standby Cache Reserve Bytes",
        r"\Memory\Standby Cache Normal Priority Bytes",
        r"\Memory\Standby Cache Core Bytes",
        r"\Memory\Modified Page List Bytes",
        r"\Memory\Pool Nonpaged Bytes",
        r"\Memory\Pool Paged Resident Bytes",
    ];

    /// A PDH query of [`COUNTERS`]. Building one takes up to a second, so it is built once.
    pub struct Counters {
        query: PDH_HQUERY,
        counters: Vec<PDH_HCOUNTER>,
    }

    // SAFETY: PDH's handles may be used from any thread; `&mut self` keeps uses apart.
    unsafe impl Send for Counters {}

    impl Counters {
        pub fn new() -> io::Result<Self> {
            let mut query = std::ptr::null_mut();
            // SAFETY: a real-time query (no data source); the handle goes to `query`.
            pdh(
                unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) },
                "open",
            )?;
            let mut this = Self {
                query,
                counters: Vec::new(),
            };
            for path in COUNTERS {
                let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
                let mut counter = std::ptr::null_mut();
                // SAFETY: `wide` ends in NUL; the query is open.
                let status =
                    unsafe { PdhAddEnglishCounterW(this.query, wide.as_ptr(), 0, &mut counter) };
                pdh(status, path)?;
                this.counters.push(counter);
            }
            Ok(this)
        }

        /// The counters now, in [`COUNTERS`]' order.
        fn read(&mut self) -> io::Result<Vec<u64>> {
            // SAFETY: the query is open.
            pdh(unsafe { PdhCollectQueryData(self.query) }, "collect")?;
            self.counters
                .iter()
                .zip(COUNTERS)
                .map(|(&counter, path)| {
                    let mut value = PDH_FMT_COUNTERVALUE::default();
                    // SAFETY: a counter of this query; `value` is written.
                    let status = unsafe {
                        PdhGetFormattedCounterValue(
                            counter,
                            PDH_FMT_LARGE,
                            std::ptr::null_mut(),
                            &mut value,
                        )
                    };
                    pdh(status, path)?;
                    // SAFETY: PDH_FMT_LARGE fills `largeValue`.
                    Ok(unsafe { value.Anonymous.largeValue }.max(0) as u64)
                })
                .collect()
        }

        /// The system-wide figures now, with `perf` read just before.
        pub fn system(&mut self, perf: &Performance) -> io::Result<System> {
            let c = self.read()?;
            Ok(System {
                total: perf.total,
                available: perf.available,
                free: c[0],
                standby: c[1] + c[2] + c[3],
                modified: c[4],
                nonpaged_pool: c[5],
                paged_pool: c[6],
            })
        }
    }

    impl Drop for Counters {
        fn drop(&mut self) {
            // SAFETY: opened in `new`, closed once.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    fn pdh(status: u32, what: &str) -> io::Result<()> {
        match status {
            0 => Ok(()),
            _ => Err(io::Error::other(format!("PDH {what}: {status:#x}"))),
        }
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
}
