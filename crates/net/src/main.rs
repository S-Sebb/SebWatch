//! `sebwatch-net`: counts network traffic per cgroup and per process for SebWatch.
//!
//! Started by `sebwatch-net.socket` with CAP_BPF and CAP_NET_ADMIN, it attaches its BPF programs
//! (`bpf.rs`; pinned, so they stay attached after it exits), answers each connection with the
//! counters (`sebwatch_core::net`) and exits after a minute without one.
//!
//! - `sebwatch-net --socket <path>`: listens on `path` itself instead (tests).
//! - `sebwatch-net --install` / `--uninstall`, as root: copies itself to /usr/local/libexec and
//!   installs and starts the systemd units, or removes them and detaches the programs. The
//!   AppImage's Enable runs it; the rpm installs its own copy instead.
//! - `sebwatch-net --detach`, as root: detaches the programs (tests).

mod bpf;

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Duration;

use sebwatch_core::net::Counters;

const IDLE: Duration = Duration::from_secs(60);
const SERVICE: &str = include_str!("../../../packaging/sebwatch-net.service");
const SOCKET_UNIT: &str = include_str!("../../../packaging/sebwatch-net.socket");
const INSTALLED: &str = "/usr/local/libexec/sebwatch-net";
const UNITS: &str = "/etc/systemd/system";
/// The rpm's socket unit: with it, the package owns the helper.
const PACKAGED: &str = "/usr/lib/systemd/system/sebwatch-net.socket";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => activated().and_then(serve),
        ["--socket", path] => own_socket(Path::new(path)).and_then(serve),
        ["--install"] => install(),
        ["--uninstall"] => uninstall(),
        ["--detach"] => bpf::detach(),
        _ => Err(io::Error::other(
            "usage: sebwatch-net [--socket <path> | --install | --uninstall | --detach]",
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sebwatch-net: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The socket systemd passed (`sd_listen_fds`: fd 3).
fn activated() -> io::Result<UnixListener> {
    let ours = std::env::var("LISTEN_PID").ok() == Some(std::process::id().to_string());
    if !ours || std::env::var("LISTEN_FDS").ok().as_deref() != Some("1") {
        return Err(io::Error::other(
            "not started by sebwatch-net.socket (try --socket <path>)",
        ));
    }
    // SAFETY: systemd hands us fd 3 as our listening socket and nothing else owns it.
    Ok(unsafe { UnixListener::from_raw_fd(3) })
}

fn own_socket(path: &Path) -> io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

fn serve(listener: UnixListener) -> io::Result<()> {
    let counter = bpf::Counter::start(Path::new("/sys/fs/cgroup"))?;
    loop {
        let mut poll = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, IDLE.as_millis() as i32) };
        if ready == 0 {
            return Ok(());
        }
        if ready < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        // One failed connection (the client gave up, or no descriptors to spare) doesn't end it.
        let Ok((mut stream, _)) = listener.accept() else {
            continue;
        };
        // Processes first: a packet counted in between then shows in its group, not only its
        // process (the app raises a group to its processes' sum for what still slips through).
        let processes = counter.processes()?.into_iter().collect();
        let counters = Counters {
            version: Some(env!("CARGO_PKG_VERSION").into()),
            generation: Some(counter.generation()?),
            groups: counter.groups()?.into_iter().collect::<HashMap<_, _>>(),
            processes,
        };
        // The socket is open to every user: one that stops reading mustn't stall the others.
        // A client that went away is no reason to stop either.
        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
        let _ = stream.write_all(counters.format().as_bytes());
    }
}

fn systemctl(args: &[&str]) -> io::Result<()> {
    let status = Command::new("systemctl").args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "systemctl {} failed",
            args.join(" ")
        )))
    }
}

fn install() -> io::Result<()> {
    if Path::new(PACKAGED).exists() {
        return Err(io::Error::other(
            "the sebwatch package already installs the helper",
        ));
    }
    let exe = std::fs::read("/proc/self/exe")?;
    std::fs::create_dir_all("/usr/local/libexec")?;
    let temp = format!("{INSTALLED}.new");
    std::fs::write(&temp, exe)?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&temp, INSTALLED)?;
    let service = SERVICE.replace("/usr/libexec/sebwatch-net", INSTALLED);
    std::fs::write(format!("{UNITS}/sebwatch-net.service"), service)?;
    std::fs::write(format!("{UNITS}/sebwatch-net.socket"), SOCKET_UNIT)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "sebwatch-net.socket"])?;
    // Updating: a running older helper makes way; the next connection starts this one.
    systemctl(&["stop", "sebwatch-net.service"])
}

fn uninstall() -> io::Result<()> {
    let _ = systemctl(&["disable", "--now", "sebwatch-net.socket"]);
    let _ = systemctl(&["stop", "sebwatch-net.service"]);
    for path in [
        format!("{UNITS}/sebwatch-net.service"),
        format!("{UNITS}/sebwatch-net.socket"),
        INSTALLED.to_string(),
    ] {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    systemctl(&["daemon-reload"])?;
    bpf::detach()
}
