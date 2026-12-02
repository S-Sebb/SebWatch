//! What the window shows, in bytes and rates, and how it becomes the Slint view model.
//! Filled from `live.rs` (sebwatch-core) in the app and from `sample.rs` in tests and screenshots.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use slint::{ModelRc, SharedString, VecModel};

use crate::ending::Endable;
use crate::history::{History, Measure};
use crate::i18n;
use crate::icons::Icons;
use crate::{
    Bar, InfoRow, Row, RowKind, Segment, SegmentKind, SegmentPart, SwapHolder, SwapInfo, TableKey,
    Tile,
};
use sebwatch_core::host::{Host, Native};
use sebwatch_core::model::{Capabilities, GroupKey, Labels, Zswap};

/// The names of the rows whose sources differ by platform.
pub(crate) const LABELS: Labels = <Native as Host>::LABELS;

/// Apps each bar names; the rest are its "Other apps".
const NAMED: usize = 5;
/// Series colours: the RAM bar's five apps and three for the swap, VRAM and Intel or AMD GPU
/// bars' own top apps.
const SERIES: usize = 8;
/// Segments at least this share of their bar also show their size inside, where it fits.
/// About 58 px at the default window width, room for "16.6 GB".
const LABELLED: f32 = 0.075;
/// Apps listed before the "N more apps" fold.
const LISTED: usize = 11;
/// Apps the swap popup lists under "Most in swap".
const MOST_IN_SWAP: usize = 3;

pub struct Snapshot {
    /// When it was read, for the tiles' graphs.
    pub taken: Instant,
    pub ram_total: u64,
    /// Swap's size and its use as the system counts it; None when it couldn't be read, and
    /// then its bar and line are hidden.
    pub swap: Option<(u64, u64)>,
    /// What the system reads by app; the rest is hidden.
    pub capabilities: Capabilities,
    /// Commit charge and commit limit, where the system has them (Windows).
    pub commit: Option<(u64, u64)>,
    /// Compressed pages no app is charged for.
    pub zswap_pool: u64,
    pub file_cache: u64,
    /// The part of `file_cache` in reclaimable kernel caches.
    pub kernel_caches: u64,
    pub kernel: u64,
    /// Parts of `kernel` the system names, for its tooltip.
    pub kernel_parts: Vec<(&'static str, u64)>,
    pub free: u64,
    /// Sorted by RAM in use, largest first.
    pub apps: Vec<App>,
    /// Memory still charged to groups whose processes all exited, outside any running app.
    pub closed: Closed,
    /// None when no group's CPU could be read.
    pub cpu_used: Option<f32>,
    pub cpu_cores: u32,
    /// Exact NVIDIA GPU model name (e.g. `"NVIDIA GeForce RTX 4060 Laptop GPU"`), when known.
    pub nvidia_name: Option<String>,
    pub nvidia_percent: Option<f32>,
    /// The Intel or AMD GPU, when there is one (`linux/drm.rs`).
    pub igpu: Option<Igpu>,
    /// Used and total VRAM of the NVIDIA GPU, if it is awake; without one, of the Intel or AMD
    /// card when it has at least 1 GB of its own (`Igpu::vram`).
    pub vram: Option<(u64, u64)>,
    /// The NVIDIA GPU sleeps: no VRAM figures, as reading them would wake it.
    pub gpu_asleep: bool,
    /// The NVIDIA GPU is awake but its driver doesn't answer: no GPU or VRAM figures.
    pub nvidia_unavailable: bool,
    /// None when no group has `io.stat` (the io controller is off).
    pub disk_per_s: Option<u64>,
    /// Per-physical-disk throughput in stable device/mount order, for the multi-disk Disk tile.
    pub disks: Vec<DiskRate>,
    /// System-wide network `(down_bytes_per_s, up_bytes_per_s)` read without requiring the
    /// privileged helper; `Some((0, 0))` on the first valid reading, `None` only on read failure.
    pub sys_net_per_s: Option<(u64, u64)>,
    /// The version of the network helper that answered (`sebwatch-net`), empty when it didn't
    /// say; None when none did. With one, the Download and Upload columns show.
    pub net: Option<String>,
    /// Share of the last 10 s some task waited for memory, 0–100; None where the kernel doesn't
    /// track it.
    pub pressure: Option<f64>,
    /// None while zswap is off.
    pub zswap: Option<Zswap>,
    /// A system that can't split memory by app (no cgroup v2 memory accounting or no systemd
    /// user session): `apps` is empty and `kernel` holds all memory in use.
    pub unsplit: bool,
}

/// One physical disk's throughput this refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskRate {
    /// Stable identifier across refreshes (e.g. `"nvme0n1"`, `"0 C:"`).
    pub id: String,
    /// Short display label for the Disk tile (e.g. `"/"`, `"Storage"`, `"C:"`, `"D:"`).
    pub label: String,
    /// Combined read + write bytes/s.
    pub bytes_per_s: u64,
}

pub struct Igpu {
    /// "Intel" or "AMD": the table's column and the GPU tile name it so.
    pub vendor: String,
    /// Exact GPU model name (e.g. `"Intel Iris Xe Graphics"`), when known.
    pub name: Option<String>,
    /// The whole GPU's busy % (`IgpuUsage::busy_percent`).
    pub percent: f32,
    /// `percent` covers every process, the unreadable ones too.
    pub whole_device: bool,
    /// `Snapshot::vram` is this card's: its memory shows in the VRAM bar, not a bar of its own,
    /// and the apps' VRAM is their part of its own memory.
    pub vram: bool,
    /// Whole-device memory in use in bytes, when known (includes driver and unreadable
    /// processes). `None` falls back to the sum of apps' `igpu_memory`.
    pub memory_used: Option<u64>,
    /// Total available GPU memory in bytes; `Some(n)` with `n > 0` draws a dashed `Free`
    /// segment and `<used> used of <total>` to match the dGPU VRAM bar.
    pub memory_total: Option<u64>,
}

pub struct App {
    /// Stable across refreshes: the core's grouping name.
    pub key: String,
    pub name: String,
    /// Muted text after the name, e.g. "17 agents".
    pub detail: String,
    /// Icon theme name or absolute path.
    pub icon: String,
    /// Its cgroups' names, e.g. "app-steam@autostart.service", and their processes: what a search
    /// finds it by besides its name.
    pub groups: Vec<String>,
    /// The same groups' keys, for End and Kill.
    pub group_keys: Vec<GroupKey>,
    pub pids: Vec<u32>,
    /// RAM in use, including its compressed share in zswap.
    pub ram: u64,
    /// That compressed share, when known.
    pub zswap: Option<u64>,
    pub swap: u64,
    pub file_cache: u64,
    pub cpu: f32,
    /// None when none of its groups has `io.stat`.
    pub disk_per_s: Option<u64>,
    /// Bytes/s received and sent; None without the network helper.
    pub net_per_s: Option<(u64, u64)>,
    pub gpu_percent: Option<f32>,
    /// Its busiest engine's busy % on the Intel or AMD GPU; None when it holds none of its clients.
    pub igpu_percent: Option<f32>,
    /// Some of its processes' GPU clients can't be read (KWin's) and none read was busy: its Intel
    /// or AMD figure is unknown rather than none.
    pub igpu_unreadable: bool,
    /// Its clients' memory on the Intel or AMD GPU, which keeps it in RAM; None when it holds
    /// none of its clients.
    pub igpu_memory: Option<u64>,
    pub vram: Option<u64>,
    pub parts: Vec<Part>,
    /// Charged to the app but to none of the processes read: kernel memory, zswap and the
    /// memory of `unreadable`.
    pub unattributed_ram: u64,
    pub unattributed_swap: u64,
    /// How far the processes' RAM exceeds the app's (`unattributed_ram` is 0 then).
    pub over_charge: u64,
    /// The processes whose memory couldn't be read, as `parts` lists them.
    pub unreadable: Vec<Unreadable>,
}

pub struct Unreadable {
    pub name: String,
    pub pid: u32,
    /// Refused: another user's process. Otherwise the read failed some other way.
    pub denied: bool,
}

/// "Left by closed apps": its own segment and the table's last row, outside the apps.
#[derive(Default)]
pub struct Closed {
    /// What the kernel can't free on its own: `shmem`, `kernel`, `zswap` and the memory of
    /// running programs still charged to these groups.
    pub ram: u64,
    /// RAM-backed files (tmpfs) and shared memory.
    pub shmem: u64,
    /// Kernel memory that can't be reclaimed.
    pub kernel: u64,
    /// Compressed in zswap.
    pub zswap: u64,
    pub swap: u64,
    pub file_cache: u64,
    /// Biggest RAM first.
    pub exited: Vec<Exited>,
}

/// A closed app, or the slice that kept a closed app's charges.
pub struct Exited {
    pub name: String,
    pub ram: u64,
    pub swap: u64,
    pub file_cache: u64,
}

/// Structured details line for a process, formatted in the active language at render time so
/// literal text in command-line arguments is never rewritten.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessAbout {
    pub owner: Option<String>,
    pub started: Option<String>,
    pub args: Option<String>,
}

/// A row under an expanded app: one of its groups (when it has several), or a process.
pub struct Part {
    /// Some for one of the app's groups: its key, for End and Kill. None for a process.
    pub group: Option<GroupKey>,
    pub name: String,
    /// The PID, for a process.
    pub detail: String,
    /// A process's start, in the platform's units ([`sebwatch_core::model::ProcessRow::start`]);
    /// 0 for a group.
    pub start: u64,
    /// A process's details: its user when not this one, its start and its command line.
    /// Empty for a group.
    pub about: ProcessAbout,
    /// None where the process's memory can't be read (another user's process).
    pub ram: Option<u64>,
    pub swap: Option<u64>,
    pub cpu: f32,
    /// Known per group, not per process: `None` for a process, or a group whose `io.stat`
    /// can't be read.
    pub disk_per_s: Option<u64>,
    /// Bytes/s received and sent; None without the network helper.
    pub net_per_s: Option<(u64, u64)>,
}

/// A sortable table column, in the table's order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Column {
    #[default]
    Ram,
    Swap,
    Cache,
    Cpu,
    Disk,
    /// Hidden without the network helper.
    Download,
    Upload,
    /// The Intel or AMD GPU; hidden without one.
    Igpu,
    Gpu,
    Vram,
}

impl Column {
    pub const ALL: [Column; 10] = [
        Column::Ram,
        Column::Swap,
        Column::Cache,
        Column::Cpu,
        Column::Disk,
        Column::Download,
        Column::Upload,
        Column::Igpu,
        Column::Gpu,
        Column::Vram,
    ];

    /// The app's figure in this column; a missing one sorts below zero.
    fn value(self, app: &App) -> f64 {
        match self {
            Column::Ram => app.ram as f64,
            Column::Swap => app.swap as f64,
            Column::Cache => app.file_cache as f64,
            Column::Cpu => app.cpu as f64,
            Column::Disk => app.disk_per_s.map_or(-1.0, |d| d as f64),
            Column::Download => app.net_per_s.map_or(-1.0, |n| n.0 as f64),
            Column::Upload => app.net_per_s.map_or(-1.0, |n| n.1 as f64),
            Column::Igpu => app.igpu_percent.map_or(-1.0, |p| p as f64),
            Column::Gpu => app.gpu_percent.map_or(-1.0, |p| p as f64),
            Column::Vram => app.vram.map_or(-1.0, |b| b as f64),
        }
    }
}

/// The table's order: largest first unless `ascending`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sort {
    pub column: Column,
    pub ascending: bool,
}

impl Sort {
    /// After a click on a column's header: that column largest first, or the other way round
    /// when it already sorts the table.
    pub fn click(self, column: Column) -> Sort {
        Sort {
            column,
            ascending: column == self.column && !self.ascending,
        }
    }

    /// Ties keep the reading's order (by RAM), so rows don't swap places between refreshes.
    fn apply(self, apps: &[App]) -> Vec<&App> {
        let mut sorted: Vec<&App> = apps.iter().collect();
        sorted.sort_by(|a, b| {
            let order = self.column.value(a).total_cmp(&self.column.value(b));
            if self.ascending {
                order
            } else {
                order.reverse()
            }
        });
        sorted
    }
}

/// Gives each named app one of the series colours and keeps it while the app stays named in
/// some bar, so a colour follows its app rather than its rank.
#[derive(Default)]
pub struct Colours {
    slots: [Option<String>; SERIES],
}

impl Colours {
    /// The colour slot of each name, in order.
    pub fn assign(&mut self, top: &[&str]) -> Vec<usize> {
        for slot in &mut self.slots {
            if slot
                .as_ref()
                .is_some_and(|name| !top.contains(&name.as_str()))
            {
                *slot = None;
            }
        }
        top.iter()
            .map(
                |name| match self.slots.iter().position(|s| s.as_deref() == Some(*name)) {
                    Some(i) => i,
                    None => {
                        let i = self
                            .slots
                            .iter()
                            .position(Option::is_none)
                            .expect("a free slot per named app");
                        self.slots[i] = Some(name.to_string());
                        i
                    }
                },
            )
            .collect()
    }
}

/// The window's state across refreshes: colours, expanded rows, the keyboard focus and loaded
/// icons.
#[derive(Default)]
pub struct View {
    last: Option<Snapshot>,
    pub sort: Sort,
    /// The search field's text: the table lists only the apps it finds, none folded.
    pub search: String,
    colours: Colours,
    expanded: HashSet<String>,
    icons: Icons,
    history: History,
    /// Set from the reading for the rows: the NVIDIA driver didn't answer.
    gpu_unavailable: bool,
    /// Set from the reading for the rows: the Intel or AMD GPU tile counts every process.
    igpu_whole: bool,
    /// Set from the reading: apps can't open, as their processes can't be listed.
    apps_shut: bool,
    /// Readings failed in a row since the last one shown, and the last error.
    failures: u32,
    error: String,
    /// When the reading shown was taken, as local "HH:MM:SS".
    shown_at: String,
    /// The last rendered rows, in order.
    tree: Vec<Node>,
    focus: Option<Focus>,
    /// Rows ended or killed: what became of them, until they leave the table.
    notes: HashMap<RowId, Note>,
}

/// What became of a row after End or Kill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    Ending,
    /// Still there 5 s after End.
    Running,
    /// Gone, while the window is paused and still lists it.
    Ended,
}

impl Note {
    fn text(self) -> &'static str {
        match self {
            Note::Ending => i18n::pick("ending…", "正在结束…"),
            Note::Running => i18n::pick("still running", "仍在运行"),
            Note::Ended => i18n::pick("ended", "已结束"),
        }
    }
}

/// What a row stands for. Each kind of row has an identity of its own, so an app's row is never
/// taken for a group's or a process's, whatever their names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RowId {
    App(String),
    /// The "N more apps" fold.
    More,
    Closed,
    /// One exited group under the closed apps, by name.
    Exited(String),
    Group {
        app: String,
        group: GroupKey,
    },
    Process {
        app: String,
        name: String,
        pid: String,
    },
    /// An expanded app's memory no process accounts for.
    Leftover(String),
}

impl RowId {
    /// The row of a bar's section with this key (`Segment::key`).
    fn of_section(key: &str) -> RowId {
        match key {
            MORE => RowId::More,
            CLOSED => RowId::Closed,
            app => RowId::App(app.into()),
        }
    }

    /// As text, unique to the row: `Row::key`, and the strip's news is about the row with it.
    pub fn text(&self) -> String {
        format!("{self:?}")
    }

    /// Its key in `View::expanded`, for a row that opens.
    pub fn expand_key(&self) -> Option<&str> {
        match self {
            RowId::App(key) => Some(key),
            RowId::More => Some(MORE),
            RowId::Closed => Some(CLOSED),
            _ => None,
        }
    }
}

