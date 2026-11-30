//! The Linux side of the network helper (`crates/net`): its socket, and the cgroup ids its
//! counters are keyed by.

use std::fs;
use std::io::{self, Read};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::net::{Counters, HEADER};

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
