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
use std::fs;
use std::hash::Hash;
use std::io::{self, Read};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// Where the helper's systemd socket unit listens.
pub const SOCKET: &str = "/run/sebwatch/net.sock";

/// The rpm's socket unit: with it, the package owns the helper, and the app neither installs
/// nor updates one.
pub const PACKAGED: &str = "/usr/lib/systemd/system/sebwatch-net.socket";

/// The header's first words, protocol 1; the helper's version follows.
const HEADER: &str = "sebwatch-net 1 ";

/// How long the app waits for the helper's answer. The first connection starts it, which loads
/// its programs.
const TIMEOUT: Duration = Duration::from_secs(1);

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

/// The helper's counters, or an error when it isn't installed or running. An answer without the
/// header and the helper's version (the service failed to start behind its socket) or the end
/// line (cut off) is an error too.
pub fn read(socket: &Path) -> io::Result<Counters> {
    let mut stream = connect(socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    let version = text.lines().next().and_then(|l| l.strip_prefix(HEADER));
    if version.is_none_or(|v| v.trim().is_empty()) || !text.ends_with("\nend\n") {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "no answer from the helper",
        ));
    }
    Ok(Counters::parse(&text))
}

/// Connects without waiting: a connect to a socket whose queue is full would block, and fails
/// instead.
fn connect(path: &Path) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: a zeroed sockaddr_un is valid; the path fits (checked) and stays NUL-terminated.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= addr.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket path too long",
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, &from) in addr.sun_path.iter_mut().zip(bytes) {
        *to = from as libc::c_char;
    }
    // SAFETY: plain socket calls on a descriptor we own from here on.
    unsafe {
        let fd = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        );
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = UnixStream::from_raw_fd(fd);
        let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
        if libc::connect(fd, &addr as *const _ as *const libc::sockaddr, len) < 0 {
            return Err(io::Error::last_os_error());
        }
        stream.set_nonblocking(false)?;
        Ok(stream)
    }
}

/// A cgroup's id, the key of its counters: its directory's inode number.
pub fn cgroup_id(dir: &Path) -> Option<u64> {
    fs::metadata(dir).ok().map(|m| m.ino())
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
