//! CPU by app and each app's processes, from the process table. A process's CPU time is exact
//! (kernel plus user time), but a group's isn't a counter: processes come and go. So each
//! process's increase since the last table, matched by PID and start, is added to its group's
//! running total, which only grows while the group has processes. The whole system's CPU is
//! `GetSystemTimes`' busy time and its disk use PDH's `PhysicalDisk(_Total)` byte counts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::time::Duration;

use super::ntprocess::NtProcess;
use crate::model::{CpuIo, CpuIoSample, DiskCounter, GroupKey, Process, ProcessSample};

/// The groups' running CPU totals.
#[derive(Default)]
pub struct Cpu {
    /// Each process's CPU time in the last table, 100 ns, by PID and start.
    seen: HashMap<(u32, u64), u64>,
    /// Each group's CPU time since it was first seen, 100 ns.
    groups: HashMap<GroupKey, u64>,
}

impl Cpu {
    /// Adds each process's CPU time since the last table to its group's total. A process that
    /// wasn't in the last table started since, so all its time counts. What a process used
    /// between the last table and its exit is lost. A group with no process left is dropped.
    pub fn update(&mut self, table: &[NtProcess], groups: &HashMap<u32, GroupKey>) {
        let mut seen = HashMap::with_capacity(table.len());
        let mut live = HashSet::new();
        for p in table {
            let key = (p.pid, p.create_time);
            if let Some(group) = groups.get(&p.pid) {
                let before = self.seen.get(&key).copied().unwrap_or(0);
                *self.groups.entry(group.clone()).or_default() += p.cpu_time.saturating_sub(before);
                live.insert(group);
            }
            seen.insert(key, p.cpu_time);
        }
        self.seen = seen;
        self.groups.retain(|g, _| live.contains(g));
    }

    /// The totals of `keys` that have processes, without disk counters.
    pub fn sample<'a>(&self, keys: impl IntoIterator<Item = &'a GroupKey>) -> CpuIoSample {
        keys.into_iter()
            .filter_map(|g| {
                let time = self.groups.get(g)?;
                Some((g.clone(), cpu_io(*time, None)))
            })
            .collect()
    }
}

/// Counters from a CPU time in 100 ns.
pub fn cpu_io(time: u64, io: Option<(u64, u64)>) -> CpuIo {
    CpuIo {
        usage_usec: time / 10,
        io,
    }
}

/// The processes of each of `keys` in `table`; a group without any is left out. `path` gives
/// a process's image path, shown in place of its command line.
pub fn processes(
    table: &[NtProcess],
    groups: &HashMap<u32, GroupKey>,
    keys: &[GroupKey],
    path: impl Fn(&NtProcess) -> Option<String>,
) -> ProcessSample {
    let mut sample = ProcessSample::new();
    for p in table {
        let Some(group) = groups.get(&p.pid).filter(|g| keys.contains(g)) else {
            continue;
        };
        sample.entry(group.clone()).or_default().push(Process {
            pid: p.pid,
            name: p.name.clone(),
            // As the app's RAM is summed, so the rows add up to it.
            ram: Some(p.private_working_set),
            swap: None,
            unreadable: None,
            args: path(p).into_iter().collect(),
            owner: None,
            short_name: p.name.clone(),
            cpu_time: Duration::from_nanos(p.cpu_time.saturating_mul(100)),
            start: p.create_time,
        });
    }
    sample
}

/// One PDH reading of `\PhysicalDisk(*)`: the `_Total` sum (only when both `_Total` channels were
/// validly read) and each physical disk apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSample {
    pub total: Option<(u64, u64)>,
    pub disks: Vec<DiskCounter>,
}

/// Turns raw `(instance, bytes)` arrays from `\PhysicalDisk(*)\Disk Read/Write Bytes/sec` into
/// `_Total` and per-physical-disk counters, sorted with `C:` first then by disk number.
///
/// Only instances whose read AND write channels were both validly read are kept, so a partial
/// PDH collect never defaults one side to `0` or substitutes a smaller partial sum for `_Total`.
pub fn parse_pdh_disks(reads: &[(String, i64)], writes: &[(String, i64)]) -> Option<DiskSample> {
    let mut by_instance: BTreeMap<String, (Option<u64>, Option<u64>)> = BTreeMap::new();
    for (name, v) in reads {
        by_instance.entry(name.clone()).or_default().0 = Some((*v).max(0) as u64);
    }
    for (name, v) in writes {
        by_instance.entry(name.clone()).or_default().1 = Some((*v).max(0) as u64);
    }
    let total = by_instance
        .remove("_Total")
        .and_then(|(r, w)| Some((r?, w?)));
    let mut disks: Vec<DiskCounter> = by_instance
        .into_iter()
        .filter_map(|(id, (r, w))| {
            let (read_bytes, write_bytes) = (r?, w?);
            let label = parse_pdh_disk_label(&id);
            Some(DiskCounter {
                id,
                label,
                read_bytes,
                write_bytes,
            })
        })
        .collect();
    if total.is_none() && disks.is_empty() {
        return None;
    }
    disks.sort_by_key(|d| {
        let is_c = d.label.eq_ignore_ascii_case("C:");
        let idx =
            d.id.split_whitespace()
                .next()
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(u32::MAX);
        (!is_c, idx, d.id.clone())
    });
    Some(DiskSample { total, disks })
}

