//! Installing the network helper from the window (the ☰ menu's Network section, #70). The rpm
//! installs and starts it itself; elsewhere `sebwatch-net` sits beside the `sebwatch` binary.

use std::cell::Cell;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::{MainWindow, NetHelper};

/// How long the menu waits for a helper it just installed to answer.
const WAIT: Duration = Duration::from_secs(10);

thread_local! {
    /// When the last Enable or Update installed the helper, until it answers.
    static INSTALLED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// The helper beside this binary, when there is one to install.
pub fn bundled() -> Option<PathBuf> {
    let helper = std::env::current_exe().ok()?.with_file_name("sebwatch-net");
    helper.is_file().then_some(helper)
}

/// Offers the bundled helper (built with this app, so of its version) and installs it on Enable,
/// Try again or Update.
pub fn setup(window: &MainWindow) {
    let helper = window.global::<NetHelper>();
    if bundled().is_some() {
        helper.set_bundled(env!("CARGO_PKG_VERSION").into());
    }
    let weak = window.as_weak();
    helper.on_enable(move || {
        let window = weak.unwrap();
        let helper = window.global::<NetHelper>();
        helper.set_enabling(true);
        helper.set_error("".into());
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let result = enable();
            let _ = weak.upgrade_in_event_loop(move |window| {
                let helper = window.global::<NetHelper>();
                match result {
                    // Enabling until the new helper answers (`show`).
                    Ok(true) => INSTALLED.set(Some(Instant::now())),
                    Ok(false) => helper.set_enabling(false),
                    Err(e) => {
                        helper.set_enabling(false);
                        helper.set_error(e.into());
                    }
                }
            });
        });
    });
}

/// The helper that answered this refresh (`Snapshot::net`), for the menu.
pub fn show(window: &MainWindow, running: Option<&str>) {
    let helper = window.global::<NetHelper>();
    let running = running.unwrap_or_default();
    let bundled = helper.get_bundled();
    let outdated = !bundled.is_empty() && !running.is_empty() && older(running, &bundled);
    if let Some(at) = INSTALLED.get() {
        if !running.is_empty() && !outdated {
            INSTALLED.set(None);
            helper.set_enabling(false);
        } else if at.elapsed() > WAIT {
            INSTALLED.set(None);
            helper.set_enabling(false);
            helper.set_error("It was installed but doesn't answer.".into());
        }
    }
    helper.set_running(running.into());
    helper.set_outdated(outdated);
}

/// Whether version `a` is older than `b` ("0.2.1" < "0.10.0").
pub fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a) < parts(b)
}

/// Asks for the admin password (polkit) and installs the helper as a system service: true when
/// installed, false when the dialog was dismissed. Blocks until the dialog closes.
fn enable() -> Result<bool, String> {
    let helper = bundled().ok_or("The helper is missing.")?;
    // Root can't read the AppImage's FUSE mount: it runs a copy in this user's runtime folder.
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("There is no runtime folder.")?;
    let copy = PathBuf::from(dir).join("sebwatch-net-install");
    std::fs::copy(&helper, &copy).map_err(|e| format!("Copying it failed: {e}."))?;
    let status = Command::new("pkexec").arg(&copy).arg("--install").status();
    let _ = std::fs::remove_file(&copy);
    match status.map_err(|e| format!("pkexec: {e}."))?.code() {
        Some(0) => Ok(true),
        // pkexec: 126 for a dismissed dialog, 127 for refused authorisation or its own error.
        Some(126) => Ok(false),
        Some(127) => Err("Authorisation failed.".into()),
        _ => Err("Installing it failed.".into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions_compare_by_number() {
        assert!(super::older("0.2.1", "0.3.0"));
        assert!(super::older("0.9.0", "0.10.0"));
        assert!(!super::older("0.3.0", "0.3.0"));
        assert!(!super::older("1.0.0", "0.10.0"));
    }
}
