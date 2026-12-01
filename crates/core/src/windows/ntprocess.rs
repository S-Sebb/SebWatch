//! The process table from `NtQuerySystemInformation(SystemProcessInformation)`: every process
//! of every session in one call, with no handle and no privilege. The buffer's layout is x64's
//! `SYSTEM_PROCESS_INFORMATION` (ntdll's, not in the public headers); [`parse`] reads it from
//! bytes, so a recorded buffer tests it on any OS. Image paths come from class 88
//! (`SystemProcessIdInformation`), which answers for processes a plain user can't open, as NT
//! paths that [`dos_path`] maps to drive letters.

use std::io;

/// One process as the table gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtProcess {
    pub pid: u32,
    /// The process that started it; it may have exited and its PID been reused since.
    pub parent: u32,
    /// 0 for services.
    pub session: u32,
    /// FILETIME, 100 ns since 1601: with `pid`, tells a reused PID from the process seen before.
    pub create_time: u64,
    /// Its threads: none once it has exited, though a live process can have none too.
    pub threads: u32,
    /// It has exited, and only a handle someone holds keeps it listed: checked by [`read`]
    /// for each process without threads; false in a parsed table.
    pub exited: bool,
    /// The image's file name (`chrome.exe`), or a name the kernel gives (`System`, `Registry`).
    pub name: String,
    /// Bytes of its working set no other process shares.
    pub private_working_set: u64,
    /// Bytes of its working set, shared pages included.
    pub working_set: u64,
    /// Private committed bytes (`PagefileUsage`).
    pub private_bytes: u64,
    /// User plus kernel time, 100 ns.
    pub cpu_time: u64,
    /// Bytes read, written and otherwise moved by its I/O calls: files, but also pipes and
    /// network.
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub other_bytes: u64,
}

/// `SystemProcessInformation`.
pub const PROCESS_INFORMATION: i32 = 5;
/// `SystemProcessIdInformation`.
pub const PROCESS_ID_INFORMATION: i32 = 88;

