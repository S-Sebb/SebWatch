//! UI-free accounting for SebWatch. Everything here runs headless so tests need no display.
//!
//! [`model`] and [`accounting`] are the same on every platform; [`host::Host`] is what a platform
//! implements to read them, and [`host::Native`] is this build's.

pub mod accounting;
pub mod disk;
pub mod host;
pub mod model;
pub mod net;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(windows)]
pub mod windows;
