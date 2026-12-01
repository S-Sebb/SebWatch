//! Network and (on Windows) disk traffic per group and per process, as counted by the
//! `sebwatch-net` helper (Linux: BPF programs counting every non-loopback packet's bytes;
//! Windows: an ETW kernel session counting per-PID disk I/O and non-loopback TCP/UDP bytes).
//!
//! The protocol is OS-neutral, so every platform's helper speaks it: the helper answers each
//! connection with its cumulative byte counters, as text, and closes. A header line
//! `sebwatch-net 1 <helper version>`, then `generation <id>`, which changes when the counters
//! start over from zero, optional `capabilities disk`, then one line per key:
//! `group <id> <received> <sent>`, `process <pid> <group id> <received> <sent>` (the group its
//! sockets belong to; `0` when the helper counts by PID without groups), `disk <pid> <read>
//! <write>`, and optional `pid_gen <pid> <gen>` (monotonic per-PID generation incremented on PID
//! reuse); the last line is `end`, so a cut-off answer shows. The app turns two answers into
//! rates. A group's id is whatever the OS groups an app's processes by; on Linux, the cgroup
//! directory's inode number.

use std::collections::HashMap;
use std::hash::Hash;
use std::io;

/// The header's first words, protocol 1; the helper's version follows.
pub const HEADER: &str = "sebwatch-net 1 ";

/// Bytes received and sent (network), or read and written (disk).
pub type Bytes = (u64, u64);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counters {
    /// The helper's version, from the header.
    pub version: String,
    /// Changes when the counters start over from zero (Linux: the counter maps were made anew;
    /// Windows: the helper started a new ETW session).
    pub generation: Option<u64>,
    pub groups: HashMap<u64, Bytes>,
    /// Keyed by (group id, PID): a process moved to another group keeps its older sockets'
    /// traffic under the first.
    pub processes: HashMap<(u64, u32), Bytes>,
    /// Cumulative disk bytes read and written per PID, when the helper counts disk I/O (Windows
    /// ETW). `None` when the helper counts network only (Linux, which reads cgroup `io.stat`).
    pub disk: Option<HashMap<u32, Bytes>>,
    /// Per-PID lifetime generation (incremented when a PID is reused, e.g. on Windows ETW
    /// `Process Start`). Empty on Linux; omitted from wire output when empty.
    pub pid_gen: HashMap<u32, u64>,
    /// True when the client is reusing cached counters across a tolerated transient read failure;
    /// callers should keep the previous rate timestamp so recovery doesn't spike. Not on the wire.
    pub cached: bool,
}

impl Counters {
    pub fn format(&self) -> String {
        let mut text = format!("{HEADER}{}\n", self.version);
        if let Some(generation) = self.generation {
            text += &format!("generation {generation}\n");
        }
        if self.disk.is_some() {
            text += "capabilities disk\n";
        }
        for (id, (rx, tx)) in &self.groups {
            text += &format!("group {id} {rx} {tx}\n");
        }
        for ((group, pid), (rx, tx)) in &self.processes {
            text += &format!("process {pid} {group} {rx} {tx}\n");
        }
        if let Some(disk) = &self.disk {
            for (pid, (read, write)) in disk {
                text += &format!("disk {pid} {read} {write}\n");
            }
        }
        for (pid, generation) in &self.pid_gen {
            text += &format!("pid_gen {pid} {generation}\n");
        }
        text + "end\n"
    }

    /// Parses a complete framed answer from the helper: requires the protocol-1 header with a
    /// non-empty helper version and a trailing `end` line, so an empty or truncated reply fails.
    pub fn parse_complete(text: &str) -> io::Result<Counters> {
        let version = text.lines().next().and_then(|l| l.strip_prefix(HEADER));
        let complete = text.ends_with("\nend\n") || text.ends_with("\r\nend\r\n");
        if version.is_none_or(|v| v.trim().is_empty()) || !complete {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "no answer from the helper",
            ));
        }
        Ok(Self::parse(text))
    }

    /// Lines it doesn't know are skipped, so a newer helper can add some.
    pub fn parse(text: &str) -> Counters {
        let mut counters = Counters::default();
        for line in text.lines() {
            if let Some(version) = line.strip_prefix(HEADER) {
                counters.version = version.trim().to_string();
                continue;
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            let number = |i: usize| words.get(i).and_then(|w| w.parse::<u64>().ok());
            match (words.first(), words.len()) {
                (Some(&"generation"), 2) => counters.generation = number(1),
                (Some(&"capabilities"), n) if n >= 2 => {
                    if words[1..].contains(&"disk") {
                        counters.disk.get_or_insert_default();
                    }
                }
                (Some(&"group"), 4) => {
                    if let (Some(id), Some(rx), Some(tx)) = (number(1), number(2), number(3)) {
                        counters.groups.insert(id, (rx, tx));
                    }
                }
                (Some(&"process"), 5) => {
                    let pid = words[1].parse::<u32>().ok();
                    if let (Some(pid), Some(group), Some(rx), Some(tx)) =
                        (pid, number(2), number(3), number(4))
                    {
                        counters.processes.insert((group, pid), (rx, tx));
                    }
                }
                (Some(&"disk"), 4) => {
                    let pid = words[1].parse::<u32>().ok();
                    if let (Some(pid), Some(read), Some(write)) = (pid, number(2), number(3)) {
                        counters
                            .disk
                            .get_or_insert_default()
                            .insert(pid, (read, write));
                    }
                }
                (Some(&"pid_gen"), 3) => {
                    let pid = words[1].parse::<u32>().ok();
                    if let (Some(pid), Some(generation)) = (pid, number(2)) {
                        counters.pid_gen.insert(pid, generation);
                    }
                }
                _ => {}
            }
        }
        counters
    }
}

