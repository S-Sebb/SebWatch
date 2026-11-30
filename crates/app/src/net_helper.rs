//! Installing the network helper from the window (the AppImage's Enable chip, #70). The rpm
//! installs and starts it itself; elsewhere `sebwatch-net` sits beside the `sebwatch` binary.

use std::path::PathBuf;
use std::process::Command;

/// The helper beside this binary, when there is one to install.
pub fn bundled() -> Option<PathBuf> {
    let helper = std::env::current_exe().ok()?.with_file_name("sebwatch-net");
    helper.is_file().then_some(helper)
}

/// Asks for the admin password (polkit) and installs the helper as a system service; a
/// dismissed dialog is no error. Blocks until the dialog closes.
pub fn enable() -> Result<(), String> {
    let helper = bundled().ok_or("the helper is missing")?;
    // Root can't read the AppImage's FUSE mount: it runs a copy in this user's runtime folder.
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("no runtime folder")?;
    let copy = PathBuf::from(dir).join("sebwatch-net-install");
    std::fs::copy(&helper, &copy).map_err(|e| e.to_string())?;
    let status = Command::new("pkexec").arg(&copy).arg("--install").status();
    let _ = std::fs::remove_file(&copy);
    match status.map_err(|e| format!("pkexec: {e}"))?.code() {
        // pkexec: 126 for a dismissed dialog, 127 for refused authorisation or its own error.
        Some(0 | 126) => Ok(()),
        Some(127) => Err("authorisation failed".into()),
        _ => Err("installing it failed".into()),
    }
}
