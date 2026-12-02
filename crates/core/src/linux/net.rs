//! The Linux side of the network helper (`crates/net`): its socket, and the cgroup ids its
//! counters are keyed by.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::net::Counters;

/// Where the helper's systemd socket unit listens.
pub const SOCKET: &str = "/run/sebwatch/net.sock";

/// The rpm's socket unit: with it, the package owns the helper, and the app neither installs
/// nor updates one.
pub const PACKAGED: &str = "/usr/lib/systemd/system/sebwatch-net.socket";

/// How long the app waits for the helper's answer. The first connection starts it, which loads
/// its programs.
const TIMEOUT: Duration = Duration::from_secs(1);

/// The helper's counters, or an error when it isn't installed or running. An answer without the
/// header and the helper's version (the service failed to start behind its socket) or the end
/// line (cut off) is an error too.
pub fn read(socket: &Path) -> io::Result<Counters> {
    let mut stream = connect(socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    Counters::parse_complete(&text)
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

/// Per-interface cumulative `(rx_bytes, tx_bytes)` read from `/proc/net/dev` without requiring
/// the privileged helper.
///
/// Keeps non-loopback hardware NICs (those with `/sys/class/net/<iface>/device`) to avoid
/// double-counting virtual overlays (bridges, docker, veth, virbr, tun, wireguard). Falls back
/// to all non-`lo` interfaces when none have a `device` entry (e.g. inside a container or
/// paravirtualized VM). Returning per-interface counters lets callers subtract per interface so
/// hot-unplugging a NIC or falling back never injects a lifetime-counter spike.
pub fn system_net() -> Option<BTreeMap<String, (u64, u64)>> {
    read_system_net(Path::new("/proc/net/dev"), Path::new("/sys/class/net"))
}

fn read_system_net(
    proc_net_dev: &Path,
    sys_class_net: &Path,
) -> Option<BTreeMap<String, (u64, u64)>> {
    let text = fs::read_to_string(proc_net_dev).ok()?;
    let ifaces = parse_proc_net_dev(&text);
    Some(select_interfaces(
        &ifaces,
        |iface| sys_class_net.join(iface).join("device").exists(),
        |iface| {
            fs::read_to_string(sys_class_net.join(iface).join("ifindex"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
        },
    ))
}

/// Parses `/proc/net/dev` into `(interface_name, rx_bytes, tx_bytes)`.
pub(crate) fn parse_proc_net_dev(text: &str) -> Vec<(String, u64, u64)> {
    text.lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let iface = name.trim();
            if iface.is_empty() {
                return None;
            }
            let mut fields = rest.split_whitespace();
            let rx: u64 = fields.next()?.parse().ok()?;
            // Fields 1..=7: rx packets, errs, drop, fifo, frame, compressed, multicast.
            let tx: u64 = fields.nth(7)?.parse().ok()?;
            Some((iface.to_string(), rx, tx))
        })
        .collect()
}

/// Selects non-`lo` interfaces that satisfy `has_device` (physical NICs), falling back to all
/// non-`lo` interfaces if none satisfy `has_device`. Keys each interface with its `ifindex`
/// (`"{name}#{ifindex}"`) when readable so an interface name reused between polls starts a fresh
/// baseline rather than diffing against the old interface's counters.
fn select_interfaces(
    ifaces: &[(String, u64, u64)],
    has_device: impl Fn(&str) -> bool,
    ifindex: impl Fn(&str) -> Option<u32>,
) -> BTreeMap<String, (u64, u64)> {
    let non_lo: Vec<&(String, u64, u64)> =
        ifaces.iter().filter(|(name, _, _)| name != "lo").collect();
    let hw: Vec<&(String, u64, u64)> = non_lo
        .iter()
        .copied()
        .filter(|(name, _, _)| has_device(name))
        .collect();
    let chosen = if hw.is_empty() { non_lo } else { hw };
    chosen
        .into_iter()
        .map(|(name, rx, tx)| {
            let key = match ifindex(name) {
                Some(idx) => format!("{name}#{idx}"),
                None => name.clone(),
            };
            (key, (*rx, *tx))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_NET_DEV: &str = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 170221722451 64479135    0    0    0     0          0         0 170221722451 64479135    0    0    0     0       0          0
ens6f0np0:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0
ens6f1np1:12049392552022 9247869218    0 3375    0     0          0    312974 8655387251598 7641631549    0    0    0     0       0          0
wlp2s0:   500000    1000    0    0    0     0          0         0   200000     500    0    0    0     0       0          0
docker0:   99999      10    0    0    0     0          0         0    88888      10    0    0    0     0       0          0
tailscale0: 12345     20    0    0    0     0          0         0    54321      20    0    0    0     0       0          0
";

    #[test]
    fn parses_proc_net_dev_including_tight_colon_numbers() {
        let ifaces = parse_proc_net_dev(SAMPLE_NET_DEV);
        assert_eq!(ifaces.len(), 6);
        assert_eq!(ifaces[0], ("lo".into(), 170_221_722_451, 170_221_722_451));
        assert_eq!(
            ifaces[2],
            ("ens6f1np1".into(), 12_049_392_552_022, 8_655_387_251_598)
        );
        assert_eq!(ifaces[3], ("wlp2s0".into(), 500_000, 200_000));
    }

    #[test]
    fn prefers_hardware_interfaces_and_keys_by_ifindex() {
        let ifaces = parse_proc_net_dev(SAMPLE_NET_DEV);
        // Hardware NICs present: excludes lo, docker0, tailscale0; keys include ifindex when known.
        let selected = select_interfaces(
            &ifaces,
            |name| matches!(name, "ens6f0np0" | "ens6f1np1" | "wlp2s0"),
            |name| match name {
                "ens6f0np0" => Some(2),
                "ens6f1np1" => Some(3),
                // Missing ifindex falls back to plain interface name.
                _ => None,
            },
        );
        assert_eq!(
            selected,
            BTreeMap::from([
                ("ens6f0np0#2".into(), (0, 0)),
                (
                    "ens6f1np1#3".into(),
                    (12_049_392_552_022, 8_655_387_251_598)
                ),
                ("wlp2s0".into(), (500_000, 200_000)),
            ])
        );

        // Reusing an interface name with a new ifindex produces a distinct key.
        let recreated = select_interfaces(&ifaces, |name| name == "ens6f1np1", |_| Some(9));
        assert!(recreated.contains_key("ens6f1np1#9"));
        assert!(!recreated.contains_key("ens6f1np1#3"));

        // Container/VM with no `/sys/class/net/<iface>/device`: falls back to all non-lo.
        let fallback = select_interfaces(&ifaces, |_| false, |_| None);
        assert_eq!(fallback.len(), 5);
        assert!(!fallback.contains_key("lo"));
        assert_eq!(fallback["docker0"], (99_999, 88_888));
        assert_eq!(fallback["tailscale0"], (12_345, 54_321));
    }
}