/// Every process in `buf`, a `SystemProcessInformation` buffer the system filled at address
/// `base` (its `ImageName`s point into it by address). An error where an entry or name lies
/// outside the buffer.
pub fn parse(buf: &[u8], base: u64) -> io::Result<Vec<NtProcess>> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    let mut processes = Vec::new();
    let mut at = 0usize;
    loop {
        let entry = buf
            .get(at..at + ENTRY_SIZE)
            .ok_or_else(|| bad("entry past the buffer"))?;
        let u32_at = |o: usize| u32::from_le_bytes(entry[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_le_bytes(entry[o..o + 8].try_into().unwrap());

        let name_len = usize::from(u16::from_le_bytes([entry[0x38], entry[0x39]]));
        let name_ptr = u64_at(0x40);
        let name = if name_len == 0 || name_ptr == 0 {
            String::new()
        } else {
            let start = name_ptr
                .checked_sub(base)
                .and_then(|o| usize::try_from(o).ok())
                .ok_or_else(|| bad("name outside the buffer"))?;
            let bytes = buf
                .get(start..start + name_len)
                .ok_or_else(|| bad("name outside the buffer"))?;
            let units: Vec<u16> = bytes
                .as_chunks()
                .0
                .iter()
                .map(|&c| u16::from_le_bytes(c))
                .collect();
            String::from_utf16_lossy(&units)
        };
        processes.push(NtProcess {
            pid: u64_at(0x50) as u32,
            parent: u64_at(0x58) as u32,
            session: u32_at(0x64),
            create_time: u64_at(0x20),
            threads: u32_at(0x04),
            exited: false,
            name,
            private_working_set: u64_at(0x08),
            working_set: u64_at(0x90),
            private_bytes: u64_at(0xB8),
            cpu_time: u64_at(0x28) + u64_at(0x30),
            read_bytes: u64_at(0xE8),
            write_bytes: u64_at(0xF0),
            other_bytes: u64_at(0xF8),
        });
        match u32_at(0) as usize {
            0 => return Ok(processes),
            next => at += next,
        }
    }
}

/// `SYSTEM_PROCESS_INFORMATION` on x64, without the thread entries that follow it.
const ENTRY_SIZE: usize = 0x100;

/// `nt` (`\Device\HarddiskVolume3\Windows\explorer.exe`) with its device replaced by the drive
/// letter `devices` maps it to (`C:\Windows\explorer.exe`); a network path as `\\server\share…`;
/// else unchanged. `devices` pairs a drive (`C:`) with its device (`\Device\HarddiskVolume3`).
pub fn dos_path(nt: &str, devices: &[(String, String)]) -> String {
    for (drive, device) in devices {
        if let Some(rest) = strip_prefix_ignore_case(nt, device)
            && rest.starts_with('\\')
        {
            return format!("{drive}{rest}");
        }
    }
    match strip_prefix_ignore_case(nt, r"\Device\Mup\") {
        Some(rest) => format!(r"\\{rest}"),
        None => nt.to_string(),
    }
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use std::io;

    use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    };

    use super::{NtProcess, PROCESS_ID_INFORMATION, PROCESS_INFORMATION, parse};

    /// The live table, with each exited process still listed marked.
    pub fn read() -> io::Result<Vec<NtProcess>> {
        let (buf, base) = read_raw()?;
        let mut table = parse(&buf, base)?;
        for p in table.iter_mut().filter(|p| p.threads == 0) {
            p.exited = exited(p.pid, p.create_time);
        }
        Ok(table)
    }

    /// Whether the process listed as `pid`, created at `start`, has exited; false where it
    /// can't be opened.
    fn exited(pid: u32, start: u64) -> bool {
        // SAFETY: opened for querying and waiting only; closed below.
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return false;
        }
        // SAFETY: plain data, filled by the call.
        let mut times: [FILETIME; 4] = unsafe { std::mem::zeroed() };
        let [created, exit, kernel, user] = &mut times;
        // SAFETY: an open process handle and four times to fill.
        let ok = unsafe { GetProcessTimes(handle, created, exit, kernel, user) } != 0;
        let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
        // SAFETY: an open process handle, signalled once the process has exited.
        let gone =
            ok && created == start && unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
        // SAFETY: opened above.
        unsafe { CloseHandle(handle) };
        gone
    }

    /// The raw table and the address it was filled at (for recording fixtures).
    pub fn read_raw() -> io::Result<(Vec<u8>, u64)> {
        // 8-byte aligned, as the entries' 64-bit fields need; grown to what the call asks.
        let mut words = vec![0u64; 64 * 1024];
        loop {
            let size = (words.len() * 8) as u32;
            let mut needed = 0u32;
            // SAFETY: the buffer is `size` bytes and the call writes at most that many.
            let status = unsafe {
                NtQuerySystemInformation(
                    PROCESS_INFORMATION,
                    words.as_mut_ptr().cast(),
                    size,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                // Processes may start between this call and the next: leave room.
                words.resize((needed as usize + 64 * 1024) / 8, 0);
                continue;
            }
            if status < 0 {
                return Err(io::Error::other(format!(
                    "NtQuerySystemInformation: {status:#x}"
                )));
            }
            let base = words.as_ptr() as u64;
            let bytes = words[..(needed as usize).div_ceil(8)]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            return Ok((bytes, base));
        }
    }

    /// `SYSTEM_PROCESS_ID_INFORMATION`.
    #[repr(C)]
    struct ProcessIdInformation {
        pid: usize,
        image_name: UNICODE_STRING,
    }

    /// The NT path of process `pid`'s image (`\Device\HarddiskVolume3\…`), from class 88; None
    /// for processes without one (`System`, `Secure System`).
    pub fn nt_image_path(pid: u32) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        loop {
            let mut info = ProcessIdInformation {
                pid: pid as usize,
                image_name: UNICODE_STRING {
                    Length: 0,
                    MaximumLength: (buf.len() * 2) as u16,
                    Buffer: buf.as_mut_ptr(),
                },
            };
            // SAFETY: `info` is the struct class 88 takes; its buffer holds `MaximumLength`
            // bytes.
            let status = unsafe {
                NtQuerySystemInformation(
                    PROCESS_ID_INFORMATION,
                    (&raw mut info).cast(),
                    size_of::<ProcessIdInformation>() as u32,
                    std::ptr::null_mut(),
                )
            };
            // Too small: MaximumLength now holds the size it needs.
            if status == STATUS_INFO_LENGTH_MISMATCH && buf.len() < 16 * 1024 {
                buf.resize(usize::from(info.image_name.MaximumLength) / 2 + 1, 0);
                continue;
            }
            let len = usize::from(info.image_name.Length) / 2;
            return (status >= 0 && len > 0).then(|| String::from_utf16_lossy(&buf[..len]));
        }
    }

    /// Each drive letter (`C:`) and the device it stands for, for [`super::dos_path`].
    pub fn devices() -> Vec<(String, String)> {
        // SAFETY: no preconditions.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .filter_map(|i| {
                let drive = format!("{}:", char::from(b'A' + i));
                let name: Vec<u16> = drive.encode_utf16().chain([0]).collect();
                let mut target = vec![0u16; 1024];
                // SAFETY: `name` ends in NUL; `target` holds the count given.
                let n = unsafe {
                    QueryDosDeviceW(name.as_ptr(), target.as_mut_ptr(), target.len() as u32)
                };
                // The first of the NUL-separated targets.
                let first = target[..n as usize].split(|&c| c == 0).next()?;
                (!first.is_empty()).then(|| (drive, String::from_utf16_lossy(first)))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table recorded on `windows-latest` (Windows Server 2025): 8 bytes of the buffer's
    /// address, little-endian, then the buffer.
    fn fixture() -> Vec<NtProcess> {
        let raw = include_bytes!("../../tests/fixtures/windows/process-table.bin");
        let base = u64::from_le_bytes(raw[..8].try_into().unwrap());
        parse(&raw[8..], base).unwrap()
    }

    #[test]
    fn reads_a_recorded_table() {
        let table = fixture();
        assert!(table.len() > 50, "{} processes", table.len());

        // The idle process, then the kernel's.
        assert_eq!((table[0].pid, table[0].name.as_str()), (0, ""));
        let system = table.iter().find(|p| p.pid == 4).unwrap();
        assert_eq!(system.name, "System");
        assert_eq!(system.session, 0);
        assert!(system.threads > 10, "{system:?}");

        // Every PID once; names and parents that make sense.
        let mut pids: Vec<u32> = table.iter().map(|p| p.pid).collect();
        pids.sort();
        pids.dedup();
        assert_eq!(pids.len(), table.len());
        let services = table.iter().find(|p| p.name == "services.exe").unwrap();
        let wininit = table.iter().find(|p| p.pid == services.parent).unwrap();
        assert_eq!(wininit.name, "wininit.exe");
        assert!(wininit.create_time <= services.create_time);
        let hosts: Vec<_> = table.iter().filter(|p| p.name == "svchost.exe").collect();
        assert!(hosts.len() > 10);
        // Every service host is the service manager's; most run in session 0, per-user ones
        // in the user's.
        assert!(hosts.iter().all(|h| h.parent == services.pid));
        assert!(hosts.iter().filter(|h| h.session == 0).count() > 10);

        // Sizes: private within the whole working set, in bytes not pages.
        for p in &table[1..] {
            assert!(p.private_working_set <= p.working_set, "{p:?}");
        }
        assert!(services.working_set > 1 << 20 && services.working_set < 1 << 30);
        assert!(services.cpu_time > 0);
    }

    #[test]
    fn refuses_a_name_outside_the_buffer() {
        let raw = include_bytes!("../../tests/fixtures/windows/process-table.bin");
        let base = u64::from_le_bytes(raw[..8].try_into().unwrap());
        assert!(parse(&raw[8..], base + (1 << 20)).is_err());
        assert!(parse(&raw[8..64], base).is_err());
    }

    #[test]
    fn maps_nt_paths_to_drives() {
        let devices = [
            ("C:".to_string(), r"\Device\HarddiskVolume3".to_string()),
            ("D:".to_string(), r"\Device\HarddiskVolume1".to_string()),
        ];
        let dos = |nt| dos_path(nt, &devices);
        assert_eq!(
            dos(r"\Device\HarddiskVolume3\Windows\explorer.exe"),
            r"C:\Windows\explorer.exe"
        );
        // Volume1 is not a prefix of Volume12's paths.
        assert_eq!(
            dos(r"\Device\HarddiskVolume12\x.exe"),
            r"\Device\HarddiskVolume12\x.exe"
        );
        assert_eq!(dos(r"\device\harddiskvolume1\a.exe"), r"D:\a.exe");
        assert_eq!(
            dos(r"\Device\Mup\server\share\a.exe"),
            r"\\server\share\a.exe"
        );
    }
}
