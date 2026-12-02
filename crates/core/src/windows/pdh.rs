//! A real-time PDH query, shared by the memory, GPU and disk readers. Adding counters takes up to a
//! second (wildcards expand over every instance), so a query is built once and kept; [`Lazy`]
//! builds it on first use and remembers a failure instead of trying again every refresh.

use std::io;

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PDH_RAW_COUNTER,
    PDH_RAW_COUNTER_ITEM_W, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhGetRawCounterArrayW,
    PdhGetRawCounterValue, PdhOpenQueryW,
};

pub use windows_sys::Win32::System::Performance::{PDH_FMT_DOUBLE, PDH_FMT_LARGE};

/// A reader that is built on first use: built, or failed for good.
pub enum Lazy<T> {
    NotBuilt,
    Built(T),
    Failed,
}

impl<T> Lazy<T> {
    /// The reader, built by `build` the first time; after a failed build, always an error.
    pub fn get(&mut self, build: impl FnOnce() -> io::Result<T>) -> io::Result<&mut T> {
        if let Self::NotBuilt = self {
            *self = match build() {
                Ok(t) => Self::Built(t),
                Err(e) => {
                    *self = Self::Failed;
                    return Err(e);
                }
            };
        }
        match self {
            Self::Built(t) => Ok(t),
            _ => Err(io::Error::other("failed to start before")),
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed)
    }
}

pub struct Query {
    query: PDH_HQUERY,
    counters: Vec<PDH_HCOUNTER>,
    /// The counters' paths, for errors.
    paths: Vec<String>,
}

// SAFETY: PDH's handles may be used from any thread; `&mut self` keeps uses apart.
unsafe impl Send for Query {}

impl Query {
    /// A query of `paths`, by their English names (they work on every display language).
    pub fn new(paths: &[&str]) -> io::Result<Self> {
        let mut query = std::ptr::null_mut();
        // SAFETY: a real-time query (no data source); the handle goes to `query`.
        check(
            unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) },
            "open",
        )?;
        let mut this = Self {
            query,
            counters: Vec::new(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
        };
        for path in paths {
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let mut counter = std::ptr::null_mut();
            // SAFETY: `wide` ends in NUL; the query is open.
            let status =
                unsafe { PdhAddEnglishCounterW(this.query, wide.as_ptr(), 0, &mut counter) };
            check(status, path)?;
            this.counters.push(counter);
        }
        Ok(this)
    }

    /// Takes the counters' values now; rates are over the time since the last collect.
    pub fn collect(&mut self) -> io::Result<()> {
        // SAFETY: the query is open.
        check(unsafe { PdhCollectQueryData(self.query) }, "collect")
    }

    /// Counter `i`'s value at the last collect.
    pub fn value(&self, i: usize, format: PDH_FMT) -> io::Result<PDH_FMT_COUNTERVALUE> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: a counter of this query; `value` is written.
        let status = unsafe {
            PdhGetFormattedCounterValue(self.counters[i], format, std::ptr::null_mut(), &mut value)
        };
        check(status, &self.paths[i])?;
        Ok(value)
    }

    /// Counter `i`'s raw value at the last collect: a count's is its running total. An error
    /// where PDH doesn't mark it valid.
    pub fn raw(&self, i: usize) -> io::Result<i64> {
        let mut raw = PDH_RAW_COUNTER::default();
        // SAFETY: a counter of this query; `raw` is written.
        let status =
            unsafe { PdhGetRawCounterValue(self.counters[i], std::ptr::null_mut(), &mut raw) };
        check(status, &self.paths[i])?;
        match raw.CStatus {
            PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA => Ok(raw.FirstValue),
            status => Err(io::Error::other(format!(
                "PDH {}: status {status:#x}",
                self.paths[i]
            ))),
        }
    }

    /// Wildcard counter `i`'s instances at the last collect, by name; those without a valid
    /// value (a rate's first collect) are left out.
    pub fn values(
        &self,
        i: usize,
        format: PDH_FMT,
    ) -> io::Result<Vec<(String, PDH_FMT_COUNTERVALUE)>> {
        let counter = self.counters[i];
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: asking for the size, with no buffer.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                format,
                &mut size,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA {
            check(status, &self.paths[i])?;
            return Ok(Vec::new());
        }
        // The items, then the names they point to; u64s for the items' alignment.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        // SAFETY: `buf` holds `size` bytes, as asked.
        let status =
            unsafe { PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, items) };
        check(status, &self.paths[i])?;
        // SAFETY: PDH wrote `count` items to `buf`, their names NUL-ended within it.
        let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
        Ok(items
            .iter()
            .filter(|item| {
                matches!(
                    item.FmtValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                )
            })
            .map(|item| {
                // SAFETY: as above.
                let name = unsafe { wide_str(item.szName) };
                (name, item.FmtValue)
            })
            .collect())
    }

    /// Wildcard counter `i`'s raw instances at the last collect, by name; invalid items are
    /// omitted. Used for `\PhysicalDisk(*)\Disk Read/Write Bytes/sec` running byte totals.
    pub fn raw_values(&self, i: usize) -> io::Result<Vec<(String, i64)>> {
        let counter = self.counters[i];
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: asking for the buffer size, with no buffer.
        let status =
            unsafe { PdhGetRawCounterArrayW(counter, &mut size, &mut count, std::ptr::null_mut()) };
        if status != PDH_MORE_DATA {
            check(status, &self.paths[i])?;
            return Ok(Vec::new());
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr().cast::<PDH_RAW_COUNTER_ITEM_W>();
        // SAFETY: `buf` holds `size` bytes, as requested.
        let status = unsafe { PdhGetRawCounterArrayW(counter, &mut size, &mut count, items) };
        check(status, &self.paths[i])?;
        // SAFETY: PDH wrote `count` items to `buf`, their names NUL-ended within it.
        let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
        Ok(items
            .iter()
            .filter(|item| {
                matches!(
                    item.RawValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                )
            })
            .map(|item| {
                // SAFETY: as above.
                let name = unsafe { wide_str(item.szName) };
                (name, item.RawValue.FirstValue)
            })
            .collect())
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: opened in `new`, closed once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// # Safety
/// `p` points to a NUL-ended UTF-16 string.
unsafe fn wide_str(p: *const u16) -> String {
    let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

fn check(status: u32, what: &str) -> io::Result<()> {
    match status {
        0 => Ok(()),
        _ => Err(io::Error::other(format!("PDH {what}: {status:#x}"))),
    }
}
