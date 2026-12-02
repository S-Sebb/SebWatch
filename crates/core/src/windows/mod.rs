//! Windows: apps are built from the process table (`ntprocess`), grouped by service, Store
//! package or process tree (`apps`) and named from version info and package manifests
//! (`naming`). A [`GroupKey`](crate::model::GroupKey) is `svc:<service>`, `pkg:<package family>` or `exe:<image path>`.
//! The parsing and grouping are plain Rust, built and tested on every OS; what calls Windows is
//! built only there. Memory by app is in `memory`, GPUs in `gpu`, both through PDH (`pdh`); CPU
//! and processes in `cpu`; per-app and per-process disk and network traffic via the `SebWatchHelper`
//! ETW service in `net`.

pub mod apps;
pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod memory;
pub mod naming;
pub mod net;
pub mod ntprocess;

#[cfg(windows)]
mod host;
#[cfg(windows)]
mod pdh;
#[cfg(windows)]
pub use host::Windows;
