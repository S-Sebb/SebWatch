//! UI-free accounting for SebWatch. Everything here runs headless so tests need no display.

pub mod cgroup;
pub mod cpu_io;
pub mod disk;
pub mod drm;
pub mod memory;
pub mod naming;
pub mod net;
pub mod nvidia;
pub mod processes;