/// Extracts a clean short label from a PDH `PhysicalDisk` instance name:
/// `"0 C:"` -> `"C:"`, `"1 D: E:"` -> `"D:"`, `"2"` -> `"Disk 2"`.
pub fn parse_pdh_disk_label(instance: &str) -> String {
    let mut parts = instance.split_whitespace();
    let Some(first) = parts.next() else {
        return "Disk".into();
    };
    let rest: Vec<&str> = parts.collect();
    if let Some(&c) = rest.iter().find(|p| p.eq_ignore_ascii_case("C:")) {
        return c.to_ascii_uppercase();
    }
    if let Some(&drive) = rest
        .iter()
        .find(|p| p.len() == 2 && p.ends_with(':') && p.as_bytes()[0].is_ascii_alphabetic())
    {
        return drive.to_ascii_uppercase();
    }
    if let Some(&other) = rest.first() {
        return other.to_string();
    }
    if first.bytes().all(|b| b.is_ascii_digit()) {
        format!("Disk {first}")
    } else {
        first.to_string()
    }
}

/// The disk counters to use this reading: `read` if it worked, else the last that did, so a
/// failed reading shows no disk use for one refresh rather than the next one jumping by every
/// byte since boot. None until one works.
pub fn disk_or_last(
    read: io::Result<(u64, u64)>,
    last: &mut Option<(u64, u64)>,
) -> Option<(u64, u64)> {
    if let Ok(read) = read {
        *last = Some(read);
    }
    *last
}

