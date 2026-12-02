//! Installing the network helper from the window (the ☰ menu's Network section, #70); how it
//! is found and installed is the platform's (`platform::net_helper`).

use std::cell::RefCell;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::i18n;
use crate::platform::net_helper::{bundled, install, version};
use crate::{MainWindow, NetHelper};

thread_local! {
    /// Canonical English error key shown in the Network section, re-translated on language switch.
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn translate_error(err: &str) -> String {
    match err {
        "Not answering" => i18n::pick("Not answering", "无响应").into(),
        "Helper missing" => i18n::pick("Helper missing", "缺少助手程序").into(),
        "No runtime folder" => i18n::pick("No runtime folder", "缺少运行时目录").into(),
        "Copy failed" => i18n::pick("Copy failed", "复制失败").into(),
        "No pkexec" => i18n::pick("No pkexec", "缺少 pkexec").into(),
        "Not authorised" => i18n::pick("Not authorised", "未授权").into(),
        "Install failed" => i18n::pick("Install failed", "安装失败").into(),
        other => other.into(),
    }
}

/// Re-renders any active Network helper error after a live language change.
pub fn refresh_language(window: &MainWindow) {
    LAST_ERROR.with_borrow(|err| {
        if let Some(err) = err {
            window
                .global::<NetHelper>()
                .set_error(translate_error(err).into());
        }
    });
}

/// How long the menu waits for a helper it just installed to answer.
const WAIT: Duration = Duration::from_secs(10);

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
        LAST_ERROR.with_borrow_mut(|e| *e = None);
        helper.set_error("".into());
        let weak = window.as_weak();
        // Installs, then waits for the new helper itself: the table's refreshes stop while
        // SebWatch is paused.
        std::thread::spawn(move || {
            let result = install().and_then(|installed| match installed {
                true => answering(env!("CARGO_PKG_VERSION")).map(Some),
                false => Ok(None),
            });
            let _ = weak.upgrade_in_event_loop(move |window| {
                let helper = window.global::<NetHelper>();
                helper.set_enabling(false);
                match result {
                    Ok(Some(version)) => {
                        LAST_ERROR.with_borrow_mut(|e| *e = None);
                        helper.set_running(version.into());
                        helper.set_outdated(false);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let shown = translate_error(&e);
                        LAST_ERROR.with_borrow_mut(|slot| *slot = Some(e));
                        helper.set_error(shown.into());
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
    let outdated = outdated(running, &helper.get_bundled());
    if error_settled(running, outdated, helper.get_enabling()) {
        LAST_ERROR.with_borrow_mut(|e| *e = None);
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

/// The version of the helper answering once it is `wanted` or newer, within `WAIT`.
fn answering(wanted: &str) -> Result<String, String> {
    let start = Instant::now();
    while start.elapsed() < WAIT {
        if let Some(running) = version()
            && !older(&running, wanted)
        {
            return Ok(running);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("Not answering".into())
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
