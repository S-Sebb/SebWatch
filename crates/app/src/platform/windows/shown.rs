use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, SetRenderingNotifierError, Timer, TimerMode};

use crate::MainWindow;

/// How often it looks; under the refresh interval, so no reading is skipped.
const CHECK: Duration = Duration::from_millis(500);

thread_local! {
    static CHECKS: Timer = Timer::default();
}

/// Calls `shown` every half second while the window is shown and not minimised. Frames can't
/// tell: winit draws a minimised window on, and the software renderer has no frame notifier
/// (#110).
pub fn watch(
    window: &MainWindow,
    mut shown: impl FnMut() + 'static,
) -> Result<(), SetRenderingNotifierError> {
    let weak = window.as_weak();
    CHECKS.with(|checks| {
        checks.start(TimerMode::Repeated, CHECK, move || {
            let Some(window) = weak.upgrade() else { return };
            let window = window.window();
            let minimised = window.with_winit_window(|w| w.is_minimized()).flatten();
            if window.is_visible() && minimised != Some(true) {
                shown();
            }
        })
    });
    Ok(())
}