/// The selected row, for End and Kill.
#[derive(Clone, Debug, PartialEq)]
pub struct Selected {
    pub key: RowId,
    /// As its row names it: "Android emulator · guide35", "netsimd".
    pub name: String,
    /// With the PID, for a process: "netsimd (4130291)".
    pub full: String,
    pub endable: Endable,
}

/// A rendered row's place in the tree.
struct Node {
    key: RowId,
    /// The row Left goes to: the app above a process, the fold above the apps in it.
    parent: Option<RowId>,
    name: String,
    full: String,
    endable: Endable,
}

/// The row the keyboard is on. It follows its row's key, so it stays on the same app when a
/// refresh reorders the rows or a search narrows them; a row that went away hands it to its
/// parent, or to the row now at its place.
struct Focus {
    key: RowId,
    parent: Option<RowId>,
    index: usize,
}

pub struct Shown {
    pub memory: Bar,
    pub swap: Bar,
    pub swap_info: SwapInfo,
    /// `None` without an NVIDIA GPU.
    pub vram: Option<Bar>,
    /// The Intel or AMD GPU's memory by app; `None` without one.
    pub igpu_memory: Option<Bar>,
    /// The Intel or AMD GPU's column heading, empty without one.
    pub igpu: String,
    /// The network helper's version, as `Snapshot::net`: the Download and Upload columns show.
    pub net: Option<String>,
    pub tiles: Vec<Tile>,
    pub rows: Vec<Row>,
    pub sort: Sort,
    /// "Filtered: 5 of 18 apps · …" while searching, else empty.
    pub filtered: String,
    /// The focused row's index in `rows`, -1 for none.
    pub focus: i32,
    /// Why the figures aren't updating, empty while they are.
    pub warning: String,
    /// The system can't split memory by app: a message replaces the table.
    pub unsplit: bool,
    /// Which columns show and whether apps open.
    pub capabilities: Capabilities,
    pub selected: Option<Selected>,
}

/// The key of the "N more apps" row.
const MORE: &str = "\u{0}more";
/// The key of the closed apps' row.
const CLOSED: &str = "\u{0}closed";
const CLOSED_APPS: &str = LABELS.closed_apps;

/// "1 app", "3 apps" (or "1 个应用", "3 个应用").
fn apps(n: usize) -> String {
    i18n::apps_count(n)
}

/// The closed apps' segment in a bar, when they hold some of it.
fn closed_segment(closed: &Closed, size: u64, total: u64) -> Option<Segment> {
    (size > 0).then(|| {
        let notes = [apps(closed.exited.len())];
        segment(
            SegmentKind::Closed,
            i18n::platform_label(CLOSED_APPS),
            size,
            total,
            &notes,
        )
    })
}

impl View {
    /// The keys of the expanded apps, whose processes the next reading includes.
    pub fn expanded(&self) -> &HashSet<String> {
        &self.expanded
    }

    pub fn toggle(&mut self, key: &str) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_string());
        }
    }

    /// The key in `expanded` of the row `key` names, where it opens: apps only while their
    /// processes can be listed.
    fn opens(&self, key: &RowId) -> Option<String> {
        match key {
            RowId::App(_) if self.apps_shut => None,
            _ => key.expand_key().map(String::from),
        }
    }

    /// A click on the row at `index`: selects it.
    pub fn pick(&mut self, index: usize) -> bool {
        if index < self.tree.len() {
            self.focus_on(index);
        }
        false
    }

    /// A click on the row's arrow: expands or folds it. True when it did.
    pub fn expand(&mut self, index: usize) -> bool {
        let Some(key) = self.tree.get(index).and_then(|n| self.opens(&n.key)) else {
            return false;
        };
        self.toggle(&key);
        true
    }

    /// A click on a bar's section, by its key (`Segment::key`). An app's selects its row,
    /// first clearing a search that hides it and opening the fold it is in; its selected row is
    /// deselected instead. Other apps opens the fold. True when it opened the fold.
    pub fn reveal(&mut self, key: &str) -> bool {
        let app = key != MORE;
        let id = RowId::of_section(key);
        if app && self.focus.as_ref().is_some_and(|f| f.key == id) {
            self.focus = None;
            return false;
        }
        if self.row(&id).is_none() && self.searching().is_some() {
            self.search.clear();
            self.render();
        }
        let opened = (!app || self.row(&id).is_none()) && self.expanded.insert(MORE.into());
        if opened {
            self.render();
        }
        if let Some(i) = self.row(&id).filter(|_| app) {
            self.focus_on(i);
        }
        opened
    }

    /// The row a click on the section with this key brought into view, -1 for none: Other
    /// apps' fold, or the app's row while it is selected.
    pub fn revealed(&self, key: &str) -> i32 {
        let id = RowId::of_section(key);
        let shown = key == MORE || self.focus.as_ref().is_some_and(|f| f.key == id);
        self.row(&id).filter(|_| shown).map_or(-1, |i| i as i32)
    }

    fn row(&self, id: &RowId) -> Option<usize> {
        self.tree.iter().position(|n| n.key == *id)
    }

    pub fn deselect(&mut self) -> bool {
        self.focus = None;
        false
    }

    /// The selected row, if any.
    pub fn selected(&self) -> Option<Selected> {
        let node = &self.tree[self.focus.as_ref()?.index];
        Some(Selected {
            key: node.key.clone(),
            name: node.name.clone(),
            full: node.full.clone(),
            endable: node.endable.clone(),
        })
    }

    /// Marks the row with what became of it after End or Kill.
    pub fn note(&mut self, key: &RowId, note: Note) {
        self.notes.insert(key.clone(), note);
    }

    /// A key pressed in the table. True when it expanded or folded an app, which then needs a
    /// new reading for its processes.
    pub fn press(&mut self, key: TableKey) -> bool {
        let Some(last) = self.tree.len().checked_sub(1) else {
            return false;
        };
        let Some(i) = self.focus.as_ref().map(|f| f.index) else {
            // The first key only shows where the focus is.
            self.focus_on(if key == TableKey::End { last } else { 0 });
            return false;
        };
        let node = &self.tree[i];
        let opens = self.opens(&node.key);
        let expanded = opens.as_ref().is_some_and(|k| self.expanded.contains(k));
        match key {
            TableKey::Up => self.focus_on(i.saturating_sub(1)),
            TableKey::Down => self.focus_on((i + 1).min(last)),
            TableKey::Home => self.focus_on(0),
            TableKey::End => self.focus_on(last),
            TableKey::Right if opens.is_some() && !expanded => {
                self.toggle(&opens.unwrap());
                return true;
            }
            // On an open app, Right steps into its first row.
            TableKey::Right => {
                if self
                    .tree
                    .get(i + 1)
                    .is_some_and(|next| next.parent.as_ref() == Some(&node.key))
                {
                    self.focus_on(i + 1);
                }
            }
            TableKey::Left if expanded => {
                self.toggle(&opens.unwrap());
                return true;
            }
            TableKey::Left => {
                if let Some(up) = node
                    .parent
                    .as_ref()
                    .and_then(|p| self.tree.iter().position(|n| &n.key == p))
                {
                    self.focus_on(up);
                }
            }
            TableKey::Toggle if opens.is_some() => {
                self.toggle(&opens.unwrap());
                return true;
            }
            TableKey::Toggle => {}
        }
        false
    }

    fn focus_on(&mut self, index: usize) {
        let node = &self.tree[index];
        self.focus = Some(Focus {
            key: node.key.clone(),
            parent: node.parent.clone(),
            index,
        });
    }

    /// Finds the focused row in newly rendered rows. A row that was ended takes the selection
    /// with it, so a second Delete doesn't end its neighbour.
    fn refocus(&mut self) -> i32 {
        let Some(focus) = &self.focus else {
            return -1;
        };
        let at = |key: &RowId| self.tree.iter().position(|n| n.key == *key);
        if at(&focus.key).is_none() && self.notes.contains_key(&focus.key) {
            self.focus = None;
            return -1;
        }
        let index = at(&focus.key)
            .or_else(|| focus.parent.as_ref().and_then(at))
            .or_else(|| self.tree.len().checked_sub(1).map(|l| focus.index.min(l)));
        match index {
            Some(i) => {
                self.focus_on(i);
                i as i32
            }
            None => {
                self.focus = None;
                -1
            }
        }
    }

    fn node(&mut self, key: RowId, parent: Option<RowId>, name: &str, endable: Endable) {
        let full = match &endable {
            Endable::Process { pid, .. } => format!("{name} ({pid})"),
            _ => name.into(),
        };
        self.tree.push(Node {
            key,
            parent,
            name: name.into(),
            full,
            endable,
        });
    }

    /// Draws the icons for the window's scale factor; whether it changed.
    pub fn scale_icons(&mut self, scale_factor: f32) -> bool {
        self.icons.scale(scale_factor)
    }

    /// Shows a new reading.
    pub fn update(&mut self, snapshot: Snapshot) -> Shown {
        let disk_readings: Vec<(&str, f32)> = snapshot
            .disks
            .iter()
            .map(|d| (d.id.as_str(), d.bytes_per_s as f32))
            .collect();
        self.history
            .push(snapshot.taken, readings(&snapshot), &disk_readings);
        self.failures = 0;
        self.shown_at = crate::clock::now();
        self.last = Some(snapshot);
        let shown = self.render();
        // A row that left the table has no more news.
        let tree = &self.tree;
        self.notes
            .retain(|key, _| tree.iter().any(|n| n.key == *key));
        shown
    }

    /// When the reading shown was taken, as local "HH:MM:SS".
    pub fn shown_at(&self) -> &str {
        &self.shown_at
    }

    /// A fixed time for the screenshots, which show it and must not change from run to run.
    #[cfg(all(test, target_os = "linux"))]
    pub fn set_shown_at(&mut self, at: &str) {
        self.shown_at = at.into();
    }

    /// A reading failed: the last one stays, with a warning saying so.
    pub fn failed(&mut self, error: String) -> Shown {
        self.failures += 1;
        self.error = error;
        self.render()
    }

    /// Whether at least one reading has been received and can be re-rendered.
    pub fn has_snapshot(&self) -> bool {
        self.last.is_some()
    }

    /// Shows the last reading again, e.g. after a row was expanded.
    pub fn render(&mut self) -> Shown {
        let s = self.last.take().expect("a reading before rendering");
        let shown = self.show(&s);
        self.last = Some(s);
        shown
    }

    fn show(&mut self, s: &Snapshot) -> Shown {
        let mut shown = self.shown(s);
        shown.selected = self.selected();
        shown
    }

    fn shown(&mut self, s: &Snapshot) -> Shown {
        self.tree.clear();
        self.gpu_unavailable = s.nvidia_unavailable;
        self.igpu_whole = s.igpu.as_ref().is_some_and(|g| g.whole_device);
        self.apps_shut = !s.capabilities.processes;
        let ram = top(&s.apps, |a| a.ram);
        let swap = top(&s.apps, |a| a.swap);
        let vram = top(&s.apps, |a| a.vram.unwrap_or(0));
        let igpu = top(&s.apps, |a| a.igpu_memory.unwrap_or(0));
        // RAM's five first, then the other bars' apps rank by rank, so each bar's biggest app
        // always has a colour.
        let mut named: Vec<&str> = ram.iter().map(|a| a.key.as_str()).collect();
        let ranks = (0..NAMED).flat_map(|i| [swap.get(i), vram.get(i), igpu.get(i)]);
        for app in ranks.flatten() {
            if named.len() < SERIES && !named.contains(&app.key.as_str()) {
                named.push(&app.key);
            }
        }
        let slots = self.colours.assign(&named);
        let series: Series = named.into_iter().zip(slots).collect();
        Shown {
            memory: memory_bar(s, &series, &ram),
            swap_info: swap_info(s, &series, &swap),
            swap: swap_bar(s, &series, &coloured(swap, &series)),
            vram: vram_bar(s, &series, &coloured(vram, &series)),
            // Every app with a colour already: the GPU page shows this bar without RAM's.
            igpu_memory: igpu_bar(
                s,
                &series,
                &igpu
                    .into_iter()
                    .filter(|a| series.contains_key(a.key.as_str()))
                    .collect::<Vec<_>>(),
            ),
            igpu: s.igpu.as_ref().map_or(String::new(), |g| g.vendor.clone()),
            net: s.net.clone(),
            tiles: tiles(s, &self.history),
            rows: {
                let rows = self.rows(s, &series);
                let mut rows = self.keyed(rows);
                let mut taller = 0;
                for row in &mut rows {
                    row.taller_before = taller;
                    taller += i32::from(!row.about.is_empty());
                }
                rows
            },
            focus: self.refocus(),
            warning: match self.failures {
                0 => String::new(),
                n => i18n::stale_warning(n, &self.error, &self.shown_at),
            },
            unsplit: s.unsplit,
            capabilities: s.capabilities,
            selected: None,
            sort: self.sort_shown(s),
            filtered: match self.searching() {
                Some(query) => i18n::filtered_summary(
                    s.apps.iter().filter(|a| matches(a, &query)).count(),
                    s.apps.len(),
                ),
                None => String::new(),
            },
        }
    }

    /// Each row takes its node's key (one node per row, in the same order). Rows with a note say
    /// it after their detail; an ended one is greyed.
    fn keyed(&self, mut rows: Vec<Row>) -> Vec<Row> {
        for (row, node) in rows.iter_mut().zip(&self.tree) {
            row.key = node.key.text().into();
            if let Some(&note) = self.notes.get(&node.key) {
                row.detail = match row.detail.as_str() {
                    "" => format!("· {}", note.text()),
                    detail => format!("{detail} · {}", note.text()),
                }
                .into();
                row.ended = note == Note::Ended;
            }
        }
        rows
    }

    /// The saved order, or the default while its column is hidden (no network helper, no Intel
    /// or AMD GPU, no swap, file cache, CPU or disk by app); the saved one comes back with the column.
    fn sort_shown(&self, s: &Snapshot) -> Sort {
        let hidden = match self.sort.column {
            Column::Download | Column::Upload => s.net.is_none(),
            Column::Igpu => s.igpu.is_none(),
            Column::Swap | Column::Cache => !s.capabilities.app_swap_and_cache,
            Column::Cpu => !s.capabilities.app_cpu,
            Column::Disk => !s.capabilities.app_disk,
            _ => false,
        };
        if hidden { Sort::default() } else { self.sort }
    }

    /// The search in lower case, `None` for an empty field.
    fn searching(&self) -> Option<String> {
        let query = self.search.trim();
        (!query.is_empty()).then(|| query.to_lowercase())
    }

    fn rows(&mut self, s: &Snapshot, series: &Series) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut sorted = self.sort_shown(s).apply(&s.apps);
        let colour = |app: &App| series.get(app.key.as_str()).map_or(-1, |&c| c as i32);
        // A search lists every app it finds, so none hides in the fold.
        let query = self.searching();
        let listed = match &query {
            Some(query) => {
                sorted.retain(|a| matches(a, query));
                sorted.len()
            }
            None => sorted.len().min(LISTED),
        };
        for app in &sorted[..listed] {
            self.app_rows(&mut rows, app, colour(app), None);
        }
        let more = &sorted[listed..];
        if !more.is_empty() {
            let expanded = self.expanded.contains(MORE);
            let more_label = i18n::more_apps(more.len());
            rows.push(Row {
                kind: RowKind::More,
                name: more_label.as_str().into(),
                expanded,
                ram: bytes(more.iter().map(|a| a.ram).sum()).into(),
                ..empty_row()
            });
            let why = Endable::Nothing(
                i18n::pick(
                    "Nothing to end: pick one of its apps.",
                    "无法结束：请选择其中的某个应用。",
                )
                .into(),
            );
            self.node(RowId::More, None, &more_label, why);
            if expanded {
                for app in more {
                    self.app_rows(&mut rows, app, colour(app), Some(RowId::More));
                }
            }
        }
        let closed_label = i18n::platform_label(CLOSED_APPS);
        let found = |query: &str| {
            let found = |text: &str| text.to_lowercase().contains(query);
            found(CLOSED_APPS)
                || found(closed_label)
                || s.closed.exited.iter().any(|e| found(&e.name))
        };
        if query.as_deref().is_none_or(found) {
            self.closed_rows(&mut rows, &s.closed);
        }
        rows
    }

    /// Last, whatever the sort: it isn't an app, and it shrinks as the kernel reclaims it.
    fn closed_rows(&mut self, rows: &mut Vec<Row>, closed: &Closed) {
        if closed.exited.is_empty() {
            return;
        }
        let expanded = self.expanded.contains(CLOSED);
        let closed_label = i18n::platform_label(CLOSED_APPS);
        rows.push(Row {
            kind: RowKind::More,
            name: closed_label.into(),
            detail: apps(closed.exited.len()).into(),
            expanded,
            ram: bytes(closed.ram).into(),
            swap: bytes(closed.swap).into(),
            cache: bytes(closed.file_cache).into(),
            ..empty_row()
        });
        let why = || {
            Endable::Nothing(
                i18n::pick(
                    "Nothing to end: these apps have closed.",
                    "无法结束：这些应用已关闭。",
                )
                .into(),
            )
        };
        self.node(RowId::Closed, None, closed_label, why());
        if expanded {
            for e in &closed.exited {
                self.node(
                    RowId::Exited(e.name.clone()),
                    Some(RowId::Closed),
                    &e.name,
                    why(),
                );
            }
            let exited_label = i18n::pick("exited", "已退出");
            rows.extend(closed.exited.iter().map(|e| Row {
                kind: RowKind::Process,
                depth: 1,
                name: e.name.as_str().into(),
                detail: exited_label.into(),
                ram: bytes(e.ram).into(),
                swap: bytes(e.swap).into(),
                cache: bytes(e.file_cache).into(),
                ..empty_row()
            }));
        }
    }

    fn app_rows(&mut self, rows: &mut Vec<Row>, app: &App, series: i32, parent: Option<RowId>) {
        let expanded = !self.apps_shut && self.expanded.contains(&app.key);
        // A detail after "·" names this instance of the app, as in "Android emulator · guide35".
        let name = match app.detail.starts_with('·') {
            true => format!("{} {}", app.name, app.detail),
            false => app.name.clone(),
        };
        self.node(
            RowId::App(app.key.clone()),
            parent,
            &name,
            Endable::Groups(app.group_keys.clone()),
        );
        let detail = i18n::app_detail(&app.detail);
        let na = na();
        rows.push(Row {
            kind: RowKind::App,
            depth: 0,
            key: "".into(),
            name: app.name.as_str().into(),
            detail: detail.into(),
            about: "".into(),
            taller_before: 0,
            series,
            icon: self.icons.get(&app.icon),
            expanded,
            ram: bytes(app.ram).into(),
            swap: bytes(app.swap).into(),
            cache: bytes(app.file_cache).into(),
            cpu: cores(app.cpu).into(),
            disk: app.disk_per_s.map_or(na.into(), rate).into(),
            down: app.net_per_s.map_or(NONE.into(), |n| rate(n.0)).into(),
            up: app.net_per_s.map_or(NONE.into(), |n| rate(n.1)).into(),
            igpu: match app.igpu_percent {
                Some(p) => percent(p),
                None if app.igpu_unreadable => na.into(),
                None => NONE.into(),
            }
            .into(),
            igpu_tip: match app.igpu_percent {
                None if app.igpu_unreadable => igpu_hidden(self.igpu_whole),
                _ => String::new(),
            }
            .into(),
            gpu: match app.gpu_percent {
                _ if self.gpu_unavailable => na.into(),
                Some(p) => percent(p),
                None => NONE.into(),
            }
            .into(),
            vram: match app.vram {
                _ if self.gpu_unavailable => na.into(),
                Some(b) => bytes(b),
                None => NONE.into(),
            }
            .into(),
            tip: "".into(),
            ended: false,
        });
        if !expanded {
            return;
        }
        let grouped = app.parts.iter().any(|p| p.group.is_some());
        // A process under a group steps back to its group, else to the app.
        let mut group: Option<RowId> = None;
        for part in &app.parts {
            // A group by its key: two groups' names can show alike.
            let id = match &part.group {
                Some(key) => RowId::Group {
                    app: app.key.clone(),
                    group: key.clone(),
                },
                None => RowId::Process {
                    app: app.key.clone(),
                    name: part.name.clone(),
                    pid: part.detail.clone(),
                },
            };
            if part.group.is_some() {
                group = Some(id.clone());
            }
            let parent = match &group {
                Some(group) if part.group.is_none() => group.clone(),
                _ => RowId::App(app.key.clone()),
            };
            let endable = match &part.group {
                Some(group) if app.group_keys.contains(group) => {
                    Endable::Groups(vec![group.clone()])
                }
                Some(_) => Endable::Nothing(
                    i18n::pick(
                        "Nothing to end: no process runs in it.",
                        "无法结束：其中没有运行中的进程。",
                    )
                    .into(),
                ),
                None => match part.detail.parse() {
                    Ok(pid) => Endable::Process {
                        pid,
                        start: part.start,
                    },
                    Err(_) => Endable::Nothing(
                        i18n::pick("Nothing to end: it has exited.", "无法结束：进程已退出。")
                            .into(),
                    ),
                },
            };
            self.node(id, Some(parent), &part.name, endable);
            rows.push(Row {
                kind: if part.group.is_some() {
                    RowKind::Group
                } else {
                    RowKind::Process
                },
                depth: if grouped && part.group.is_none() {
                    2
                } else {
                    1
                },
                name: part.name.as_str().into(),
                detail: part.detail.as_str().into(),
                about: i18n::process_about(
                    part.about.owner.as_deref(),
                    part.about.started.as_deref(),
                    part.about.args.as_deref(),
                )
                .into(),
                ram: part.ram.map_or(NONE.into(), bytes).into(),
                swap: part.swap.map_or(NONE.into(), bytes).into(),
                cpu: cores(part.cpu).into(),
                disk: part
                    .disk_per_s
                    .map_or(if part.group.is_some() { na } else { NONE }.into(), rate)
                    .into(),
                down: part.net_per_s.map_or(NONE.into(), |n| rate(n.0)).into(),
                up: part.net_per_s.map_or(NONE.into(), |n| rate(n.1)).into(),
                ..empty_row()
            });
        }
        // Only memory adds the row: traffic alone would make it come and go with the rates.
        if app.unattributed_ram + app.unattributed_swap + app.over_charge > 0
            || !app.unreadable.is_empty()
        {
            let net = unattributed_net(app);
            let why = Endable::Nothing(
                i18n::pick(
                    "Nothing to end: no process owns this memory.",
                    "无法结束：没有进程占用此内存。",
                )
                .into(),
            );
            self.node(
                RowId::Leftover(app.key.clone()),
                Some(RowId::App(app.key.clone())),
                "",
                why,
            );
            rows.push(leftover_row(app, net));
        }
    }
}

