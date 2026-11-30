//! Network traffic per group and per process, as counted by the `sebwatch-net` helper (its BPF
//! programs count every non-loopback packet's bytes).
//!
//! The protocol is meant to be OS-neutral, so another OS's helper can speak it: the helper
//! answers each connection with its cumulative byte counters, as text, and closes. A header line
//! `sebwatch-net 1 <helper version>`, then one line per key: `group <id> <received> <sent>` and
//! `process <pid> <group id> <received> <sent>` (the group its sockets belong to), and
//! `generation <id>`, which changes when the counters start over from zero; the last line is
//! `end`, so a cut-off answer shows. The app turns two answers into rates. A group's id is
//! whatever the OS groups an app's processes by; on Linux, the cgroup directory's inode number.

use std::collections::HashMap;
use std::hash::Hash;

/// The header's first words, protocol 1; the helper's version follows.
pub(crate) const HEADER: &str = "sebwatch-net 1 ";

/// Bytes received and sent.
pub type Bytes = (u64, u64);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counters {
    /// The helper's version, from the header.
    pub version: String,
    /// Changes when the counters start over from zero (Linux: the counter maps were made anew).
    pub generation: Option<u64>,
    pub groups: HashMap<u64, Bytes>,
    /// Keyed by (group id, PID): a process moved to another group keeps its older sockets'
    /// traffic under the first.
    pub processes: HashMap<(u64, u32), Bytes>,
}

impl Counters {
    pub fn format(&self) -> String {
        let mut text = format!("{HEADER}{}\n", self.version);
        if let Some(generation) = self.generation {
            text += &format!("generation {generation}\n");
        }
        for (id, (rx, tx)) in &self.groups {
            text += &format!("group {id} {rx} {tx}\n");
        }
        for ((group, pid), (rx, tx)) in &self.processes {
            text += &format!("process {pid} {group} {rx} {tx}\n");
        }
        text + "end\n"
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
        };
        let text = counters.format();
        assert!(text.ends_with("\nend\n"));
        let text = text + "future 1 2 3\ngroup x 1 2\nprocess 9 1 2\n";
        assert_eq!(Counters::parse(&text), counters);
        // Protocol 12 isn't protocol 1.
        assert_eq!(Counters::parse("sebwatch-net 12 0.9.0\n").version, "");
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
