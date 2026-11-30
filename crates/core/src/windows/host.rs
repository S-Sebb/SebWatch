//! The Windows [`Host`]: it keeps the last process table and its grouping, and what doesn't change
//! while a process runs (its image path and package) by PID and start.

use std::collections::HashMap;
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

use super::apps::{self, Extra, Service};
use super::naming;
use super::ntprocess::{self, NtProcess};

pub struct Windows {
    /// Drive letters and their devices, for image paths.
    devices: Vec<(String, String)>,
    /// By PID and start.
    known: HashMap<(u32, u64), Known>,
    services: HashMap<u32, Vec<Service>>,
    table: Vec<NtProcess>,
    groups: HashMap<u32, GroupKey>,
    /// Names and icons read from programs' files and packages, which don't change.
    names: HashMap<GroupKey, AppName>,
}

/// What doesn't change while a process runs.
struct Known {
    path: Option<String>,
    /// Its Store package as (family, full name).
    package: Option<(String, String)>,
    /// Its image is a windowed program.
    windowed: bool,
}

impl Windows {
    /// Reads the process table again and groups it into apps.
    pub fn refresh(&mut self) -> io::Result<()> {
        self.table = ntprocess::read()?;
        self.services = apps::services();
        let live: std::collections::HashSet<_> =
            self.table.iter().map(|p| (p.pid, p.create_time)).collect();
        self.known.retain(|k, _| live.contains(k));
        let mut extra = HashMap::new();
        // Drives are read again at most once a refresh, when a path names a device none
        // stands for: a drive mounted since.
        let mut devices_read = false;
        for p in &self.table {
            let key = (p.pid, p.create_time);
            if !self.known.contains_key(&key) {
                let nt = ntprocess::nt_image_path(p.pid);
                let mut path = nt.as_ref().map(|nt| ntprocess::dos_path(nt, &self.devices));
                if path.as_ref().is_some_and(|p| p.starts_with(r"\Device\")) && !devices_read {
                    self.devices = ntprocess::devices();
                    devices_read = true;
                    path = nt.as_ref().map(|nt| ntprocess::dos_path(nt, &self.devices));
                }
                let package = naming::package_of(p.pid);
                let windowed = path.as_deref().is_some_and(windowed);
                self.known.insert(
                    key,
                    Known {
                        path,
                        package,
                        windowed,
                    },
                );
            }
            let known = &self.known[&key];
            extra.insert(
                p.pid,
                Extra {
                    services: self
                        .services
                        .get(&p.pid)
                        .map(|s| s.iter().map(|s| s.name.clone()).collect())
                        .unwrap_or_default(),
                    package: known.package.as_ref().map(|(family, _)| family.clone()),
                    path: known.path.clone(),
                    windowed: known.windowed,
                },
            );
        }
        self.groups = apps::group(&self.table, &extra);
        Ok(())
    }

    /// The last table read.
    pub fn table(&self) -> &[NtProcess] {
        &self.table
    }

    /// The group of each process in [`Windows::table`] but the kernel's, by PID.
    pub fn groups(&self) -> &HashMap<u32, GroupKey> {
        &self.groups
    }

    /// The group's processes, oldest first: the first is the one that started the app.
    fn members(&self, group: &GroupKey) -> Vec<&NtProcess> {
        let mut members: Vec<_> = self
            .table
            .iter()
            .filter(|p| self.groups.get(&p.pid) == Some(group))
            .collect();
        members.sort_by_key(|p| p.create_time);
        members
    }

    /// The group's name and icon, and whether they came from what the system says about it (its
    /// program's path or its package) and can be kept. A service's are never kept: its "+N
    /// services" changes as the services in its process start and stop.
    fn name(&self, group: &GroupKey) -> (AppName, bool) {
        let key = group.as_os_str().to_string_lossy();
        let members = self.members(group);
        let known = |p: &&NtProcess| self.known.get(&(p.pid, p.create_time));
        let app = |name: String, icon: String, detail| AppName {
            name,
            icon,
            agents: false,
            detail,
        };
        if let Some(service) = key.strip_prefix("svc:") {
            // The process that runs it, and every service there.
            let running = members.iter().find_map(|p| {
                self.services
                    .get(&p.pid)
                    .filter(|s| s.iter().any(|s| s.name == service))
            });
            let name = running
                .and_then(|s| s.iter().find(|s| s.name == service))
                .map_or(service.to_string(), |s| {
                    naming::service_name(&s.name, &s.display_name)
                });
            let detail = running.and_then(|s| naming::more_services(s.len()));
            return (app(name, SERVICE_ICON.into(), detail), false);
        }
        if let Some(family) = key.strip_prefix("pkg:") {
            let full = members
                .iter()
                .find_map(|p| known(p)?.package.as_ref().map(|(_, full)| full.clone()));
            let (name, logo) = full.as_deref().map_or((None, None), naming::package_name);
            let identity = family.split('_').next().unwrap_or(family);
            let named = app(
                name.unwrap_or_else(|| identity.into()),
                logo.map_or(SERVICE_ICON.into(), |l| l.to_string_lossy().into_owned()),
                None,
            );
            return (named, full.is_some());
        }
        // A program: its path as the system spells it, from the process that started it.
        let path = members.first().and_then(|p| known(p)?.path.clone());
        match path.filter(|p| p.contains('\\')) {
            Some(path) => (app(naming::exe_name(&path), path.clone(), None), true),
            // No file to read (System's children, a process gone): the key's image name.
            None => {
                let image = key.trim_start_matches("exe:");
                let named = app(
                    naming::program_name(image, None, None),
                    SERVICE_ICON.into(),
                    None,
                );
                (named, false)
            }
        }
    }
}

/// Whether the program at `path` is windowed, from its header; false where it can't be read.
fn windowed(path: &str) -> bool {
    use std::io::Read;
    let mut head = Vec::with_capacity(4096);
    let read = std::fs::File::open(path).and_then(|f| f.take(4096).read_to_end(&mut head));
    read.is_ok() && apps::windowed(&head) == Some(true)
}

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
        Self {
            devices: ntprocess::devices(),
            known: HashMap::new(),
            services: HashMap::new(),
            table: Vec::new(),
            groups: HashMap::new(),
            names: HashMap::new(),
        }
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