/// The expanded app's last row: what is charged to it but to none of its processes it read.
/// The app's traffic its processes' sockets don't account for: sockets made by processes that
/// have exited, or handed over from another app. None without the network helper.
fn unattributed_net(app: &App) -> Option<(u64, u64)> {
    let (rx, tx) = app.net_per_s?;
    let (prx, ptx) = app
        .parts
        .iter()
        .filter(|p| p.group.is_none())
        .filter_map(|p| p.net_per_s)
        .fold((0, 0), |(a, b), (c, d)| (a + c, b + d));
    Some((rx.saturating_sub(prx), tx.saturating_sub(ptx)))
}

fn leftover_row(app: &App, net: Option<(u64, u64)>) -> Row {
    let mut name = i18n::pick("Not attributed to processes", "未归属到进程").to_string();
    if !app.unreadable.is_empty() {
        name += &i18n::unreadable_suffix(app.unreadable.len());
    }
    let mut lines = Vec::new();
    if app.unattributed_ram + app.unattributed_swap > 0 || !app.unreadable.is_empty() {
        lines.extend(memory_left(app));
    }
    if net.is_some_and(|(rx, tx)| rx + tx > 0) {
        lines.push(i18n::pick("Network: exited processes", "网络：已退出进程").to_string());
    }
    if app.over_charge > 0 {
        name += &i18n::processes_show_more(&bytes(app.over_charge));
        lines.push(i18n::shared_pages(&bytes(app.over_charge)));
    }
    let tip = lines.join("\n");
    Row {
        kind: RowKind::Kernel,
        depth: 1,
        name: name.into(),
        ram: bytes(app.unattributed_ram).into(),
        swap: bytes(app.unattributed_swap).into(),
        down: net.map_or(NONE.into(), |n| rate(n.0)).into(),
        up: net.map_or(NONE.into(), |n| rate(n.1)).into(),
        tip: tip.trim_start().into(),
        ..empty_row()
    }
}

/// The leftover row's lines on memory: what it holds and whose memory couldn't be read.
fn memory_left(app: &App) -> Vec<String> {
    let mut lines = vec![i18n::pick("Kernel memory and zswap", "内核内存与 zswap").to_string()];
    let (denied, failed): (Vec<_>, Vec<_>) = app.unreadable.iter().partition(|u| u.denied);
    let list = |procs: &[&Unreadable]| {
        procs
            .iter()
            .map(|u| format!("{} ({})", u.name, u.pid))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !denied.is_empty() {
        lines.push(i18n::other_user_list(&list(&denied)));
    }
    if !failed.is_empty() {
        lines.push(i18n::unreadable_list(&list(&failed)));
    }
    lines
}

/// A figure that doesn't apply ("0" is zero, "n/a" a reading that failed).
const NONE: &str = "—";
/// A figure that couldn't be read (in English tests).
#[cfg(test)]
const NA: &str = "n/a";

fn na() -> &'static str {
    i18n::pick("n/a", "无数据")
}

/// Whether a search (in lower case) finds the app: part of its name or one of its groups' names,
/// or one of its PIDs in full.
fn matches(app: &App, query: &str) -> bool {
    let found = |text: &str| text.to_lowercase().contains(query);
    found(&app.name)
        || found(&app.key)
        || app.groups.iter().any(|g| found(g))
        || query.parse().is_ok_and(|pid: u32| app.pids.contains(&pid))
}

/// Each named app's colour slot, by key.
type Series<'a> = HashMap<&'a str, usize>;

/// A bar's five biggest apps by `measure`, leaving out those with none; ties keep RAM's order.
fn top(apps: &[App], measure: impl Fn(&App) -> u64) -> Vec<&App> {
    let mut sorted: Vec<&App> = apps.iter().filter(|a| measure(a) > 0).collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(measure(a)));
    sorted.truncate(NAMED);
    sorted
}

/// A bar names its apps down to the first without a colour.
fn coloured<'a>(apps: Vec<&'a App>, series: &Series) -> Vec<&'a App> {
    apps.into_iter()
        .take_while(|a| series.contains_key(a.key.as_str()))
        .collect()
}

/// The "Other apps" segment: the apps a bar doesn't name, with some of `measure`.
fn others(
    apps: &[App],
    named: &[&App],
    measure: impl Fn(&App) -> u64,
    total: u64,
) -> Option<Segment> {
    let rest: Vec<&App> = apps
        .iter()
        .filter(|a| measure(a) > 0 && !named.iter().any(|n| n.key == a.key))
        .collect();
    (!rest.is_empty()).then(|| Segment {
        // The table folds only past LISTED apps; with fewer, Other apps has no row to open.
        key: if apps.len() > LISTED { MORE } else { "" }.into(),
        ..segment(
            SegmentKind::Other,
            i18n::pick("Other apps", "其他应用"),
            rest.iter().map(|a| measure(a)).sum(),
            total,
            &[i18n::apps_count(rest.len())],
        )
    })
}

fn empty_row() -> Row {
    let none = SharedString::from(NONE);
    Row {
        kind: RowKind::App,
        depth: 0,
        key: "".into(),
        name: "".into(),
        detail: "".into(),
        about: "".into(),
        taller_before: 0,
        series: -1,
        icon: Default::default(),
        expanded: false,
        ram: none.clone(),
        swap: none.clone(),
        cache: none.clone(),
        cpu: none.clone(),
        disk: none.clone(),
        down: none.clone(),
        up: none.clone(),
        igpu: none.clone(),
        igpu_tip: "".into(),
        gpu: none.clone(),
        vram: none,
        tip: "".into(),
        ended: false,
    }
}

/// A name cut to fit the legend and a tooltip: a long one (a unit described by its
/// whole command line) would widen the window past the screen.
fn short(name: &str) -> String {
    const MAX: usize = 40;
    match name.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", name[..end].trim_end()),
        None => name.into(),
    }
}

fn share(part: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        part as f32 / total as f32
    }
}

fn segment(kind: SegmentKind, name: &str, size: u64, total: u64, notes: &[String]) -> Segment {
    Segment {
        kind,
        series: -1,
        name: name.into(),
        detail: "".into(),
        fraction: share(size, total),
        start: 0.0,
        size: bytes(size).into(),
        // Set by `stack`, from the share the bar shows.
        labelled: false,
        tip: "".into(),
        notes: strings(notes),
        parts: Default::default(),
        after: Default::default(),
        description: "".into(),
        key: "".into(),
    }
}

/// The tooltip's lines in one, for screen readers.
fn describe(segment: &Segment) -> SharedString {
    let mut text = segment.tip.to_string();
    for note in slint::Model::iter(&segment.notes) {
        text = format!("{text}; {note}");
    }
    for p in slint::Model::iter(&segment.parts) {
        text = format!("{text}; {}: {}", p.label, p.size);
    }
    for note in slint::Model::iter(&segment.after) {
        text = format!("{text}; {note}");
    }
    text.into()
}

fn strings(lines: &[String]) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        lines.iter().map(SharedString::from).collect::<Vec<_>>(),
    )))
}

fn app_segment(app: &App, series: usize, size: u64, total: u64, notes: Vec<String>) -> Segment {
    Segment {
        kind: SegmentKind::App,
        series: series as i32,
        detail: i18n::app_detail(&app.detail).into(),
        notes: strings(&notes),
        key: app.key.as_str().into(),
        ..segment(SegmentKind::App, &short(&app.name), size, total, &[])
    }
}

/// Each segment starts where the ones before it end; empty ones are left out, bar and legend.
/// Parts read moments apart can claim more than the bar's total: their shares then shrink to
/// fit, so the bar never runs past its card, and the tooltip's % is the share it shows.
fn stack(segments: &mut Vec<Segment>) {
    // By size, not share: a total of 0 (no swap) gives every part a share of 0, and a part
    // read anyway stays in the legend.
    segments.retain(|s| s.size != "0");
    let scale = 1.0 / segments.iter().map(|s| s.fraction).sum::<f32>().max(1.0);
    let mut start = 0.0;
    for segment in segments {
        segment.fraction *= scale;
        segment.labelled = segment.fraction >= LABELLED;
        segment.tip = format!("{} · {:.0}%", segment.size, segment.fraction * 100.0).into();
        segment.start = start;
        segment.description = describe(segment);
        start += segment.fraction;
    }
}

fn bar(title: &str, total: String, segments: Vec<Segment>, note: &str) -> Bar {
    Bar {
        title: title.into(),
        total: total.into(),
        segments: ModelRc::from(Rc::new(VecModel::from(segments))),
        note: note.into(),
    }
}

