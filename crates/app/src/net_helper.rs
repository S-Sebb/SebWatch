//! Installing the network helper from the window (the ☰ menu's Network section, #70). The rpm
//! installs and starts it itself; elsewhere `sebwatch-net` sits beside the `sebwatch` binary.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sebwatch_core::linux::net;
use slint::ComponentHandle;

use crate::{MainWindow, NetHelper};

/// How long the menu waits for a helper it just installed to answer.
const WAIT: Duration = Duration::from_secs(10);

/// The helper beside this binary, when there is one to install: not where the rpm owns the
/// helper (its `--install` refuses).
pub fn bundled() -> Option<PathBuf> {
    if Path::new(net::PACKAGED).exists() {
        return None;
    }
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
        // Installs, then waits for the new helper itself: the table's refreshes stop while
        // SebWatch is paused.
        std::thread::spawn(move || {
            let result = enable().and_then(|installed| match installed {
                true => answering(env!("CARGO_PKG_VERSION")).map(Some),
                false => Ok(None),
            });
            let _ = weak.upgrade_in_event_loop(move |window| {
                let helper = window.global::<NetHelper>();
                helper.set_enabling(false);
                match result {
                    Ok(Some(version)) => {
                        helper.set_running(version.into());
                        helper.set_outdated(false);
                    }
                    Ok(None) => {}
                    Err(e) => helper.set_error(e.into()),
                }
            });
        });
    });
}

/// The helper that answered this refresh (`Snapshot::net`), for the menu.
pub fn show(window: &MainWindow, running: Option<&str>) {
    let helper = window.global::<NetHelper>();
    let running = running.unwrap_or_default();
    let outdated = outdated(running, &helper.get_bundled());
    if error_settled(running, outdated, helper.get_enabling()) {
        helper.set_error("".into());
    }
    helper.set_outdated(outdated);
    helper.set_running(running.into());
}

/// Whether the helper answering is older than the bundled one (empty: none of either).
fn outdated(running: &str, bundled: &str) -> bool {
    !bundled.is_empty() && !running.is_empty() && older(running, bundled)
}

/// Whether a failure shown in the menu is over: a helper that answered late ("Not answering")
/// or was installed some other way is up to date, so Try again would only reinstall it.
fn error_settled(running: &str, outdated: bool, enabling: bool) -> bool {
    !running.is_empty() && !outdated && !enabling
}

/// Whether version `a` is older than `b` ("0.2.1" < "0.10.0").
pub fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a) < parts(b)
}

/// The version of the helper answering once it is `version` or newer, within `WAIT`.
fn answering(version: &str) -> Result<String, String> {
    let start = Instant::now();
    while start.elapsed() < WAIT {
        if let Ok(counters) = net::read(Path::new(net::SOCKET))
            && !older(&counters.version, version)
        {
            return Ok(counters.version);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("Not answering".into())
}

/// Asks for the admin password (polkit) and installs the helper as a system service: true when
/// installed, false when the dialog was dismissed. Blocks until the dialog closes. An error is
/// a few words for the menu's status line; the details go to stderr.
fn enable() -> Result<bool, String> {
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

#[cfg(test)]
mod tests {
    #[test]
    fn versions_compare_by_number() {
        assert!(super::older("0.2.1", "0.3.0"));
        assert!(super::older("0.9.0", "0.10.0"));
        assert!(!super::older("0.3.0", "0.3.0"));
        assert!(!super::older("1.0.0", "0.10.0"));
    }

    #[test]
    fn a_helper_answering_late_clears_not_answering() {
        // "Not answering" after 10 s, then the new helper answers on a later refresh.
        assert!(super::error_settled(
            "0.3.0",
            super::outdated("0.3.0", "0.3.0"),
            false
        ));
        // Still none, still old, or still installing: the failure stands.
        assert!(!super::error_settled("", false, false));
        assert!(!super::error_settled(
            "0.2.1",
            super::outdated("0.2.1", "0.3.0"),
            false
        ));
        assert!(!super::error_settled("0.3.0", false, true));
    }
}
