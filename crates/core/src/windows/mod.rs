//! Windows: only the shape so far. Every reading is unsupported or empty until its reader lands:
//! apps and processes (#115), memory (#116), CPU and disk (#117), GPUs (#118), network and
//! per-app disk through the ETW helper (#124).

use std::io;
use std::path::Path;
use std::time::Duration;

use crate::disk::{Folder, Mount, Progress, Space};
use crate::host::Host;
use crate::model::{
    AppName, CLOSED_APPS, Capabilities, CpuIoSample, GroupKey, Igpu, Labels, MemorySnapshot,
    Nvidia, ProcessRow, ProcessSample, SERVICE_ICON, Totals, Zswap,
};
use crate::net;

pub struct Windows;

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "not read on Windows yet")
}

impl Host for Windows {
    const LABELS: Labels = Labels {
        swap: "Page file",
        compressed: "Compressed memory",
        file_cache: "File cache",
        kernel: "Kernel, drivers and unattributed",
        closed_apps: CLOSED_APPS,
    };

    fn new() -> Self {
        Self
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            splits_by_app: false,
        }
    }

    fn memory(&mut self) -> io::Result<MemorySnapshot> {
        Err(unsupported())
    }

    fn totals(&mut self) -> io::Result<Totals> {
        Err(unsupported())
    }

    fn swap(&mut self) -> (u64, u64) {
        (0, 0)
    }

    fn zswap(&mut self) -> Option<Zswap> {
        None
    }

    fn pressure(&mut self) -> Option<f64> {
        None
    }

    fn cpu_io<'a>(&mut self, _groups: impl IntoIterator<Item = &'a GroupKey>) -> CpuIoSample {
        CpuIoSample::new()
    }

    fn pids(&self, _group: &GroupKey) -> Vec<u32> {
        Vec::new()
    }

    fn main_process(&self, _pid: u32) -> Option<String> {
        None
    }

    fn identify(&mut self, group: &GroupKey, _main_process: Option<&str>) -> AppName {
        AppName {
            name: group.name().into(),
            icon: SERVICE_ICON.into(),
            agents: false,
            detail: None,
        }
    }

    fn processes(&mut self, _groups: &[GroupKey], _prev: &ProcessSample) -> ProcessSample {
        ProcessSample::new()
    }

    fn started_at(&self, _process: &ProcessRow) -> Option<u64> {
        None
    }

    fn owner(&mut self, _process: &ProcessRow) -> Option<String> {
        None
    }

    fn nvidia(&mut self, _window: Duration) -> Option<Nvidia> {
        None
    }

    fn igpu(&mut self) -> Option<Igpu> {
        None
    }

    fn net(&mut self) -> io::Result<net::Counters> {
        Err(unsupported())
    }

    fn net_id(&self, _group: &GroupKey) -> Option<u64> {
        None
    }

    fn mounts() -> Vec<Mount> {
        Vec::new()
    }

    fn scan(_root: &Path, _progress: &Progress) -> Option<(Folder, Space)> {
        None
    }
}
