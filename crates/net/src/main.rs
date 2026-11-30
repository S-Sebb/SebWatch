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

#[cfg(target_os = "linux")]
mod bpf;
#[cfg(target_os = "linux")]
mod helper;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    helper::main()
}

/// Windows counts traffic with ETW in a helper of its own (#124).
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("sebwatch-net: Linux only");
    std::process::ExitCode::FAILURE
}
