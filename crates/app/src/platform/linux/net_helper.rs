//! The network helper on Linux: the rpm installs and starts it itself; elsewhere `sebwatch-net`
//! sits beside the `sebwatch` binary and is installed as a system service through polkit.

use std::path::{Path, PathBuf};
use std::process::Command;

use sebwatch_core::linux::net;

/// The helper beside this binary, when there is one to install: not where the rpm owns the
/// helper (its `--install` refuses).
pub fn bundled() -> Option<PathBuf> {
    if Path::new(net::PACKAGED).exists() {
        return None;
    }
    let helper = std::env::current_exe().ok()?.with_file_name("sebwatch-net");
    helper.is_file().then_some(helper)
}

/// The version of the helper answering, if one does.
pub fn version() -> Option<String> {
    net::read(Path::new(net::SOCKET)).ok().map(|c| c.version)
}

/// Asks for the admin password (polkit) and installs the helper as a system service: true when
/// installed, false when the dialog was dismissed. Blocks until the dialog closes. An error is
/// a few words for the menu's status line; the details go to stderr.
pub fn install() -> Result<bool, String> {
    let helper = bundled().ok_or("Helper missing")?;
    // Root can't read the AppImage's FUSE mount: it runs a copy in this user's runtime folder.
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("No runtime folder")?;
    let copy = PathBuf::from(dir).join("sebwatch-net-install");
    std::fs::copy(&helper, &copy).map_err(|e| {
        eprintln!("sebwatch: copying the network helper: {e}");
        "Copy failed"
    })?;
    let status = Command::new("pkexec").arg(&copy).arg("--install").status();
    let _ = std::fs::remove_file(&copy);
    let status = status.map_err(|e| {
        eprintln!("sebwatch: pkexec: {e}");
        "No pkexec"
    })?;
    match status.code() {
        Some(0) => Ok(true),
        // pkexec: 126 for a dismissed dialog, 127 for refused authorisation or its own error.
        Some(126) => Ok(false),
        Some(127) => Err("Not authorised".into()),
        _ => Err("Install failed".into()),
    }
}