fn memory_bar(s: &Snapshot, series: &Series, named: &[&App]) -> Bar {
    let total = s.ram_total;
    let mut segments: Vec<Segment> = named
        .iter()
        .map(|app| {
            let mut notes = Vec::new();
            if let Some(zswap) = app.zswap.filter(|&z| z > 0) {
                notes.push(i18n::incl_zswap(&bytes(zswap)));
            }
            if app.swap > 0 {
                notes.push(i18n::swap_note(&bytes(app.swap)));
            }
            app_segment(app, series[app.key.as_str()], app.ram, total, notes)
        })
        .collect();
    segments.extend(others(&s.apps, named, |a| a.ram, total));
    let c = &s.closed;
    let in_use = c.ram.saturating_sub(c.shmem + c.kernel + c.zswap);
    let parts = [
        (i18n::pick("Shared memory", "共享内存"), c.shmem),
        (i18n::pick("Kernel", "内核"), c.kernel),
        ("zswap", c.zswap),
        (i18n::pick("In use", "使用中"), in_use),
    ];
    // Its cache stays in File cache, as every app's does.
    let after = (c.file_cache > 0).then(|| i18n::in_file_cache(&bytes(c.file_cache)));
    segments.extend(closed_segment(c, c.ram, total).map(|segment| {
        Segment {
            parts: ModelRc::from(Rc::new(VecModel::from(
                parts
                    .iter()
                    .filter(|(_, size)| *size > 0)
                    .map(|&(label, size)| SegmentPart {
                        label: label.into(),
                        size: bytes(size).into(),
                    })
                    .collect::<Vec<_>>(),
            ))),
            after: strings(after.as_slice()),
            ..segment
        }
    }));
    let mut cache_notes = Vec::new();
    if s.kernel_caches > 0 {
        cache_notes.push(i18n::incl_kernel_caches(&bytes(s.kernel_caches)));
    }
    // What the kernel frees on its own sits last, next to Free.
    segments.extend([
        segment(
            SegmentKind::Zswap,
            i18n::platform_label(LABELS.compressed),
            s.zswap_pool,
            total,
            &[],
        ),
        if s.unsplit {
            segment(
                SegmentKind::Kernel,
                i18n::pick("Used, not split by app", "已用（未按应用拆分）"),
                s.kernel,
                total,
                &[],
            )
        } else {
            // The parts the system names: Windows' pools.
            let parts: Vec<String> = s
                .kernel_parts
                .iter()
                .filter(|(_, size)| *size > 0)
                .map(|(name, size)| format!("{} {}", i18n::kernel_part(name), bytes(*size)))
                .collect();
            segment(
                SegmentKind::Kernel,
                i18n::platform_label(LABELS.kernel),
                s.kernel,
                total,
                &parts,
            )
        },
        segment(
            SegmentKind::Cache,
            i18n::platform_label(LABELS.file_cache),
            s.file_cache,
            total,
            &cache_notes,
        ),
        segment(
            SegmentKind::Free,
            i18n::pick("Free", "可用"),
            s.free,
            total,
            &[],
        ),
    ]);
    if s.unsplit {
        // No apps: memory in use leads, where they would be.
        let kernel = segments.iter().position(|s| s.kind == SegmentKind::Kernel);
        let used = segments.remove(kernel.expect("added above"));
        segments.insert(0, used);
    }
    stack(&mut segments);
    // File cache frees itself on demand, so like Free it isn't used (#164): the solid part.
    let used = total.saturating_sub(s.free + s.file_cache);
    bar(
        i18n::pick("Memory", "内存"),
        i18n::used_of(&bytes(used), &bytes(total)),
        segments,
        "",
    )
}

/// The swap bar; its title alone where swap couldn't be read, which keeps the popup's other
/// lines reachable.
fn swap_bar(s: &Snapshot, series: &Series, named: &[&App]) -> Bar {
    let swap_title = i18n::platform_label(LABELS.swap);
    let Some((total, _)) = s.swap else {
        return bar(swap_title, String::new(), Vec::new(), "");
    };
    let mut segments: Vec<Segment> = named
        .iter()
        .map(|app| {
            let c = series[app.key.as_str()];
            app_segment(app, c, app.swap, total, Vec::new())
        })
        .collect();
    let used = swap_used(s);
    let free = if s.unsplit {
        segments.push(segment(
            SegmentKind::Other,
            i18n::pick("Used swap", "已用交换空间"),
            used,
            total,
            &[],
        ));
        i18n::pick("Free swap", "可用交换空间")
    } else if !s.capabilities.app_swap_and_cache {
        segments.push(segment(
            SegmentKind::Other,
            i18n::pick("In use", "使用中"),
            used,
            total,
            &[],
        ));
        i18n::pick("Free", "可用")
    } else {
        i18n::pick("Free swap", "可用交换空间")
    };
    segments.extend(others(&s.apps, named, |a| a.swap, total));
    segments.extend(closed_segment(&s.closed, s.closed.swap, total));
    segments.push(segment(
        SegmentKind::Free,
        free,
        total.saturating_sub(used),
        total,
        &[],
    ));
    stack(&mut segments);
    bar(
        swap_title,
        i18n::used_of(&bytes(used), &bytes(total)),
        segments,
        "",
    )
}

fn swap_used(s: &Snapshot) -> u64 {
    match s.swap {
        Some((_, used)) if s.unsplit || !s.capabilities.app_swap_and_cache => used,
        _ => s.apps.iter().map(|a| a.swap).sum::<u64>() + s.closed.swap,
    }
}

/// How long apps waited for memory, by `some avg10`.
#[derive(Debug, PartialEq)]
enum Pressure {
    None,
    Some,
    High,
}

fn pressure(avg10: f64) -> Pressure {
    if avg10 >= 10.0 {
        Pressure::High
    } else if avg10 >= 1.0 {
        Pressure::Some
    } else {
        Pressure::None
    }
}

/// An app as the swap popup names it: with the detail that tells instances apart
/// ("· guide35"), not a count ("17 agents").
fn swap_label(app: &App) -> String {
    match app.detail.starts_with('·') {
        true => format!("{} {}", short(&app.name), app.detail),
        false => short(&app.name),
    }
}

/// The Swap title's popup, "Memory pressure and swap": pressure, swap and where it is, then the
/// apps with the most swap (`most`, most first) with the RAM and swap closing each would free.
/// Where swap isn't split by app (Windows), "Page file and commit charge": those two rows.
fn swap_info(s: &Snapshot, series: &Series, most: &[&App]) -> SwapInfo {
    let by_app = s.capabilities.app_swap_and_cache;
    let used = swap_used(s);
    let row = |key: &str, strong: &str, value: String| InfoRow {
        key: key.into(),
        strong: strong.into(),
        value: value.into(),
    };
    let mut rows = Vec::new();
    if let Some(p) = s.pressure {
        let level = match pressure(p) {
            Pressure::High => i18n::pick("High", "高"),
            Pressure::Some => i18n::pick("Some", "轻度"),
            Pressure::None => i18n::pick("None", "无"),
        };
        rows.push(row(
            i18n::pick("Pressure", "压力"),
            level,
            i18n::pressure_waiting(p),
        ));
    }
    if let Some((total, _)) = s.swap {
        rows.push(row(
            i18n::platform_label(LABELS.swap),
            "",
            i18n::of_total(&bytes(used), &bytes(total)),
        ));
    }
    if let Some((charge, limit)) = s.commit {
        let commit = i18n::of_total(&bytes(charge), &bytes(limit));
        rows.push(row(i18n::pick("Commit charge", "提交大小"), "", commit));
    }
    if by_app && s.swap.is_some() && used > 0 {
        let stored = s.zswap.as_ref().map_or(0, |z| z.stored);
        if let Some(z) = &s.zswap {
            let zswap = i18n::zswap_in_ram(&bytes(z.stored), &bytes(z.pool));
            rows.push(row("zswap", "", zswap));
        }
        rows.push(row(
            i18n::pick("On disk", "磁盘上"),
            "",
            bytes(used.saturating_sub(stored)),
        ));
    }
    // RAM in use and swap, not file cache: the kernel frees that anyway when it needs to.
    let top: Vec<SwapHolder> = most
        .iter()
        .take(if by_app { MOST_IN_SWAP } else { 0 })
        .map(|app| {
            let (kind, colour) = match series.get(app.key.as_str()) {
                Some(&c) => (SegmentKind::App, c as i32),
                None => (SegmentKind::Other, 0),
            };
            SwapHolder {
                kind,
                series: colour,
                name: swap_label(app).into(),
                ram: bytes(app.ram).into(),
                swap: bytes(app.swap).into(),
            }
        })
        .collect();
    SwapInfo {
        title: match by_app {
            true => i18n::pick("Memory pressure and swap", "内存压力与交换空间").into(),
            false => i18n::swap_and_commit_title(LABELS.swap).into(),
        },
        high: s.pressure.is_some_and(|p| pressure(p) == Pressure::High),
        rows: ModelRc::from(Rc::new(VecModel::from(rows))),
        top: ModelRc::from(Rc::new(VecModel::from(top))),
    }
}

/// Bar title on the VRAM tab: `"<Exact GPU Name> VRAM"`, falling back to `"<Vendor> GPU VRAM"`.
fn gpu_bar_title(name: Option<&str>, vendor: &str) -> String {
    i18n::gpu_bar_title(name, vendor)
}

/// VRAM by app from NVML's per-process figures (on Windows, the GPU counters'), the rest of the
/// used VRAM as "Driver and other". Empty while the GPU sleeps or its driver doesn't answer.
fn vram_bar(s: &Snapshot, series: &Series, named: &[&App]) -> Option<Bar> {
    let nvidia_title = || gpu_bar_title(s.nvidia_name.as_deref(), "NVIDIA");
    let Some((used, total)) = s.vram else {
        if s.nvidia_unavailable {
            let note = i18n::pick("The NVIDIA driver is not answering", "NVIDIA 驱动无响应");
            return Some(bar(
                &nvidia_title(),
                unavailable_label().into(),
                Vec::new(),
                note,
            ));
        }
        return s.gpu_asleep.then(|| {
            bar(
                &nvidia_title(),
                i18n::pick("GPU asleep", "GPU 休眠中").into(),
                Vec::new(),
                "",
            )
        });
    };
    let igpu = s.igpu.as_ref().filter(|g| g.vram);
    let vram = |app: &App| app.vram.unwrap_or(0);
    let mut segments: Vec<Segment> = named
        .iter()
        .map(|app| {
            let busy = if igpu.is_some() {
                app.igpu_percent
            } else {
                app.gpu_percent
            };
            let notes: Vec<String> = busy
                .map(|p| format!("GPU {}", percent(p)))
                .into_iter()
                .collect();
            app_segment(app, series[app.key.as_str()], vram(app), total, notes)
        })
        .collect();
    segments.extend(others(&s.apps, named, vram, total));
    let apps: u64 = s.apps.iter().map(vram).sum();
    let unattributed = used.saturating_sub(apps);
    if unattributed > 0 {
        segments.push(segment(
            SegmentKind::Kernel,
            if s.unsplit {
                i18n::pick("Used", "已用")
            } else {
                i18n::pick("Driver and other", "驱动程序及其他")
            },
            unattributed,
            total,
            &[],
        ));
    }
    segments.push(segment(
        SegmentKind::Free,
        i18n::pick("Free", "可用"),
        total.saturating_sub(used.max(apps)),
        total,
        &[],
    ));
    stack(&mut segments);
    let title = match igpu {
        Some(g) => gpu_bar_title(g.name.as_deref(), &g.vendor),
        None => nvidia_title(),
    };
    Some(bar(
        &title,
        i18n::used_of(&bytes(used), &bytes(total)),
        segments,
        "",
    ))
}

/// The Intel or AMD GPU's memory by app (and driver/other when whole-device usage is known),
/// scaled against its total available memory ceiling when known (`igpu.memory_total`) with a
/// dashed `Free` segment to match the dGPU VRAM bar. Falls back to `<used> used` when no total
/// capacity is known. None for a card whose memory is the VRAM bar (`igpu.vram == true`).
fn igpu_bar(s: &Snapshot, series: &Series, named: &[&App]) -> Option<Bar> {
    let igpu = s.igpu.as_ref().filter(|g| !g.vram)?;
    let memory = |app: &App| app.igpu_memory.unwrap_or(0);
    let apps: u64 = s.apps.iter().map(memory).sum();
    let used = igpu.memory_used.unwrap_or(apps);
    let capacity = igpu.memory_total.filter(|&t| t > 0);
    let bar_total = capacity.unwrap_or_else(|| used.max(apps));
    let mut segments: Vec<Segment> = named
        .iter()
        .map(|app| {
            let notes: Vec<String> = app
                .igpu_percent
                .map(|p| format!("GPU {}", percent(p)))
                .into_iter()
                .collect();
            app_segment(app, series[app.key.as_str()], memory(app), bar_total, notes)
        })
        .collect();
    segments.extend(others(&s.apps, named, memory, bar_total));
    let unattributed = used.saturating_sub(apps);
    if unattributed > 0 {
        segments.push(segment(
            SegmentKind::Kernel,
            if s.unsplit {
                i18n::pick("Used", "已用")
            } else {
                i18n::pick("Driver and other", "驱动程序及其他")
            },
            unattributed,
            bar_total,
            &[],
        ));
    }
    if let Some(total) = capacity {
        segments.push(segment(
            SegmentKind::Free,
            i18n::pick("Free", "可用"),
            total.saturating_sub(used.max(apps)),
            total,
            &[],
        ));
    }
    stack(&mut segments);
    let total_label = match capacity {
        Some(total) => i18n::used_of(&bytes(used), &bytes(total)),
        None => i18n::used_only(&bytes(used)),
    };
    Some(bar(
        &i18n::igpu_bar_title(igpu.name.as_deref(), &igpu.vendor),
        total_label,
        segments,
        "",
    ))
}

/// The fixed graphed figures of a reading, in `Measure` order: CPU and GPU as shares of the
/// whole, Disk and Network (down, up) in bytes/s. A sleeping GPU has none.
fn readings(s: &Snapshot) -> [Option<f32>; crate::history::MEASURES] {
    [
        s.cpu_used.map(|cpu| cpu / s.cpu_cores.max(1) as f32),
        s.nvidia_percent
            .filter(|_| !s.gpu_asleep)
            .map(|p| p / 100.0),
        s.igpu.as_ref().map(|g| g.percent / 100.0),
        s.disk_per_s.map(|d| d as f32),
        s.sys_net_per_s.map(|(down, _)| down as f32),
        s.sys_net_per_s.map(|(_, up)| up as f32),
    ]
}

fn tile(name: &str, value: String, unit: String, graph: Option<(&History, Measure)>) -> Tile {
    let (line, area) = graph
        .map(|(h, measure)| h.graph(measure))
        .unwrap_or_default();
    Tile {
        name: name.into(),
        value: value.into(),
        unit: unit.into(),
        graphed: graph.is_some(),
        line: line.into(),
        area: area.into(),
        ..Tile::default()
    }
}

/// A tile whose reading failed: it says so, with no figure and no graph.
fn unavailable(name: &str) -> Tile {
    tile(name, String::new(), unavailable_label().into(), None)
}

fn unavailable_label() -> &'static str {
    i18n::pick("unavailable", "不可用")
}

fn tiles(s: &Snapshot, history: &History) -> Vec<Tile> {
    let mut tiles = vec![match s.cpu_used {
        Some(cpu) => tile(
            "CPU",
            format!("{cpu:.1}"),
            i18n::of_cores(s.cpu_cores),
            Some((history, Measure::Cpu)),
        ),
        None => unavailable("CPU"),
    }];
    // A sleeping or silent GPU keeps its tile, saying so in place of the figures and graphs not
    // read (no value: the words need the tile's width). VRAM lives in the VRAM tab.
    if s.nvidia_unavailable {
        tiles.push(match &s.igpu {
            Some(igpu) => igpu_tile(
                igpu,
                history,
                tile(
                    "GPU",
                    String::new(),
                    i18n::pick("NVIDIA n/a", "NVIDIA 不可用").into(),
                    None,
                ),
            ),
            None => unavailable("GPU"),
        });
    } else if let Some(nvidia) = s.nvidia_percent {
        let (value, unit) = if s.gpu_asleep {
            (String::new(), i18n::pick("NVIDIA asleep", "NVIDIA 休眠中"))
        } else {
            (percent(nvidia), "NVIDIA")
        };
        let graph = (!s.gpu_asleep).then_some((history, Measure::Gpu));
        let gpu = match &s.igpu {
            Some(igpu) => igpu_tile(igpu, history, tile("GPU", value, unit.into(), graph)),
            None => tile("GPU", value, unit.into(), graph),
        };
        tiles.push(gpu);
    } else if let Some(igpu) = &s.igpu {
        tiles.push(igpu_tile(igpu, history, Tile::default()));
    }
    tiles.push(disk_tile(s, history));
    tiles.push(network_tile(s, history));
    tiles
}

