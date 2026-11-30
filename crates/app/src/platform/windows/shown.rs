use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, SetRenderingNotifierError, Timer, TimerMode};

use crate::MainWindow;

/// How often it looks.
const CHECK: Duration = Duration::from_millis(500);

thread_local! {
    static CHECKS: Timer = Timer::default();
}

/// Sets `shown` to whether the window is shown and not minimised, every half second, and calls
/// `on_shown` while it is. Frames can't tell: winit draws a minimised window on, and the software
/// renderer has no frame notifier (#110).
pub fn watch(
    window: &MainWindow,
    shown: impl AsRef<AtomicBool> + 'static,
    mut on_shown: impl FnMut() + 'static,
) -> Result<(), SetRenderingNotifierError> {
    let weak = window.as_weak();
    CHECKS.with(|checks| {
        checks.start(TimerMode::Repeated, CHECK, move || {
            let Some(window) = weak.upgrade() else { return };
            let window = window.window();
            let minimised = window.with_winit_window(|w| w.is_minimized()).flatten();
            if check(shown.as_ref(), window.is_visible(), minimised) {
                on_shown();
            }
        })
    });
    Ok(())
}

/// Records one check: shown unless hidden or minimised (`None`: winit can't tell).
fn check(shown: &AtomicBool, visible: bool, minimised: Option<bool>) -> bool {
    let now = visible && minimised != Some(true);
    shown.store(now, Ordering::Relaxed);
    now
}

/// Whether the window is shown now: the latest check, not any since the last call.
pub fn take(shown: &AtomicBool) -> bool {
    shown.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::{check, take};

    #[test]
    fn a_window_minimised_after_a_shown_check_reads_nothing() {
        let shown = AtomicBool::new(false);
        // Shown at one check, minimised at the next, both before the reader looks.
        check(&shown, true, Some(false));
        check(&shown, true, Some(true));
        assert!(!take(&shown));
        // Hidden, then shown again.
        check(&shown, false, None);
        assert!(!take(&shown));
        check(&shown, true, None);
        assert!(take(&shown));
        assert!(
            take(&shown),
            "a shown window stays shown until a check says otherwise"
        );
    }
}
