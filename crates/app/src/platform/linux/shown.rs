use slint::{ComponentHandle, RenderingState, SetRenderingNotifierError};

use crate::MainWindow;

/// Calls `shown` after each frame. A minimised or hidden window draws none (Wayland reports no
/// minimised state, but stops frames).
pub fn watch(
    window: &MainWindow,
    mut shown: impl FnMut() + 'static,
) -> Result<(), SetRenderingNotifierError> {
    window.window().set_rendering_notifier(move |state, _| {
        if let RenderingState::AfterRendering = state {
            shown();
        }
    })
}