fn disk_tile(s: &Snapshot, history: &History) -> Tile {
    let disk_name = i18n::pick("Disk", "磁盘");
    let rw_unit = i18n::pick("MB/s read + write", "MB/s 读写");
    match s.disks.as_slice() {
        [] => match s.disk_per_s {
            Some(disk) => tile(
                disk_name,
                format!("{:.1}", disk as f64 / MB),
                rw_unit.into(),
                Some((history, Measure::Disk)),
            ),
            None => unavailable(disk_name),
        },
        [only] => {
            let (line, area) = history.graph_disk(&only.id);
            Tile {
                name: disk_name.into(),
                value: format!("{:.1}", only.bytes_per_s as f64 / MB).into(),
                unit: rw_unit.into(),
                graphed: true,
                line: line.into(),
                area: area.into(),
                ..Tile::default()
            }
        }
        many => {
            let (first, second) = pick_two_disks(many, history);
            let (line, area, line2) = history.graph_disk_pair(&first.id, &second.id);
            Tile {
                name: disk_name.into(),
                value: tile_rate(first.bytes_per_s).into(),
                unit: first.label.as_str().into(),
                graphed: true,
                line: line.into(),
                area: area.into(),
                value2: tile_rate(second.bytes_per_s).into(),
                unit2: second.label.as_str().into(),
                line2: line2.into(),
                compact: true,
            }
        }
    }
}

/// Picks the two physical disks to display when a machine has two or more: for 3+ disks, selects
/// the two most active over the last 60 s (by peak bytes/s, breaking ties by device/mount order),
/// then returns the chosen pair in their original device/mount order so labels and series colors
/// do not swap back and forth when relative speeds cross.
fn pick_two_disks<'a>(disks: &'a [DiskRate], history: &History) -> (&'a DiskRate, &'a DiskRate) {
    if disks.len() == 2 {
        return (&disks[0], &disks[1]);
    }
    let mut ranked: Vec<(usize, &DiskRate, f32)> = disks
        .iter()
        .enumerate()
        .map(|(i, d)| (i, d, history.disk_peak(&d.id).max(d.bytes_per_s as f32)))
        .collect();
    ranked.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    let mut top = [ranked[0], ranked[1]];
    top.sort_by_key(|(i, _, _)| *i);
    (top[0].1, top[1].1)
}

fn network_tile(s: &Snapshot, history: &History) -> Tile {
    let net_name = i18n::pick("Network", "网络");
    let Some((down, up)) = s.sys_net_per_s else {
        return unavailable(net_name);
    };
    let (line, area, line2) = history.graph_network();
    Tile {
        name: net_name.into(),
        value: tile_rate(down).into(),
        unit: i18n::pick("Down", "下载").into(),
        graphed: true,
        line: line.into(),
        area: area.into(),
        value2: tile_rate(up).into(),
        unit2: i18n::pick("Up", "上传").into(),
        line2: line2.into(),
        compact: true,
    }
}

/// Compact throughput string for dual-series tiles (Network and multi-disk Disk): always carries
/// its unit (`"0 B/s"`, `"420 KB/s"`, `"12.4 MB/s"`) so the label below can stay short.
fn tile_rate(n: u64) -> String {
    match n {
        0 => "0 B/s".into(),
        n => bytes(n) + "/s",
    }
}

/// The GPU tile with the Intel or AMD GPU first and the NVIDIA one, `nvidia`, beside it (a
/// default tile for none): two figures, the iGPU's graph filled and the NVIDIA one's a line.
fn igpu_tile(igpu: &Igpu, history: &History, nvidia: Tile) -> Tile {
    let own = tile(
        "GPU",
        percent(igpu.percent),
        igpu.vendor.clone(),
        Some((history, Measure::Igpu)),
    );
    Tile {
        value2: nvidia.value,
        unit2: nvidia.unit,
        line2: nvidia.line,
        ..own
    }
}

const KB: f64 = 1024.0;
const MB: f64 = KB * 1024.0;
const GB: f64 = MB * 1024.0;
const TB: f64 = GB * 1024.0;