    fn pids(&self, group: &GroupKey) -> Vec<u32> {
        self.members(group).iter().map(|p| p.pid).collect()
    }

    fn main_process(&self, pid: u32) -> Option<String> {
        Some(self.table.iter().find(|p| p.pid == pid)?.name.clone())
    }

    /// From the group alone: its key names the service, package or program.
    fn identify(&mut self, group: &GroupKey, _main_process: Option<&str>) -> AppName {
        if let Some(name) = self.names.get(group) {
            return name.clone();
        }
        let (name, keep) = self.name(group);
        if keep {
            self.names.insert(group.clone(), name.clone());
        }
        name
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

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, name: &str) -> NtProcess {
        NtProcess {
            pid,
            parent: 0,
            session: 0,
            create_time: u64::from(pid),
            name: name.into(),
            private_working_set: 0,
            working_set: 0,
            private_bytes: 0,
            cpu_time: 0,
            read_bytes: 0,
            write_bytes: 0,
            other_bytes: 0,
        }
    }

    fn service(name: &str, display_name: &str) -> Service {
        Service {
            name: name.into(),
            display_name: display_name.into(),
        }
    }

    #[test]
    fn names_follow_services_and_paths_learnt_later() {
        let mut host = Windows::new();
        let (svc, exe) = (GroupKey::from("svc:BITS"), GroupKey::from("exe:cmd.exe"));
        host.table = vec![process(10, "svchost.exe"), process(20, "cmd.exe")];
        host.groups = HashMap::from([(10, svc.clone()), (20, exe.clone())]);
        host.services = HashMap::from([(
            10,
            vec![service("BITS", "Background Intelligent Transfer Service")],
        )]);
        let first = host.identify(&svc, None);
        assert_eq!(first.detail, None);

        // A service starts in the same process.
        host.services
            .get_mut(&10)
            .unwrap()
            .push(service("wuauserv", "Windows Update"));
        assert_eq!(
            host.identify(&svc, None).detail.as_deref(),
            Some("+1 service")
        );

        // Named from the process's name until its path is known, then from its file.
        assert_eq!(host.identify(&exe, None).name, "cmd");
        host.known.insert(
            (20, 20),
            Known {
                path: Some(r"C:\Windows\System32\cmd.exe".into()),
                package: None,
                windowed: false,
            },
        );
        let named = host.identify(&exe, None);
        assert_ne!(named.name, "cmd");
        assert_eq!(named.icon, r"C:\Windows\System32\cmd.exe");
    }
}