/// Bytes per second received and sent over `secs`, for the keys in `cur`. A key new since `prev`
/// counts from zero, so `prev` must be a whole answer from the same generation (else pass `cur`
/// itself: everything shows zero). A counter that went down counts as zero.
pub fn rates<K: Eq + Hash + Copy>(
    prev: &HashMap<K, Bytes>,
    cur: &HashMap<K, Bytes>,
    secs: f64,
) -> HashMap<K, (f64, f64)> {
    cur.iter()
        .map(|(key, &(rx, tx))| {
            let (rx0, tx0) = prev.get(key).copied().unwrap_or_default();
            let rate = if secs > 0.0 {
                (
                    rx.saturating_sub(rx0) as f64 / secs,
                    tx.saturating_sub(tx0) as f64 / secs,
                )
            } else {
                (0.0, 0.0)
            };
            (*key, rate)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_round_trip_and_skip_unknown_lines() {
        let counters = Counters {
            version: "0.3.0".into(),
            generation: Some(42),
            groups: HashMap::from([(4026, (10, 20)), (7, (0, 1))]),
            processes: HashMap::from([((4026, 1234), (5, 6))]),
            disk: None,
            pid_gen: HashMap::new(),
            cached: false,
        };
        let text = counters.format();
        assert!(text.ends_with("\nend\n"));
        assert!(!text.contains("capabilities"));
        assert!(!text.contains("disk "));
        assert!(!text.contains("pid_gen "));
        let text = text + "future 1 2 3\ngroup x 1 2\nprocess 9 1 2\ndisk bad 1 2\npid_gen x 1\n";
        assert_eq!(Counters::parse(&text), counters);
        // Protocol 12 isn't protocol 1.
        assert_eq!(Counters::parse("sebwatch-net 12 0.9.0\n").version, "");
    }

    #[test]
    fn disk_and_pid_gen_round_trip_including_idle_helper() {
        let with_disk = Counters {
            version: "0.3.0".into(),
            generation: Some(9),
            groups: HashMap::new(),
            processes: HashMap::from([((0, 420), (100, 200))]),
            disk: Some(HashMap::from([(420, (4096, 8192)), (512, (0, 512))])),
            pid_gen: HashMap::from([(420, 7), (512, 12)]),
            cached: false,
        };
        let text = with_disk.format();
        assert_eq!(Counters::parse_complete(&text).unwrap(), with_disk);

        // An idle disk-capable helper with zero disk events so far still preserves `Some(empty)`.
        let idle = Counters {
            version: "0.3.0".into(),
            generation: Some(1),
            groups: HashMap::new(),
            processes: HashMap::new(),
            disk: Some(HashMap::new()),
            pid_gen: HashMap::new(),
            cached: false,
        };
        let text = idle.format();
        assert_eq!(Counters::parse_complete(&text).unwrap(), idle);

        // `disk` lines without a `capabilities disk` header still populate `Some(...)`.
        let bare = "sebwatch-net 1 0.3.0\ndisk 77 10 20\nend\n";
        let parsed = Counters::parse_complete(bare).unwrap();
        assert_eq!(parsed.disk, Some(HashMap::from([(77, (10, 20))])));
    }

    #[test]
    fn parse_complete_rejects_missing_header_or_truncated_reply() {
        assert!(Counters::parse_complete("").is_err());
        assert!(Counters::parse_complete("sebwatch-net 1 \nend\n").is_err());
        assert!(Counters::parse_complete("sebwatch-net 1 0.3.0\nprocess 1 0 1 2\n").is_err());
        assert!(Counters::parse_complete("sebwatch-net 2 0.3.0\nend\n").is_err());
        assert!(Counters::parse_complete("sebwatch-net 1 0.3.0\r\nend\r\n").is_ok());
    }

    #[test]
    fn rates_per_second_with_new_keys_from_zero_and_reset_keys_at_zero() {
        let prev = HashMap::from([(1, (1000, 500)), (2, (9000, 9000))]);
        let cur = HashMap::from([(1, (3000, 1500)), (2, (100, 9500)), (3, (7000, 7000))]);
        let rates = rates(&prev, &cur, 2.0);
        assert_eq!(rates[&1], (1000.0, 500.0));
        // Received went down: zero, while sent still counts.
        assert_eq!(rates[&2], (0.0, 250.0));
        // New since the last answer: a one-off transfer in between still shows.
        assert_eq!(rates[&3], (3500.0, 3500.0));
        assert_eq!(rates.len(), 3);
        assert_eq!(super::rates(&prev, &cur, 0.0)[&1], (0.0, 0.0));
    }
}