/// Seconds since the Unix epoch of a FILETIME (100 ns since 1601).
pub fn unix_seconds(filetime: u64) -> u64 {
    (filetime / 10_000_000).saturating_sub(11_644_473_600)
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use std::io;

    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    use crate::windows::pdh::Query;

    /// Every CPU's busy time since boot, 100 ns: kernel plus user time less idle time, so
    /// interrupts and the kernel's own work count too.
    pub fn busy() -> io::Result<u64> {
        let mut t = [FILETIME::default(); 3];
        let [idle, kernel, user] = &mut t;
        // SAFETY: each pointer is to a FILETIME the call writes.
        if unsafe { GetSystemTimes(idle, kernel, user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let [idle, kernel, user] =
            t.map(|f| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime));
        Ok((kernel + user).saturating_sub(idle))
    }

    /// The query of every physical disk's bytes read and written since boot, read raw: a byte
    /// count's raw value is its running total.
    pub fn disk_query() -> io::Result<Query> {
        Query::new(&[
            r"\PhysicalDisk(*)\Disk Read Bytes/sec",
            r"\PhysicalDisk(*)\Disk Write Bytes/sec",
        ])
    }

    /// Bytes read and written, `_Total` and per physical disk, now.
    pub fn disk_sample(query: &mut Query) -> io::Result<super::DiskSample> {
        query.collect()?;
        let reads = query.raw_values(0)?;
        let writes = query.raw_values(1)?;
        super::parse_pdh_disks(&reads, &writes)
            .ok_or_else(|| io::Error::other("PDH PhysicalDisk(*): no valid instances"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounting;

    fn process(pid: u32, start: u64, cpu_time: u64, ram: u64) -> NtProcess {
        NtProcess {
            pid,
            parent: 1,
            session: 1,
            create_time: start,
            threads: 1,
            exited: false,
            name: format!("p{pid}.exe"),
            private_working_set: ram,
            working_set: ram,
            private_bytes: 0,
            cpu_time,
            read_bytes: 0,
            write_bytes: 0,
            other_bytes: 0,
        }
    }

    #[test]
    fn a_group_keeps_its_processes_use_as_they_come_and_go() {
        let (app, other) = (GroupKey::from("exe:app.exe"), GroupKey::from("exe:b.exe"));
        let groups = HashMap::from([(10, app.clone()), (11, app.clone()), (20, other.clone())]);
        let mut cpu = Cpu::default();
        let read = |cpu: &Cpu| cpu.sample([&app, &other]);
        cpu.update(
            &[process(10, 1, 1_000_000, 0), process(20, 1, 50, 0)],
            &groups,
        );
        let first = read(&cpu);

        // 10 exits; 11 starts and has used 20 µs; PID 20 is reused by a process that has used
        // 30 µs.
        cpu.update(&[process(11, 5, 200, 0), process(20, 6, 300, 0)], &groups);
        let second = read(&cpu);
        let rates = accounting::rates(&first, &second, Duration::from_secs(1));
        // Summing the table per group would give 1 000 000 → 200: a drop, counted as none.
        assert!((rates[&app].cpu_cores - 20e-6).abs() < 1e-12);
        assert!((rates[&other].cpu_cores - 30e-6).abs() < 1e-12);

        // A group with no process left is dropped, and starts again from its processes' time.
        cpu.update(&[process(20, 6, 300, 0)], &groups);
        assert_eq!(read(&cpu).keys().collect::<Vec<_>>(), [&other]);
        cpu.update(&[process(11, 9, 70, 0), process(20, 6, 300, 0)], &groups);
        assert_eq!(read(&cpu)[&app].usage_usec, 7);
    }

    #[test]
    fn an_apps_processes_sum_to_its_ram_and_show_their_cpu() {
        let app = GroupKey::from("exe:app.exe");
        let groups = HashMap::from([(10, app.clone()), (11, app.clone()), (20, "exe:b".into())]);
        let before = [process(10, 1, 1_000, 300), process(11, 2, 0, 200)];
        let after = [
            process(10, 1, 5_001_000, 300),
            process(11, 2, 0, 200),
            process(20, 3, 9, 50),
        ];
        let path = |p: &NtProcess| (p.pid == 10).then(|| r"C:\app\app.exe".to_string());
        let prev = processes(&before, &groups, std::slice::from_ref(&app), path);
        let cur = processes(&after, &groups, std::slice::from_ref(&app), path);
        let drill = accounting::drill_down(500, &prev, &cur, Duration::from_secs(1));
        assert_eq!((drill.not_attributed, drill.over_charge), (0, 0));
        let rows: Vec<_> = drill.groups[0]
            .processes
            .iter()
            .map(|p| (p.pid, p.ram, p.cpu_cores, p.args.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                (10, Some(300), 0.5, vec![r"C:\app\app.exe".to_string()]),
                (11, Some(200), 0.0, vec![])
            ]
        );
    }

    #[test]
    fn a_failed_disk_reading_shows_no_use_rather_than_a_jump() {
        let mut last = None;
        let mut whole = |read: io::Result<(u64, u64)>| {
            let io = disk_or_last(read, &mut last);
            CpuIoSample::from([(GroupKey::default(), cpu_io(0, io))])
        };
        let failed = || Err(io::Error::other("invalid data"));
        assert_eq!(whole(failed())[&GroupKey::default()].io, None);
        let samples = [
            whole(Ok((1 << 40, 1 << 40))),
            whole(failed()),
            whole(Ok((1 << 40, (1 << 40) + 4096))),
        ];
        let disk: Vec<_> = samples
            .windows(2)
            .map(|w| {
                accounting::rates(&w[0], &w[1], Duration::from_secs(1))[&GroupKey::default()].io
            })
            .collect();
        assert_eq!(disk, [Some((0.0, 0.0)), Some((0.0, 4096.0))]);
    }

    #[test]
    fn filetimes_become_unix_seconds() {
        // 2026-11-30 00:00:00 UTC.
        assert_eq!(unix_seconds(134_404_704_000_000_000), 1_795_996_800);
    }

    #[test]
    fn parses_pdh_physical_disk_instances_and_labels() {
        let reads = vec![
            ("_Total".into(), 900),
            ("1 D: E:".into(), 200),
            ("0 C:".into(), 600),
            ("2".into(), 100),
        ];
        let writes = vec![
            ("_Total".into(), 450),
            ("1 D: E:".into(), 50),
            ("0 C:".into(), 300),
            ("2".into(), 100),
        ];
        let sample = parse_pdh_disks(&reads, &writes).unwrap();
        assert_eq!(sample.total, Some((900, 450)));
        assert_eq!(
            sample.disks,
            [
                DiskCounter {
                    id: "0 C:".into(),
                    label: "C:".into(),
                    read_bytes: 600,
                    write_bytes: 300,
                },
                DiskCounter {
                    id: "1 D: E:".into(),
                    label: "D:".into(),
                    read_bytes: 200,
                    write_bytes: 50,
                },
                DiskCounter {
                    id: "2".into(),
                    label: "Disk 2".into(),
                    read_bytes: 100,
                    write_bytes: 100,
                },
            ]
        );
        // C: sorts first even when it has a higher disk index; absent `_Total` stays None rather
        // than substituting a sum of individual disks.
        let reordered = parse_pdh_disks(
            &[("0 D:".into(), 10), ("1 C:".into(), 20)],
            &[("0 D:".into(), 1), ("1 C:".into(), 2)],
        )
        .unwrap();
        assert_eq!(reordered.total, None);
        assert_eq!(reordered.disks[0].label, "C:");
        assert_eq!(reordered.disks[1].label, "D:");

        // Partial instance or partial `_Total` missing either channel is omitted so baselines stay
        // clean and un-skewed.
        let partial = parse_pdh_disks(
            &[
                ("_Total".into(), 999),
                ("0 C:".into(), 100),
                ("1 D:".into(), 50),
            ],
            &[("0 C:".into(), 200), ("2 E:".into(), 75)],
        )
        .unwrap();
        assert_eq!(partial.disks.len(), 1);
        assert_eq!(partial.disks[0].label, "C:");
        assert_eq!(partial.total, None);
    }
}
