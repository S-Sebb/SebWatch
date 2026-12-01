//! `sebwatch-net`: privileged counter helper for SebWatch.
//!
//! - **Linux**: started by `sebwatch-net.socket` with `CAP_BPF` and `CAP_NET_ADMIN`, attaches its
//!   BPF programs (`bpf.rs`; pinned, so they stay attached after it exits), answers each
//!   connection with `sebwatch_core::net::Counters`, and exits after a minute without one.
//!   - `sebwatch-net --socket <path>`: listens on `path` itself instead (tests).
//!   - `sebwatch-net --install` / `--uninstall`, as root: copies itself to `/usr/local/libexec`
//!     and installs and starts the systemd units, or removes them and detaches the programs.
//!   - `sebwatch-net --detach`, as root: detaches the programs (tests).
//!
//! - **Windows**: runs as the `SebWatchHelper` Windows Service (`StartServiceCtrlDispatcherW`),
//!   collecting per-PID disk I/O (`DiskIo`) and non-loopback TCP/UDP (`TcpIp` / `UdpIp`) byte
//!   counts from a dedicated kernel ETW session (`SebWatchETW`) and serving cumulative counters
//!   over `\\.\pipe\sebwatch-net`.
//!   - `sebwatch-net --console`: runs in the foreground on the default pipe (tests / debugging).
//!   - `sebwatch-net --pipe <name>`: runs in the foreground on `\\.\pipe\<name>` (tests).

#[cfg(target_os = "linux")]
mod bpf;
#[cfg(any(windows, test))]
mod etw;
#[cfg(target_os = "linux")]
mod helper;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    helper::main()
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows::main()
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() -> std::process::ExitCode {
    eprintln!("sebwatch-net: unsupported platform");
    std::process::ExitCode::FAILURE
}
