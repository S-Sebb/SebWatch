use std::sync::atomic::{AtomicBool, Ordering};

use slint::{ComponentHandle, RenderingState, SetRenderingNotifierError};

use crate::MainWindow;

/// Sets `shown` and calls `on_shown` after each frame. A minimised or hidden window draws none
/// (Wayland reports no minimised state, but stops frames).
pub fn watch(
    window: &MainWindow,
    shown: impl AsRef<AtomicBool> + 'static,
    mut on_shown: impl FnMut() + 'static,
) -> Result<(), SetRenderingNotifierError> {
    window.window().set_rendering_notifier(move |state, _| {
        if let RenderingState::AfterRendering = state {
            shown.as_ref().store(true, Ordering::Relaxed);
            on_shown();
        }
    })
}

/// Whether a frame was drawn since the last call.
pub fn take(shown: &AtomicBool) -> bool {
    shown.swap(false, Ordering::Relaxed)
}
