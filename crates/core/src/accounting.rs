//! The arithmetic every platform shares: rates from two samples one refresh apart, the
//! drill-down rows that add up to their app, and memory parts fitted to total RAM.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use crate::model::{CpuIoSample, DrillDown, GroupKey, GroupRows, ProcessRow, ProcessSample, Rates};

/// Memory parts read moments apart can claim more than `total`: the excess comes off `free`,
/// then `cache`, so the parts sum to `total` again. Returns `free` and `cache` fitted, and the
/// remainder of `total` after every part (0 where they claimed more). Should `rest` alone
/// exceed `total`, the parts still do: the sample is shown as read, the bar scaling it to fit.
pub fn fit_to_total(total: u64, free: u64, cache: u64, rest: u64) -> (u64, u64, u64) {
    let claimed = free + cache + rest;
    let excess = claimed.saturating_sub(total);
    let off_free = excess.min(free);
    let off_cache = (excess - off_free).min(cache);
    (
        free - off_free,
        cache - off_cache,
        total.saturating_sub(claimed),
    )
}

/// Rates per group over `elapsed`, for the groups in `cur`. A group that is new since `prev`
/// shows zero this round (disk unknown without counters): its counters hold its whole
/// lifetime, not the last interval. Groups that vanished are dropped. A counter that went down
/// (a key reused by a new group) counts as 0.
pub fn rates(
    prev: &CpuIoSample,
    cur: &CpuIoSample,
    elapsed: Duration,
) -> BTreeMap<GroupKey, Rates> {
    let secs = elapsed.as_secs_f64();
    cur.iter()
        .map(|(group, now)| {
            let rates = match prev.get(group) {
                Some(before) if secs > 0.0 => Rates {
                    cpu_cores: now.usage_usec.saturating_sub(before.usage_usec) as f64 / 1e6 / secs,
                    io: now.io.map(|(r, w)| match before.io {
                        Some((r0, w0)) => (
                            r.saturating_sub(r0) as f64 / secs,
                            w.saturating_sub(w0) as f64 / secs,
                        ),
                        // Disk counters appeared on this refresh (e.g. Windows ETW helper started):
                        // treat as the baseline so the cell shows 0 instead of n/a.
                        None => (0.0, 0.0),
                    }),
                },
                _ => Rates {
                    cpu_cores: 0.0,
                    io: now.io.map(|_| (0.0, 0.0)),
                },
            };
            (group.clone(), rates)
        })
        .collect()
}

/// Rows for the processes in `cur`, CPU over `elapsed` since `prev` (empty on the first read).
/// A process new since `prev`, or a PID reused by a new process, shows zero CPU this round;
/// a process that exited is dropped. `app_ram` is the app's [`crate::model::AppMemory::ram`].
pub fn drill_down(
    app_ram: u64,
    prev: &ProcessSample,
    cur: &ProcessSample,
    elapsed: Duration,
) -> DrillDown {
    let secs = elapsed.as_secs_f64();
    let mut groups: Vec<GroupRows> = cur
        .iter()
        .map(|(group, procs)| {
            // A group can hold thousands of processes: look them up, don't scan.
            let before: HashMap<(u32, u64), Duration> = prev
                .get(group)
                .into_iter()
                .flatten()
                .map(|b| ((b.pid, b.start), b.cpu_time))
                .collect();
            let mut processes: Vec<ProcessRow> = procs
                .iter()
                .map(|p| {
                    let cpu_cores = match before.get(&(p.pid, p.start)) {
                        Some(&then) if secs > 0.0 => {
                            p.cpu_time.saturating_sub(then).as_secs_f64() / secs
                        }
                        _ => 0.0,
                    };
                    ProcessRow {
                        pid: p.pid,
                        name: p.name.clone(),
                        ram: p.ram,
                        swap: p.swap,
                        unreadable: p.unreadable,
                        args: p.args.clone(),
                        owner: p.owner,
                        start: p.start,
                        cpu_cores,
                    }
                })
                .collect();
            processes.sort_by(|a, b| b.ram.cmp(&a.ram).then_with(|| a.pid.cmp(&b.pid)));
            GroupRows {
                group: group.clone(),
                ram: processes.iter().filter_map(|p| p.ram).sum(),
                swap: processes.iter().filter_map(|p| p.swap).sum(),
                cpu_cores: processes.iter().map(|p| p.cpu_cores).sum(),
                processes,
            }
        })
        .collect();
    groups.sort_by(|a, b| b.ram.cmp(&a.ram).then_with(|| a.group.cmp(&b.group)));
    let processes_ram: u64 = groups.iter().map(|g| g.ram).sum();
    DrillDown {
        groups,
        not_attributed: app_ram.saturating_sub(processes_ram),
        over_charge: processes_ram.saturating_sub(app_ram),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CpuIo;

    #[test]
    fn disk_appearing_on_an_existing_group_baselines_at_zero_instead_of_none() {
        let app = GroupKey::from("exe:app.exe");
        let prev = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 1_000_000,
                io: None,
            },
        )]);
        let cur = CpuIoSample::from([(
            app.clone(),
            CpuIo {
                usage_usec: 2_000_000,
                io: Some((50_000, 10_000)),
            },
        )]);
        let r = rates(&prev, &cur, Duration::from_secs(2));
        assert_eq!(r[&app].cpu_cores, 0.5);
        assert_eq!(r[&app].io, Some((0.0, 0.0)));
    }
}
