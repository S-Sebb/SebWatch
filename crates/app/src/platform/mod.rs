//! What the app does its own way on each OS, beside the readings (`sebwatch_core::host`): ending
//! apps, one instance and the global shortcut (`shell`), the light/dark preference (`theme`),
//! where files go, icons, the clock and the network helper. Each platform has the same modules
//! with the same functions, so the rest of the app names `platform::…` without `cfg`.

pub mod shortcut;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