/// Binary sizes with KDE's short unit names: "1.2 TB", "2.7 GB", "441 MB", "5.8 MB", "102 KB".
pub fn bytes(n: u64) -> String {
    let n = n as f64;
    // A unit steps up at 1000 of the one below, so no figure needs four digits.
    let (value, unit) = if n >= 1000.0 * GB {
        (n / TB, "TB")
    } else if n >= 1000.0 * MB {
        (n / GB, "GB")
    } else if n >= 1000.0 * KB {
        (n / MB, "MB")
    } else if n >= 1000.0 {
        (n / KB, "KB")
    } else if n == 0.0 {
        return "0".into();
    } else {
        (n, "B")
    };
    if matches!(unit, "TB" | "GB") || value < 10.0 && unit != "B" {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

fn rate(n: u64) -> String {
    match n {
        0 => "0".into(),
        n => bytes(n) + "/s",
    }
}

fn cores(n: f32) -> String {
    format!("{n:.2}")
}

/// Why an app's Intel or AMD GPU figure is "n/a": its processes run with extra privileges (KWin),
/// so the kernel keeps their GPU clients from other programs.
fn igpu_hidden(tile_counts_it: bool) -> String {
    i18n::igpu_hidden(tile_counts_it)
}

fn percent(n: f32) -> String {
    format!("{n:.0}%")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_kde() {
        assert_eq!(bytes(0), "0");
        assert_eq!(bytes(104_448), "102 KB");
        assert_eq!(bytes(6_081_741), "5.8 MB");
        assert_eq!(bytes(462_422_016), "441 MB");
        assert_eq!(bytes(2_899_102_924), "2.7 GB");
        assert_eq!(bytes(16_428_249_088), "15.3 GB");
        assert_eq!(bytes(1013 * 1024 * 1024), "1.0 GB");
        assert_eq!(bytes(1268 * 1024 * 1024 * 1024), "1.2 TB");
        assert_eq!(bytes(2 * 1024 * 1024 * 1024 * 1024), "2.0 TB");
    }

    #[test]
    fn long_names_are_cut() {
        assert_eq!(short("Steam"), "Steam");
        let long = "[systemd-run] /home/s_sebb/.local/bin/claude-t3 --output-format stream-json";
        assert_eq!(short(long), "[systemd-run] /home/s_sebb/.local/bin/cl…");
    }

    #[test]
    fn colour_follows_its_app_not_its_rank() {
        let mut colours = Colours::default();
        assert_eq!(colours.assign(&["a", "b", "c", "d", "e"]), [0, 1, 2, 3, 4]);
        // b overtakes a; f replaces c, which left the top five, and takes c's colour.
        assert_eq!(colours.assign(&["b", "a", "f", "d", "e"]), [1, 0, 2, 3, 4]);
        assert_eq!(colours.assign(&["e", "d"]), [4, 3]);
        assert_eq!(colours.assign(&["g", "e", "h"]), [0, 4, 1]);
    }

    #[test]
    fn ram_bar_adds_up_to_total_ram() {
        let s = crate::sample::snapshot();
        let shown = View::default().update(s);
        let sum: f32 = slint::Model::iter(&shown.memory.segments)
            .map(|seg| seg.fraction)
            .sum();
        assert!((sum - 1.0).abs() < 1e-4, "RAM bar sums to {sum}");
        let sum: f32 = slint::Model::iter(&shown.swap.segments)
            .map(|seg| seg.fraction)
            .sum();
        assert!((sum - 1.0).abs() < 1e-4, "swap bar sums to {sum}");

        // #147: parts that claim more than total RAM shrink to fit, and an empty part leaves
        // the bar and its legend.
        let mut s = crate::sample::snapshot();
        s.free = s.ram_total;
        s.kernel = 0;
        let shown = View::default().update(s);
        let segments: Vec<_> = slint::Model::iter(&shown.memory.segments).collect();
        let sum: f32 = segments.iter().map(|seg| seg.fraction).sum();
        assert!((sum - 1.0).abs() < 1e-4, "RAM bar sums to {sum}");
        assert!(segments.iter().all(|seg| seg.kind != SegmentKind::Kernel));
        let free = segments.last().unwrap();
        assert_eq!(
            (free.name.as_str(), free.size.as_str()),
            ("Free", "15.3 GB")
        );
        // Free and File cache alone claim more than the total: nothing is used.
        assert_eq!(shown.memory.total, "0 used of 15.3 GB");

        // An app alone claims twice the total: its legend keeps its size, its tooltip the share
        // of the bar it fills.
        let mut s = crate::sample::snapshot();
        s.apps[0].ram = 2 * s.ram_total;
        let shown = View::default().update(s);
        let first = slint::Model::row_data(&shown.memory.segments, 0).unwrap();
        assert_eq!(first.size, "30.6 GB");
        let percent = (first.fraction * 100.0).round();
        assert!(percent < 100.0);
        assert_eq!(first.tip, format!("30.6 GB · {percent}%"));

        // No swap to share out, yet apps read with some: they stay in the legend, without width.
        let mut s = crate::sample::snapshot();
        s.swap = Some((0, 0));
        let shown = View::default().update(s);
        let swap: Vec<_> = slint::Model::iter(&shown.swap.segments).collect();
        assert!(swap.iter().any(|seg| seg.kind == SegmentKind::App));
        assert!(swap.iter().all(|seg| seg.fraction == 0.0));
    }

    #[test]
    fn vram_bar_keeps_ram_colours_and_sleeps_empty() {
        let s = crate::sample::snapshot();
        let shown = View::default().update(s);
        let ram: Vec<_> = slint::Model::iter(&shown.memory.segments).collect();
        let vram_bar = shown.vram.unwrap();
        assert_eq!(vram_bar.title, "NVIDIA GeForce RTX 4060 Laptop GPU VRAM");
        assert_eq!(vram_bar.total, "307 MB used of 8.0 GB");
        let vram: Vec<_> = slint::Model::iter(&vram_bar.segments).collect();
        let names: Vec<&str> = vram.iter().map(|seg| seg.name.as_str()).collect();
        assert_eq!(
            names,
            ["Zen Browser", "T3 Code", "KWin", "Driver and other", "Free"]
        );
        let colour =
            |segs: &[Segment], name: &str| segs.iter().find(|seg| seg.name == name).unwrap().series;
        assert_eq!(colour(&vram, "Zen Browser"), colour(&ram, "Zen Browser"));
        let sum: f32 = vram.iter().map(|seg| seg.fraction).sum();
        assert!((sum - 1.0).abs() < 1e-4, "VRAM bar sums to {sum}");

        let asleep = View::default().update(crate::sample::asleep());
        let bar = asleep.vram.unwrap();
        assert_eq!(bar.title, "NVIDIA GeForce RTX 4060 Laptop GPU VRAM");
        assert_eq!(bar.total, "GPU asleep");
        assert_eq!(slint::Model::row_count(&bar.segments), 0);
        // The left rail has CPU, GPU, Disk, Network (no VRAM tile); GPU shows NVIDIA asleep.
        let tile_names: Vec<_> = asleep.tiles.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(tile_names, ["CPU", "GPU", "Disk", "Network"]);
        let tiles: Vec<_> = asleep
            .tiles
            .iter()
            .map(|t| (t.name.as_str(), t.value2.as_str(), t.unit2.as_str()))
            .collect();
        assert!(tiles.contains(&("GPU", "", "NVIDIA asleep")));
        assert_eq!(asleep.tiles[1].line2, "");
        // All 4 tiles stay graphed (the Intel GPU keeps its graph while NVIDIA sleeps).
        let graphed: Vec<_> = asleep.tiles.iter().map(|t| t.graphed).collect();
        assert_eq!(graphed, [true, true, true, true]);
        assert!(
            asleep
                .rows
                .iter()
                .all(|r| r.gpu.as_str() == NONE && r.vram.as_str() == NONE)
        );
        let none = Snapshot {
            vram: None,
            nvidia_percent: None,
            nvidia_name: None,
            ..crate::sample::snapshot()
        };
        assert!(View::default().update(none).vram.is_none());
    }

    #[test]
    fn an_intel_gpu_shares_the_gpu_tile_and_gets_its_own_column() {
        let mut view = View::default();
        let minute = crate::sample::minute(crate::sample::snapshot, Instant::now());
        let shown = minute.into_iter().map(|s| view.update(s)).last().unwrap();
        assert_eq!(shown.igpu, "Intel");
        let gpu = &shown.tiles[1];
        // Left-rail GPU tile keeps short vendor legends, never the long model name.
        let texts = [&gpu.value, &gpu.unit, &gpu.value2, &gpu.unit2].map(|t| t.to_string());
        assert_eq!(texts, ["14%", "Intel", "0%", "NVIDIA"]);
        // A line each: Intel's (filled), NVIDIA's beside it.
        assert!(!gpu.line.is_empty() && !gpu.area.is_empty() && !gpu.line2.is_empty());
        let cell = |shown: &Shown, name: &str| {
            let row = shown.rows.iter().find(|r| r.name == name).unwrap();
            (row.igpu.to_string(), row.gpu.to_string())
        };
        assert_eq!(cell(&shown, "Zen Browser"), ("4%".into(), "2%".into()));
        // KWin's clients can't be read: unknown, not none, and the cell says why.
        assert_eq!(cell(&shown, "KWin"), (NA.into(), "1%".into()));
        let kwin = shown.rows.iter().find(|r| r.name == "KWin").unwrap();
        assert_eq!(kwin.igpu_tip, "Privileged: unreadable\nIn the GPU tile");
        let zen = shown.rows.iter().find(|r| r.name == "Zen Browser").unwrap();
        assert_eq!(zen.igpu_tip, "");
        assert_eq!(cell(&shown, "Discord"), (NONE.into(), NONE.into()));
        // Its memory bar (#96, #179, #189): exact GPU name + "available memory", total capacity
        // and dashed Free segment matching the dGPU VRAM bar.
        let bar = shown.igpu_memory.as_ref().unwrap();
        assert_eq!(bar.title, "Intel Iris Xe Graphics available memory");
        assert_eq!(bar.total, "976 MB used of 7.6 GB");
        assert_eq!(
            names(bar),
            [
                "Zen Browser",
                "Plasma Workspace",
                "T3 Code",
                "WeChat",
                "Steam",
                "Free"
            ]
        );
        let segs: Vec<_> = slint::Model::iter(&bar.segments).collect();
        assert_eq!(segs.last().unwrap().kind, SegmentKind::Free);
        let sum: f32 = segs.iter().map(|s| s.fraction).sum();
        assert!((sum - 1.0).abs() < 1e-4);

        // Fallback title when exact model name is unavailable.
        let mut fallback = crate::sample::snapshot();
        fallback.nvidia_name = None;
        fallback.igpu.as_mut().unwrap().name = None;
        let fallback_shown = View::default().update(fallback);
        assert_eq!(fallback_shown.vram.unwrap().title, "NVIDIA GPU VRAM");
        assert_eq!(
            fallback_shown.igpu_memory.unwrap().title,
            "Intel GPU available memory"
        );

        // Sorted by it, the busiest first.
        let mut view = View {
            sort: Sort::default().click(Column::Igpu),
            ..View::default()
        };
        let sorted = view.update(crate::sample::snapshot());
        assert_eq!(sorted.rows[0].name, "Zen Browser");
        assert_eq!(sorted.rows[1].name, "Plasma Workspace");

        // Without one the tile and table stay as they were.
        let plain = View::default().update(Snapshot {
            igpu: None,
            ..crate::sample::snapshot()
        });
        assert_eq!(plain.igpu, "");
        assert!(plain.igpu_memory.is_none());
        let gpu = &plain.tiles[1];
        assert_eq!(
            (gpu.value.as_str(), gpu.unit.as_str(), gpu.unit2.as_str()),
            ("0%", "NVIDIA", "")
        );
        // Without an NVIDIA GPU the tile shows the Intel one alone.
        let intel = View::default().update(Snapshot {
            nvidia_percent: None,
            vram: None,
            ..crate::sample::snapshot()
        });
        let gpu = &intel.tiles[1];
        assert_eq!(
            (gpu.value.as_str(), gpu.unit.as_str(), gpu.unit2.as_str()),
            ("14%", "Intel", "")
        );

        // An AMD card with 1 GB or more of its own and no NVIDIA one (Windows): its memory is
        // the VRAM bar, named after it, and has no bar of its own.
        let mut amd = crate::sample::snapshot();
        amd.nvidia_percent = None;
        amd.vram = Some((2 << 30, 8 << 30));
        let igpu = amd.igpu.as_mut().unwrap();
        igpu.vendor = "AMD".into();
        igpu.name = Some("AMD Radeon RX 7800 XT".into());
        igpu.vram = true;
        let shown = View::default().update(amd);
        assert!(shown.igpu_memory.is_none());
        let bar = shown.vram.unwrap();
        assert_eq!(bar.title, "AMD Radeon RX 7800 XT VRAM");
        assert_eq!(bar.total, "2.0 GB used of 8.0 GB");
        let tiles: Vec<_> = shown.tiles.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(tiles, ["CPU", "GPU", "Disk", "Network"]);
    }

    #[test]
    fn igpu_bar_matches_dgpu_vram_bar_across_capacities_driver_usage_clamping_and_locales() {
        // Whole-device adapter usage exceeding app sum: adds "Driver and other" + "Free".
        let mut s = crate::sample::snapshot();
        let igpu = s.igpu.as_mut().unwrap();
        igpu.memory_used = Some(2 << 30);
        igpu.memory_total = Some(8 << 30);
        let shown = View::default().update(s);
        let bar = shown.igpu_memory.unwrap();
        assert_eq!(bar.total, "2.0 GB used of 8.0 GB");
        assert_eq!(
            names(&bar),
            [
                "Zen Browser",
                "Plasma Workspace",
                "T3 Code",
                "WeChat",
                "Steam",
                "Driver and other",
                "Free",
            ]
        );
        let segs: Vec<_> = slint::Model::iter(&bar.segments).collect();
        assert_eq!(segs[5].kind, SegmentKind::Kernel);
        assert_eq!(segs[6].kind, SegmentKind::Free);
        assert_eq!(segs[6].size, "6.0 GB");
        let sum: f32 = segs.iter().map(|seg| seg.fraction).sum();
        assert!((sum - 1.0).abs() < 1e-4);

        // Simplified Chinese labels for iGPU bar, "Driver and other", and "Free".
        i18n::set(i18n::Language::ZhCn);
        let mut zh = crate::sample::snapshot();
        zh.igpu.as_mut().unwrap().memory_used = Some(2 << 30);
        zh.igpu.as_mut().unwrap().memory_total = Some(8 << 30);
        let zh_bar = View::default().update(zh).igpu_memory.unwrap();
        assert_eq!(zh_bar.title, "Intel Iris Xe Graphics 可用内存");
        assert_eq!(zh_bar.total, "已用 2.0 GB / 共 8.0 GB");
        assert_eq!(
            names(&zh_bar),
            [
                "Zen Browser",
                "Plasma Workspace",
                "T3 Code",
                "WeChat",
                "Steam",
                "驱动程序及其他",
                "可用",
            ]
        );
        // Chinese fallback when memory_total is unknown.
        let mut zh_fallback = crate::sample::snapshot();
        zh_fallback.igpu.as_mut().unwrap().memory_total = None;
        let zh_fb_bar = View::default().update(zh_fallback).igpu_memory.unwrap();
        assert_eq!(zh_fb_bar.total, "已用 976 MB");
        assert!(slint::Model::iter(&zh_fb_bar.segments).all(|seg| seg.kind != SegmentKind::Free));
        i18n::set(i18n::Language::En);

        // Adapter usage below sum of apps (shared surfaces): no "Driver and other", Free shrinks
        // cleanly by max(used, apps), fractions still sum to 1.0.
        let mut s = crate::sample::snapshot();
        s.igpu.as_mut().unwrap().memory_used = Some(500 << 20);
        s.igpu.as_mut().unwrap().memory_total = Some(8 << 30);
        let bar = View::default().update(s).igpu_memory.unwrap();
        assert_eq!(bar.total, "500 MB used of 8.0 GB");
        assert!(slint::Model::iter(&bar.segments).all(|seg| seg.kind != SegmentKind::Kernel));
        let segs: Vec<_> = slint::Model::iter(&bar.segments).collect();
        assert_eq!(segs.last().unwrap().kind, SegmentKind::Free);
        let sum: f32 = segs.iter().map(|seg| seg.fraction).sum();
        assert!((sum - 1.0).abs() < 1e-4);

        // Used exceeds total capacity: Free is omitted and segments scale down to sum to 1.0.
        let mut s = crate::sample::snapshot();
        s.igpu.as_mut().unwrap().memory_used = Some(2 << 30);
        s.igpu.as_mut().unwrap().memory_total = Some(512 << 20);
        let bar = View::default().update(s).igpu_memory.unwrap();
        assert_eq!(bar.total, "2.0 GB used of 512 MB");
        let segs: Vec<_> = slint::Model::iter(&bar.segments).collect();
        assert!(segs.iter().all(|seg| seg.kind != SegmentKind::Free));
        let sum: f32 = segs.iter().map(|seg| seg.fraction).sum();
        assert!((sum - 1.0).abs() < 1e-4);

        // Fallback when memory_total is None or Some(0): "<used> used" with no Free segment.
        for total in [None, Some(0)] {
            let mut s = crate::sample::snapshot();
            s.igpu.as_mut().unwrap().memory_total = total;
            let bar = View::default().update(s).igpu_memory.unwrap();
            assert_eq!(bar.total, "976 MB used");
            assert_eq!(
                names(&bar),
                [
                    "Zen Browser",
                    "Plasma Workspace",
                    "T3 Code",
                    "WeChat",
                    "Steam"
                ]
            );
            let sum: f32 = slint::Model::iter(&bar.segments).map(|s| s.fraction).sum();
            assert!((sum - 1.0).abs() < 1e-4);
        }

        // Zero used with known total capacity: 100% Free segment.
        let mut s = crate::sample::snapshot();
        for app in &mut s.apps {
            app.igpu_memory = None;
        }
        s.igpu.as_mut().unwrap().memory_used = Some(0);
        s.igpu.as_mut().unwrap().memory_total = Some(8 << 30);
        let bar = View::default().update(s).igpu_memory.unwrap();
        assert_eq!(bar.total, "0 used of 8.0 GB");
        assert_eq!(names(&bar), ["Free"]);
        let free = slint::Model::row_data(&bar.segments, 0).unwrap();
        assert_eq!(free.kind, SegmentKind::Free);
        assert!((free.fraction - 1.0).abs() < 1e-4);

        // Unsplit system with whole-device iGPU usage: "Used" + "Free", matching vram_bar.
        let mut s = crate::sample::unsplit();
        s.igpu.as_mut().unwrap().memory_used = Some(1 << 30);
        s.igpu.as_mut().unwrap().memory_total = Some(8 << 30);
        let bar = View::default().update(s).igpu_memory.unwrap();
        assert_eq!(bar.total, "1.0 GB used of 8.0 GB");
        assert_eq!(names(&bar), ["Used", "Free"]);
    }

    #[test]
    fn disk_tile_handles_one_two_and_three_plus_disks_and_network_tile_shows_down_up() {
        // 2 disks + Network Down/Up over a minute.
        let mut view = View::default();
        let minute = crate::sample::minute(crate::sample::snapshot, Instant::now());
        let shown = minute.into_iter().map(|s| view.update(s)).last().unwrap();
        let disk = &shown.tiles[2];
        assert_eq!(disk.name, "Disk");
        assert_eq!(
            [&disk.value, &disk.unit, &disk.value2, &disk.unit2].map(|t| t.as_str()),
            ["7.6 MB/s", "/", "1.4 MB/s", "Storage"]
        );
        assert!(
            disk.compact
                && !disk.line.is_empty()
                && !disk.area.is_empty()
                && !disk.line2.is_empty()
        );

        let net = &shown.tiles[3];
        assert_eq!(net.name, "Network");
        assert_eq!(
            [&net.value, &net.unit, &net.value2, &net.unit2].map(|t| t.as_str()),
            ["12 MB/s", "Down", "1.8 MB/s", "Up"]
        );
        assert!(
            net.compact && !net.line.is_empty() && !net.area.is_empty() && !net.line2.is_empty()
        );

        // Single physical disk -> clean single-series Disk tile.
        let mut single = crate::sample::snapshot();
        single.disks.truncate(1);
        let shown_single = View::default().update(single);
        let disk = &shown_single.tiles[2];
        assert_eq!(
            (
                disk.value.as_str(),
                disk.unit.as_str(),
                disk.unit2.as_str(),
                disk.compact
            ),
            ("7.6", "MB/s read + write", "", false)
        );

        // 3+ physical disks: all idle -> ties break by device/mount order (`/` and `ssd1` first);
        // once `ssd2` bursts, `/` and `ssd2` are chosen and stay in stable device/mount order even
        // when their relative speeds cross (no label/color thrashing).
        let start = Instant::now();
        let mut view = View::default();
        let make3 = |offset_secs, r0, r1, r2| {
            let mut s = crate::sample::snapshot();
            s.taken = start + std::time::Duration::from_secs(offset_secs);
            s.disks = vec![
                DiskRate {
                    id: "nvme0n1".into(),
                    label: "/".into(),
                    bytes_per_s: r0,
                },
                DiskRate {
                    id: "nvme1n1".into(),
                    label: "ssd1".into(),
                    bytes_per_s: r1,
                },
                DiskRate {
                    id: "nvme2n1".into(),
                    label: "ssd2".into(),
                    bytes_per_s: r2,
                },
            ];
            s
        };
        let idle = view.update(make3(0, 0, 0, 0));
        assert_eq!(
            (idle.tiles[2].unit.as_str(), idle.tiles[2].unit2.as_str()),
            ("/", "ssd1")
        );

        let ssd2_faster = view.update(make3(2, 5 << 20, 0, 20 << 20));
        assert_eq!(
            (
                ssd2_faster.tiles[2].unit.as_str(),
                ssd2_faster.tiles[2].unit2.as_str()
            ),
            ("/", "ssd2")
        );

        let root_faster = view.update(make3(4, 30 << 20, 0, 10 << 20));
        assert_eq!(
            (
                root_faster.tiles[2].unit.as_str(),
                root_faster.tiles[2].unit2.as_str()
            ),
            ("/", "ssd2")
        );
    }

    fn names(bar: &Bar) -> Vec<String> {
        slint::Model::iter(&bar.segments)
            .map(|seg| seg.name.to_string())
            .collect()
    }

    /// Every app row, with the "N more apps" fold open.
    fn app_rows(view: &mut View) -> Vec<Row> {
        view.toggle(MORE);
        let rows = view.render().rows;
        view.toggle(MORE);
        rows.into_iter()
            .filter(|r| r.kind == RowKind::App)
            .collect()
    }

    #[test]
    fn table_sorts_by_each_column_both_ways_ties_in_ram_order() {
        let s = crate::sample::snapshot();
        let by_name = |name: &str| s.apps.iter().position(|a| a.name == name).unwrap();
        let mut view = View::default();
        view.update(crate::sample::snapshot());
        for column in Column::ALL {
            for ascending in [false, true] {
                view.sort = Sort { column, ascending };
                let rows = app_rows(&mut view);
                assert_eq!(rows.len(), s.apps.len());
                for pair in rows.windows(2) {
                    let (a, b) = (by_name(&pair[0].name), by_name(&pair[1].name));
                    let (va, vb) = (column.value(&s.apps[a]), column.value(&s.apps[b]));
                    let ordered = if ascending { va <= vb } else { va >= vb };
                    assert!(ordered, "{column:?} {ascending}: {va} then {vb}");
                    if va == vb {
                        assert!(a < b, "{column:?} tie out of RAM order");
                    }
                }
            }
        }
        // The fold holds whatever the order puts last.
        view.sort = Sort {
            column: Column::Swap,
            ascending: false,
        };
        let rows = view.render().rows;
        assert_eq!(rows[0].name, "Android emulator");
        assert_eq!(rows[LISTED].kind, RowKind::More);
    }

    #[test]
    fn a_click_sorts_largest_first_and_again_reverses() {
        let ram = Sort::default();
        assert!(!ram.ascending);
        let swap = ram.click(Column::Swap);
        assert_eq!((swap.column, swap.ascending), (Column::Swap, false));
        assert!(swap.click(Column::Swap).ascending);
        assert!(!swap.click(Column::Swap).click(Column::Swap).ascending);
        assert!(!swap.click(Column::Swap).click(Column::Cpu).ascending);
    }

    #[test]
    fn pressure_is_high_from_10_percent_and_some_from_1() {
        assert_eq!(pressure(0.0), Pressure::None);
        assert_eq!(pressure(0.99), Pressure::None);
        assert_eq!(pressure(1.0), Pressure::Some);
        assert_eq!(pressure(9.99), Pressure::Some);
        assert_eq!(pressure(10.0), Pressure::High);
        let mut s = crate::sample::snapshot();
        s.pressure = Some(18.0);
        let info = View::default().update(s).swap_info;
        assert!(info.high);
        assert_eq!(popup_lines(&info)[0], "Pressure: High · 18% waiting");
    }

    fn popup_lines(info: &SwapInfo) -> Vec<String> {
        slint::Model::iter(&info.rows)
            .map(|r| match r.strong.as_str() {
                "" => format!("{}: {}", r.key, r.value),
                strong => format!("{}: {strong} {}", r.key, r.value),
            })
            .collect()
    }

    #[test]
    fn swap_popup_says_where_swap_is_and_what_closing_its_holders_frees() {
        // 15.6 GB in swap: 6.1 GB of it in zswap, the rest on disk.
        let info = View::default().update(crate::sample::snapshot()).swap_info;
        assert_eq!(info.title, "Memory pressure and swap");
        assert!(!info.high);
        assert_eq!(
            popup_lines(&info),
            [
                "Pressure: None · 0% waiting".to_string(),
                format!("{}: 15.6 GB of 32.0 GB", LABELS.swap),
                "zswap: 6.1 GB in 1.9 GB of RAM".into(),
                "On disk: 9.5 GB".into()
            ]
        );
        // Claude agents has the most RAM, the emulator the most swap. Each with its RAM in use
        // (zswap share included) and swap; the emulator's 26 MB of file cache left out.
        let top: Vec<_> = slint::Model::iter(&info.top)
            .map(|s| format!("{} {} {}", s.name, s.ram, s.swap))
            .collect();
        assert_eq!(
            top,
            [
                "Android emulator · guide35 2.6 GB 2.9 GB",
                "Claude agents 3.2 GB 1.8 GB",
                "Steam 432 MB 1.6 GB"
            ]
        );
        // Nothing in swap: no apps, no zswap, nothing on disk.
        let mut s = crate::sample::snapshot();
        s.apps.iter_mut().for_each(|a| a.swap = 0);
        s.closed.swap = 0;
        let info = View::default().update(s).swap_info;
        assert_eq!(slint::Model::row_count(&info.top), 0);
        assert_eq!(
            &popup_lines(&info)[1..],
            [format!("{}: 0 of 32.0 GB", LABELS.swap)]
        );
    }

    #[test]
    fn swap_and_vram_bars_name_their_own_top_five_in_one_colour_per_app() {
        let mut view = View::default();
        let shown = view.update(crate::sample::snapshot());
        assert_eq!(
            names(&shown.swap)[..6],
            [
                "Android emulator",
                "Claude agents",
                "Steam",
                "Zen Browser",
                "WeChat",
                "Other apps"
            ]
        );
        // Each app's colour is the same in every bar and in its table row.
        let mut colours: HashMap<String, i32> = HashMap::new();
        for bar in [
            &shown.memory,
            &shown.swap,
            shown.vram.as_ref().unwrap(),
            shown.igpu_memory.as_ref().unwrap(),
        ] {
            for seg in slint::Model::iter(&bar.segments).filter(|s| s.kind == SegmentKind::App) {
                let c = *colours.entry(seg.name.to_string()).or_insert(seg.series);
                assert_eq!(c, seg.series, "{} changes colour", seg.name);
            }
        }
        assert_eq!(colours.len(), SERIES);
        let mut seen: Vec<i32> = colours.values().copied().collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), SERIES, "two apps share a colour");
        for row in app_rows(&mut view) {
            let expected = colours.get(row.name.as_str()).copied().unwrap_or(-1);
            assert_eq!(row.series, expected, "{}'s row", row.name);
        }

        // WeChat climbs to the top of the swap bar: it keeps its colour.
        let mut s = crate::sample::snapshot();
        s.apps.iter_mut().find(|a| a.name == "WeChat").unwrap().swap = 6 << 30;
        let shown = view.update(s);
        let wechat = slint::Model::row_data(&shown.swap.segments, 0).unwrap();
        assert_eq!(wechat.name, "WeChat");
        assert_eq!(wechat.series, colours["WeChat"]);
    }

    #[test]
    fn each_bar_keeps_a_colour_for_its_biggest_app() {
        // Swap, VRAM and the Intel GPU held by other apps than RAM's top five: three colours
        // are left, one for each bar's biggest.
        let mut s = crate::sample::snapshot();
        assert!(s.apps.len() > 10);
        for (i, app) in s.apps.iter_mut().enumerate() {
            let (swap, vram, igpu) = match i {
                0..5 => (0, None, None),
                5..8 => ((20 - i as u64) << 20, None, None),
                8..10 => (0, Some((40 - i as u64) << 20), None),
                _ => (0, None, Some((60 - i as u64) << 20)),
            };
            (app.swap, app.vram, app.igpu_memory) = (swap, vram, igpu);
        }
        s.closed.swap = 0;
        let shown = View::default().update(s);
        let swap = names(&shown.swap);
        let vram = names(&shown.vram.unwrap());
        let igpu = names(&shown.igpu_memory.unwrap());
        assert_eq!(swap[1..], ["Other apps", "Free swap"]);
        assert_eq!(vram[1], "Other apps");
        assert_eq!(igpu[1..], ["Other apps", "Free"]);
        assert!(swap[0] != vram[0] && vram[0] != igpu[0] && swap[0] != igpu[0]);
    }

    #[test]
    fn search_finds_apps_by_name_group_or_pid_folded_or_not() {
        let mut view = View::default();
        let all = view.update(crate::sample::snapshot());
        assert_eq!(all.filtered, "");
        let find = |view: &mut View, search: &str| {
            view.search = search.into();
            let shown = view.render();
            let names: Vec<String> = shown.rows.iter().map(|r| r.name.to_string()).collect();
            (names, shown.filtered)
        };
        // Konsole, Akonadi and Kate sit in the fold: found, they show without it. Okular has
        // exited, so its memory is found under Closed apps.
        let (found, note) = find(&mut view, "K");
        assert_eq!(
            found,
            [
                "Plasma Workspace",
                "KWin",
                "Konsole",
                "Akonadi",
                "Kate",
                CLOSED_APPS
            ]
        );
        assert_eq!(
            note,
            "Filtered: 5 of 18 apps · the bars show the whole system"
        );
        assert_eq!(find(&mut view, "guide35.service").0, ["Android emulator"]);
        assert_eq!(find(&mut view, "firefox").0, [CLOSED_APPS]);
        assert_eq!(find(&mut view, " 4130291 ").0, ["Android emulator"]);
        // A PID is matched whole, not by its digits.
        assert!(find(&mut view, "413029").0.is_empty());
        // Cleared: the listed apps, the fold and Closed apps.
        assert_eq!(find(&mut view, "").0.len(), LISTED + 2);
        // The bars don't change with the search.
        view.search = "kate".into();
        let shown = view.render();
        assert_eq!(names(&shown.memory), names(&all.memory));
    }

    #[test]
    fn bar_section_click_selects_its_row() {
        let mut view = View::default();
        let shown = view.update(crate::sample::snapshot());
        let memory: Vec<String> = slint::Model::iter(&shown.memory.segments)
            .map(|s| s.key.into())
            .collect();
        let selected = |view: &mut View| {
            let shown = view.render();
            (shown.focus, shown.selected.map(|s| s.key))
        };
        // An app's section selects its row; again, deselects it.
        assert_eq!(memory[1], "Android emulator");
        assert!(!view.reveal(&memory[1]));
        let emulator = RowId::App(memory[1].clone());
        assert_eq!(selected(&mut view), (1, Some(emulator.clone())));
        assert_eq!(view.revealed(&memory[1]), 1);
        view.reveal(&memory[1]);
        assert_eq!(selected(&mut view), (-1, None));
        assert_eq!(view.revealed(&memory[1]), -1);
        // Searched away: the search is cleared first.
        view.search = "kate".into();
        view.render();
        view.reveal(&memory[1]);
        assert_eq!(view.search, "");
        assert_eq!(selected(&mut view), (1, Some(emulator)));
        // Only app sections and Other apps have keys; Other apps opens the fold.
        for bar in [&shown.memory, &shown.swap, shown.vram.as_ref().unwrap()] {
            for seg in slint::Model::iter(&bar.segments) {
                let ok = match seg.kind {
                    SegmentKind::App => !seg.key.is_empty(),
                    SegmentKind::Other => seg.key == MORE,
                    _ => seg.key.is_empty(),
                };
                assert!(ok, "{}: {:?}", seg.name, seg.key);
            }
        }
        // Other apps opens the fold and shows its row, also when it is already open.
        let folded = view.render().rows.len();
        assert!(view.reveal(MORE));
        let rows = view.render().rows;
        assert!(rows.len() > folded);
        let fold = rows
            .iter()
            .position(|r| r.key == RowId::More.text())
            .unwrap() as i32;
        assert_eq!(view.revealed(MORE), fold);
        assert!(!view.reveal(MORE));
        assert_eq!(view.revealed(MORE), fold);
        // An app in the fold, e.g. a swap bar's: the fold opens and its row is selected.
        let mut view = View::default();
        let s = crate::sample::snapshot();
        let last = view.sort.apply(&s.apps).last().unwrap().key.clone();
        view.update(s);
        assert!(view.reveal(&last));
        assert_eq!(
            view.render().selected.map(|s| s.key),
            Some(RowId::App(last))
        );
        // Six apps: the bar names five and has Other apps, but the table has no fold to open.
        let mut s = crate::sample::snapshot();
        s.apps.truncate(NAMED + 1);
        let shown = View::default().update(s);
        let other = slint::Model::iter(&shown.memory.segments)
            .find(|s| s.kind == SegmentKind::Other && s.name == "Other apps")
            .unwrap();
        assert_eq!(other.key, "");
    }

    #[test]
    fn expanded_app_lists_its_processes_and_kernel_share() {
        let mut view = View::default();
        let collapsed = view.update(crate::sample::snapshot()).rows.len();
        view.toggle("Android emulator");
        let rows = view.render().rows;
        assert_eq!(rows.len(), collapsed + 5);
        assert_eq!(rows[2].name, "qemu-system-x86_64");
        assert_eq!((rows[5].name.as_str(), rows[5].ram.as_str()), ("adb", NONE));
        assert_eq!(rows[6].kind, RowKind::Kernel);
        assert_eq!(rows[6].depth, 1);
        view.toggle("Android emulator");
        assert_eq!(view.render().rows.len(), collapsed);
    }

    #[test]
    fn keys_move_through_rows_and_expand_and_fold_apps() {
        let mut view = View::default();
        let rows = view.update(crate::sample::snapshot()).rows.len() as i32;
        let mut press = |key| {
            let toggled = view.press(key);
            (view.render().focus, toggled)
        };
        // The first key only shows the focus, on the first row.
        assert_eq!(press(TableKey::Down), (0, false));
        assert_eq!(press(TableKey::Down), (1, false));
        // Right opens the Android emulator, then steps into its processes.
        assert_eq!(press(TableKey::Right), (1, true));
        assert_eq!(press(TableKey::Right), (2, false));
        assert_eq!(press(TableKey::Down), (3, false));
        // Left from a process goes back to its app, then folds it.
        assert_eq!(press(TableKey::Left), (1, false));
        assert_eq!(press(TableKey::Left), (1, true));
        assert_eq!(press(TableKey::Up), (0, false));
        assert_eq!(press(TableKey::Up), (0, false));
        // Closed apps, last, open like an app; Left from an exited app returns to them.
        assert_eq!(press(TableKey::End), (rows - 1, false));
        assert_eq!(press(TableKey::Toggle), (rows - 1, true));
        assert_eq!(press(TableKey::Down), (rows, false));
        assert_eq!(press(TableKey::Left), (rows - 1, false));
        // The "N more apps" fold above them too.
        assert_eq!(press(TableKey::Up), (rows - 2, false));
        assert_eq!(press(TableKey::Right), (rows - 2, true));
        assert_eq!(press(TableKey::Right), (rows - 1, false));
        assert_eq!(press(TableKey::Left), (rows - 2, false));
        assert_eq!(press(TableKey::Home), (0, false));
        // A click selects; only the arrow expands.
        assert!(!view.pick(1));
        assert_eq!(view.render().focus, 1);
        assert!(!view.expanded().contains("Android emulator"));
        assert!(view.expand(1));
        assert!(view.expanded().contains("Android emulator"));
        assert_eq!(view.render().focus, 1);
    }

    #[test]
    fn rows_count_the_details_lines_above_them() {
        let mut view = View::default();
        view.update(crate::sample::snapshot());
        view.toggle("Android emulator");
        let rows = view.render().rows;
        let counts: Vec<_> = rows[..8]
            .iter()
            .map(|r| (r.name.as_str(), !r.about.is_empty(), r.taller_before))
            .collect();
        assert_eq!(
            counts,
            [
                ("Claude agents", false, 0),
                ("Android emulator", false, 0),
                ("qemu-system-x86_64", true, 0),
                ("netsimd", true, 1),
                ("crashpad_handler", true, 2),
                ("adb", true, 3),
                ("Not attributed to processes · 1 unreadable", false, 4),
                ("Zen Browser", false, 4),
            ]
        );
    }

    #[test]
    fn groups_whose_names_show_alike_are_rows_of_their_own_and_end_apart() {
        named_alike("a/foo".into(), "b/foo".into(), "foo");
        // Group keys that aren't UTF-8 are Unix's.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = GroupKey::new(std::ffi::OsStr::from_bytes(b"app.slice/app-\xff.scope"));
            named_alike(
                raw,
                "app.slice/app-\u{fffd}.scope".into(),
                "app-\u{fffd}.scope",
            );
        }
    }

    /// Two groups of one app whose rows read `name`: each is picked and ended on its own.
    fn named_alike(raw: GroupKey, shown: GroupKey, name: &str) {
        let mut s = crate::sample::snapshot();
        let emulator = &mut s.apps[1];
        emulator.group_keys = vec![raw.clone(), shown.clone()];
        let group = |key: &GroupKey| Part {
            group: Some(key.clone()),
            name: key.name().into(),
            detail: String::new(),
            start: 0,
            about: ProcessAbout::default(),
            ram: Some(1),
            swap: Some(0),
            cpu: 0.0,
            disk_per_s: None,
            net_per_s: None,
        };
        emulator.parts = vec![group(&raw), group(&shown)];
        let mut view = View::default();
        view.update(s);
        view.expand(1);
        view.render();
        let mut ended = Vec::new();
        for row in [2, 3] {
            view.pick(row);
            let picked = view.render().selected.unwrap();
            assert_eq!(picked.name, name);
            ended.push(picked.endable);
        }
        assert_eq!(
            ended,
            [Endable::Groups(vec![raw]), Endable::Groups(vec![shown])]
        );
    }

    #[test]
    fn an_app_whose_key_reads_like_another_row_keeps_its_selection() {
        // An app named like the emulator's netsimd row was keyed before rows had kinds.
        let mut s = crate::sample::snapshot();
        let crafted = &mut s.apps[2];
        crafted.key = "Android emulator\u{1}netsimd\u{1}4130291".into();
        crafted.name = "Crafted".into();
        crafted.group_keys = vec!["app.slice/crafted.scope".into()];
        let mut view = View::default();
        let rows = view.update(s).rows;
        let at = |name: &str| rows.iter().position(|r| r.name == name).unwrap();
        assert!(at("Android emulator") < at("Crafted"));
        view.pick(at("Crafted"));
        // The emulator opens above it: its netsimd row now shows first.
        view.toggle("Android emulator");
        let selected = view.render().selected.unwrap();
        assert_eq!(selected.name, "Crafted");
        assert_eq!(
            selected.endable,
            Endable::Groups(vec!["app.slice/crafted.scope".into()])
        );
    }

    #[test]
    fn selection_names_what_end_acts_on_and_an_ended_row_takes_it_away() {
        let mut view = View::default();
        view.update(crate::sample::snapshot());
        assert_eq!(view.render().selected, None);
        view.pick(1);
        let app = view.render().selected.unwrap();
        assert_eq!(app.name, "Android emulator · guide35");
        assert!(
            matches!(&app.endable, Endable::Groups(g) if g[0].name() == "emulator-guide35.service")
        );
        view.expand(1);
        view.render();
        view.pick(3);
        let netsimd = view.render().selected.unwrap();
        assert_eq!(
            (netsimd.name.as_str(), netsimd.full.as_str()),
            ("netsimd", "netsimd (4130291)")
        );
        assert!(matches!(
            netsimd.endable,
            Endable::Process { pid: 4130291, .. }
        ));
        // The leftover row has nothing to end.
        view.pick(6);
        assert!(matches!(
            view.render().selected.unwrap().endable,
            Endable::Nothing(_)
        ));

        // End on netsimd: its row says so, greyed once it has ended while paused.
        view.pick(3);
        view.note(&netsimd.key, Note::Ending);
        assert_eq!(view.render().rows[3].detail, "4130291 · ending…");
        view.note(&netsimd.key, Note::Ended);
        let shown = view.render();
        assert!(shown.rows[3].ended && !shown.rows[2].ended);
        // Gone from the next reading: nothing is selected, so a second Delete can't end the
        // row that moved up into its place.
        let mut s = crate::sample::snapshot();
        s.apps[1].parts.retain(|p| p.name != "netsimd");
        let shown = view.update(s);
        assert_eq!((shown.focus, shown.selected), (-1, None));
        assert!(view.notes.is_empty());
    }

    #[test]
    fn focus_follows_its_row_across_refreshes_and_searches() {
        let mut view = View::default();
        view.update(crate::sample::snapshot());
        view.pick(1);
        view.render();
        // Android emulator's netsimd.
        view.press(TableKey::Right);
        view.render();
        view.press(TableKey::Right);
        view.press(TableKey::Down);
        assert_eq!(view.render().rows[3].name, "netsimd");

        // Android emulator overtakes Claude agents: the focus moves with its row.
        let mut s = crate::sample::snapshot();
        s.apps[1].ram = s.apps[0].ram * 2;
        let shown = view.update(s);
        assert_eq!(shown.focus, 2);
        assert_eq!(shown.rows[2].name, "netsimd");

        // netsimd ends: the focus goes to its app.
        let mut s = crate::sample::snapshot();
        s.apps[1].parts.retain(|p| p.name != "netsimd");
        let shown = view.update(s);
        assert_eq!(shown.focus, 1);
        assert_eq!(shown.rows[1].name, "Android emulator");

        // A search that keeps the app keeps the focus on it.
        view.search = "guide35.service".into();
        let shown = view.render();
        assert_eq!(shown.rows[shown.focus as usize].name, "Android emulator");
        view.search = "".into();
        assert_eq!(view.render().focus, 1);
    }

    #[test]
    fn closed_apps_come_last_and_list_what_they_hold() {
        // Sorted by swap, where it would otherwise sit among the apps.
        let mut view = View {
            sort: Sort::default().click(Column::Swap),
            ..Default::default()
        };
        let shown = view.update(crate::sample::snapshot());
        let last = shown.rows.last().unwrap();
        assert_eq!(
            (last.key.as_str(), last.name.as_str(), last.detail.as_str()),
            (RowId::Closed.text().as_str(), CLOSED_APPS, "3 apps")
        );
        assert_eq!(
            (last.ram.as_str(), last.cache.as_str()),
            ("276 MB", "534 MB")
        );

        // In the RAM bar right after Other apps, with what it holds; its cache stays in File
        // cache, which comes last before Free.
        let memory: Vec<_> = slint::Model::iter(&shown.memory.segments).collect();
        let kinds: Vec<_> = memory.iter().map(|seg| seg.kind).collect();
        let other = kinds.iter().position(|&k| k == SegmentKind::Other).unwrap();
        assert_eq!(
            kinds[other + 1..],
            [
                SegmentKind::Closed,
                SegmentKind::Zswap,
                SegmentKind::Kernel,
                SegmentKind::Cache,
                SegmentKind::Free
            ]
        );
        let closed = &memory[other + 1];
        assert_eq!(
            (
                closed.name.as_str(),
                closed.size.as_str(),
                closed.tip.as_str()
            ),
            (CLOSED_APPS, "276 MB", "276 MB · 2%")
        );
        // Each part; zswap, holding none, left out.
        assert_eq!(
            closed.description,
            "276 MB · 2%; 3 apps; Shared memory: 96 MB; Kernel: 168 MB; In use: 12 MB; \
             +534 MB in File cache"
        );
        // The apps' and closed apps' kernel caches moved into File cache; Kernel is as it was.
        let sizes = |i: usize| {
            (
                memory[i].size.to_string(),
                slint::Model::row_count(&memory[i].notes),
            )
        };
        let (cache, kernel) = (memory.len() - 2, memory.len() - 3);
        assert_eq!(sizes(cache), ("2.5 GB".to_string(), 1));
        assert_eq!(sizes(kernel).0, "640 MB");
        assert_eq!(
            slint::Model::row_data(&memory[cache].notes, 0).unwrap(),
            "incl. kernel caches 380 MB"
        );

        view.toggle(CLOSED);
        let rows = view.render().rows;
        let children: Vec<_> = rows[rows.len() - 3..]
            .iter()
            .map(|r| (r.name.as_str(), r.detail.as_str(), r.ram.as_str(), r.depth))
            .collect();
        assert_eq!(
            children,
            [
                ("Okular", "exited", "140 MB", 1),
                ("Firefox", "exited", "98 MB", 1),
                ("dnf makecache", "exited", "38 MB", 1),
            ]
        );
        assert_eq!(rows[rows.len() - 4].key, RowId::Closed.text());

        // Nothing charged to closed apps: no row, no segment.
        let none = Snapshot {
            closed: Closed::default(),
            ..crate::sample::snapshot()
        };
        let shown = View::default().update(none);
        assert!(shown.rows.iter().all(|r| r.key != RowId::Closed.text()));
        assert!(slint::Model::iter(&shown.memory.segments).all(|s| s.kind != SegmentKind::Closed));
    }

    /// The leftover row of the sample's Android emulator, changed by `edit`.
    fn leftover(edit: impl FnOnce(&mut App)) -> Row {
        let mut s = crate::sample::snapshot();
        let app = s
            .apps
            .iter_mut()
            .find(|a| a.key == "Android emulator")
            .unwrap();
        // Memory only: the network remainder has its own test.
        app.net_per_s = None;
        edit(app);
        let mut view = View::default();
        view.toggle("Android emulator");
        let rows = view.update(s).rows;
        rows.into_iter()
            .find(|r| r.kind == RowKind::Kernel)
            .unwrap()
    }

    #[test]
    fn leftover_row_says_what_it_holds() {
        let none = leftover(|a| a.unreadable.clear());
        assert_eq!(none.name, "Not attributed to processes");
        assert_eq!(none.ram, "1.2 GB");
        assert_eq!(none.tip, "Kernel memory and zswap");

        let some = leftover(|a| {
            a.unreadable.push(Unreadable {
                name: "helper".into(),
                pid: 7,
                denied: false,
            })
        });
        assert_eq!(some.name, "Not attributed to processes · 2 unreadable");
        assert_eq!(
            some.tip,
            "Kernel memory and zswap\nOther user: adb (4130302)\nUnreadable: helper (7)"
        );

        let over = leftover(|a| {
            a.unreadable.clear();
            a.unattributed_ram = 0;
            a.over_charge = 12 * 1024 * 1024;
        });
        assert_eq!(
            over.name,
            "Not attributed to processes · processes show 12 MB more"
        );
        assert_eq!(over.ram, "0");
        assert_eq!(over.tip, "Kernel memory and zswap\nShared pages: +12 MB");

        let shared_only = leftover(|a| {
            a.unreadable.clear();
            a.unattributed_ram = 0;
            a.unattributed_swap = 0;
            a.over_charge = 12 * 1024 * 1024;
        });
        assert_eq!(shared_only.tip, "Shared pages: +12 MB");
    }

    fn tile_texts(shown: &Shown) -> Vec<(String, String, bool)> {
        shown
            .tiles
            .iter()
            .map(|t| (t.name.to_string(), t.unit.to_string(), t.graphed))
            .collect()
    }

    #[test]
    fn network_columns_follow_the_helper_and_processes_leave_a_remainder() {
        // Zen with one process, the rest of its traffic unattributed, and `unattributed_ram`.
        let zen_with = |unattributed_ram| {
            let mut s = crate::sample::snapshot();
            let zen = s.apps.iter_mut().find(|a| a.name == "Zen Browser").unwrap();
            zen.unattributed_ram = unattributed_ram;
            zen.parts = vec![Part {
                group: None,
                name: "zen".into(),
                detail: "100".into(),
                start: 0,
                about: ProcessAbout::default(),
                ram: Some(1),
                swap: Some(0),
                cpu: 0.0,
                disk_per_s: None,
                net_per_s: Some((2_000_000, 10_000)),
            }];
            (zen.key.clone(), s)
        };
        let (key, s) = zen_with(1 << 20);
        let mut view = View::default();
        view.toggle(&key);
        let shown = view.update(s);
        assert!(shown.net.is_some());
        let row = |name: &str| {
            let row = shown
                .rows
                .iter()
                .find(|r| r.name.starts_with(name))
                .unwrap();
            (
                row.down.to_string(),
                row.up.to_string(),
                row.tip.to_string(),
            )
        };
        let pair = |down: &str, up: &str| (down.to_string(), up.to_string());
        let rates = |name| {
            let (down, up, _) = row(name);
            (down, up)
        };
        assert_eq!(rates("Zen Browser"), pair("2.4 MB/s", "61 KB/s"));
        assert_eq!(rates("zen"), pair("1.9 MB/s", "9.8 KB/s"));
        // The app's traffic its processes don't account for.
        assert_eq!(rates("Not attributed"), pair("504 KB/s", "51 KB/s"));
        assert_eq!(
            row("Not attributed").2,
            "Kernel memory and zswap\nNetwork: exited processes"
        );

        // Traffic alone doesn't add the row: it would come and go with the rates.
        let shown = view.update(zen_with(0).1);
        let leftover = |r: &Row| r.name.starts_with("Not attributed");
        assert!(!shown.rows.iter().any(leftover));

        let mut s = crate::sample::snapshot();
        s.net = None;
        for app in &mut s.apps {
            app.net_per_s = None;
        }
        // Sorted by Download, which is hidden now: the default order shows.
        let mut view = View {
            sort: Sort::default().click(Column::Download),
            ..View::default()
        };
        let shown = view.update(s);
        assert!(shown.net.is_none());
        assert!(shown.rows.iter().all(|r| r.down == NONE && r.up == NONE));
        assert_eq!(shown.sort, Sort::default());
    }

    #[test]
    fn failed_readings_say_unavailable_and_zero_stays_zero() {
        let mut s = crate::sample::unavailable();
        s.cpu_used = None;
        s.igpu = None;
        // The emulator expanded, with a group whose `io.stat` failed beside its processes.
        let emulator = &mut s.apps[1];
        emulator.parts.insert(
            0,
            Part {
                group: Some("app-guide35.scope".into()),
                name: "app-guide35.scope".into(),
                detail: String::new(),
                start: 0,
                about: ProcessAbout::default(),
                ram: Some(1),
                swap: Some(1),
                cpu: 0.0,
                disk_per_s: None,
                net_per_s: None,
            },
        );
        let mut view = View::default();
        view.toggle(&emulator.key.clone());
        let shown = view.update(s);
        let tiles = tile_texts(&shown);
        let t = |name: &str, unit: &str| (name.to_string(), unit.to_string(), false);
        assert_eq!(
            tiles,
            [
                t("CPU", "unavailable"),
                t("GPU", "unavailable"),
                t("Disk", "unavailable"),
                t("Network", "unavailable"),
            ]
        );
        assert!(shown.tiles.iter().all(|t| t.value.is_empty()));
        let vram = shown.vram.unwrap();
        assert_eq!(vram.total, "unavailable");
        assert_eq!(vram.note, "The NVIDIA driver is not answering");
        let apps: Vec<_> = shown
            .rows
            .iter()
            .filter(|r| r.kind == RowKind::App)
            .collect();
        assert!(
            apps.iter()
                .all(|r| r.disk == NA && r.gpu == NA && r.vram == NA)
        );
        let disk = |name: &str| {
            let row = shown.rows.iter().find(|r| r.name == name).unwrap();
            row.disk.to_string()
        };
        // A group's disk failed; a process's never applies (known per group only).
        assert_eq!(disk("app-guide35.scope"), NA);
        assert_eq!(disk("qemu-system-x86_64"), NONE);

        // A reading that worked: zero is "0", a figure that doesn't apply "—".
        let shown = View::default().update(crate::sample::snapshot());
        let steam = shown.rows.iter().find(|r| r.name == "Steam").unwrap();
        assert_eq!((steam.disk.as_str(), steam.gpu.as_str()), ("0", NONE));
    }

    #[test]
    fn failed_reads_keep_the_last_reading_with_a_warning_until_one_works() {
        let mut view = View::default();
        assert_eq!(view.update(crate::sample::snapshot()).warning, "");
        let once = view
            .failed("cannot read /proc/meminfo: gone".into())
            .warning;
        assert!(
            once.starts_with(
                "Not updating: the last reading failed (cannot read /proc/meminfo: gone). \
                 Showing the reading from "
            ),
            "{once}"
        );
        let shown = view.failed("cannot read /sys/fs/cgroup: gone".into());
        assert!(shown.warning.starts_with(
            "Not updating: the last 2 readings failed (cannot read /sys/fs/cgroup: gone)"
        ));
        // The time of the reading shown, "HH:MM:SS".
        let time = shown
            .warning
            .trim_end_matches('.')
            .rsplit(' ')
            .next()
            .unwrap();
        assert!(time.len() == 8 && time.split(':').count() == 3, "{time}");
        assert_eq!(names(&shown.memory), names(&view.render().memory));
        assert_eq!(view.update(crate::sample::snapshot()).warning, "");
    }

    #[test]
    fn windows_hides_what_it_cant_read_and_shows_the_page_file_and_commit_charge() {
        let mut view = View {
            sort: Sort::default().click(Column::Swap),
            ..View::default()
        };
        let shown = view.update(crate::sample::windows());
        assert!(!shown.capabilities.app_swap_and_cache && !shown.capabilities.app_disk);
        // A hidden column doesn't sort; CPU does.
        assert_eq!(shown.sort, Sort::default());
        view.sort = Sort::default().click(Column::Disk);
        assert_eq!(view.render().sort, Sort::default());
        view.sort = Sort::default().click(Column::Cpu);
        assert_eq!(view.render().sort, view.sort);
        view.sort = Sort::default();

        assert_eq!(names(&shown.swap), ["In use", "Free"]);
        assert_eq!(shown.swap.total, "3.4 GB used of 9.5 GB");
        let info = &shown.swap_info;
        assert_eq!(info.title, format!("{} and commit charge", LABELS.swap));
        assert_eq!(
            popup_lines(info),
            [
                format!("{}: 3.4 GB of 9.5 GB", LABELS.swap),
                "Commit charge: 18.2 GB of 25.2 GB".into()
            ]
        );
        assert!(!info.high);
        assert_eq!(slint::Model::row_count(&info.top), 0);

        // The kernel's tooltip names its pools and nothing else; no tooltip explains.
        let kernel = slint::Model::iter(&shown.memory.segments)
            .find(|s| s.kind == SegmentKind::Kernel)
            .unwrap();
        let notes: Vec<_> = slint::Model::iter(&kernel.notes).collect();
        assert_eq!(notes, ["Nonpaged pool 880 MB", "Paged pool 604 MB"]);
        for segment in slint::Model::iter(&shown.memory.segments) {
            assert!(
                slint::Model::iter(&segment.notes).all(|n| !n.contains("swap")),
                "{}",
                segment.name
            );
        }

        // An app opens to its processes, which sum to it: no "Not attributed to processes".
        let collapsed = view.render().rows.len();
        view.toggle("Android emulator");
        let rows = view.render().rows;
        let parts: Vec<_> = rows
            .iter()
            .skip_while(|r| r.depth == 0)
            .take_while(|r| r.depth == 1)
            .map(|r| r.name.to_string())
            .collect();
        assert_eq!(parts, ["qemu-system-x86_64", "netsimd", "crashpad_handler"]);
        assert_eq!(rows.len(), collapsed + 3);
        assert!(rows.iter().all(|r| r.kind != RowKind::Kernel));
    }

    #[test]
    fn a_page_file_that_cant_be_read_leaves_its_bar_empty_and_the_commit_charge() {
        let mut s = crate::sample::windows();
        s.swap = None;
        let shown = View::default().update(s);
        assert_eq!(names(&shown.swap), Vec::<String>::new());
        assert_eq!(shown.swap.total, "");
        assert_eq!(
            popup_lines(&shown.swap_info),
            ["Commit charge: 18.2 GB of 25.2 GB"]
        );
    }

    #[test]
    fn a_system_that_cannot_split_memory_shows_totals_and_says_why() {
        let shown = View::default().update(crate::sample::unsplit());
        assert!(shown.unsplit);
        assert!(shown.rows.is_empty());
        assert_eq!(
            names(&shown.memory),
            [
                "Used, not split by app",
                LABELS.compressed,
                LABELS.file_cache,
                "Free"
            ]
        );
        let sum: f32 = slint::Model::iter(&shown.memory.segments)
            .map(|s| s.fraction)
            .sum();
        assert!((sum - 1.0).abs() < 1e-4, "RAM bar sums to {sum}");
        assert_eq!(names(&shown.swap), ["Used swap", "Free swap"]);
        assert_eq!(shown.swap.total, "15.6 GB used of 32.0 GB");
        assert_eq!(names(&shown.vram.unwrap()), ["Used", "Free"]);
    }
}
