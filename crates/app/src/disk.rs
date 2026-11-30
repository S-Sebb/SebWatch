//! The Disk page: the drives to pick from, each drive's last scan, and the sunburst of the folder
//! zoomed into, laid out as rings of arcs.

use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use slint::{ModelRc, SharedString, VecModel};

use crate::model::bytes;
use crate::{DiskArc, DiskRow, DiskView, Drive, SegmentKind};
use sebwatch_core::disk::{Folder, Mount, Progress};

/// Rings around the centre.
const RINGS: usize = 3;
/// Folders smaller than this share of the centre fold into their parent's "Other folders".
const FOLDED: f64 = 0.05;
/// The path commands' square, and the hole's and gaps' sizes in it.
const SIDE: f64 = 1000.0;
const HOLE: f64 = 135.0;
const GAP: f64 = 6.0;
/// Series colours for folders, as the bars' first seven.
const SERIES: usize = 7;
/// A saved scan older than this is scanned again when its drive shows.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);
/// "Scan as admin" shows while Other used space is at least this share of the drive.
const ADMIN_WORTH: f64 = 0.01;

/// A drive's scan: its folders, and the drive's space when it was scanned, so the chart adds up
/// whatever the drive holds now.
#[derive(Debug, Clone, PartialEq)]
pub struct Scan {
    pub tree: Folder,
    pub at: SystemTime,
    pub used: u64,
    pub total: u64,
    /// Scanned as root, every folder open.
    pub admin: bool,
}

const HEADER: &str = "sebwatch disk scan 1";

impl Scan {
    /// The scan as text: a header, then each folder in order as `<depth> <size> <name>`.
    fn to_text(&self) -> String {
        fn folder(out: &mut String, f: &Folder, depth: usize) {
            // A line per folder: a newline in a name is kept as a space.
            let _ = writeln!(out, "{depth} {} {}", f.size, f.name.replace('\n', " "));
            for sub in &f.folders {
                folder(out, sub, depth + 1);
            }
        }
        let at = self
            .at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let mut out = format!(
            "{HEADER}\n{} {} {} {}\n",
            at.as_secs(),
            self.used,
            self.total,
            u8::from(self.admin)
        );
        folder(&mut out, &self.tree, 0);
        out
    }

    fn from_text(text: &str) -> Option<Scan> {
        let mut lines = text.lines();
        (lines.next()? == HEADER).then_some(())?;
        let head: Vec<u64> = lines
            .next()?
            .split(' ')
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        let &[at, used, total, admin] = head.as_slice() else {
            return None;
        };
        // The folders open from the top down to the last one read.
        let mut open: Vec<Folder> = Vec::new();
        let close = |open: &mut Vec<Folder>| {
            let done = open.pop()?;
            open.last_mut()?.folders.push(done);
            Some(())
        };
        for line in lines {
            let mut fields = line.splitn(3, ' ');
            let depth: usize = fields.next()?.parse().ok()?;
            let size = fields.next()?.parse().ok()?;
            if depth > open.len() || (depth == 0 && !open.is_empty()) {
                return None;
            }
            while open.len() > depth {
                close(&mut open)?;
            }
            open.push(Folder {
                name: fields.next()?.into(),
                size,
                folders: Vec::new(),
            });
        }
        while open.len() > 1 {
            close(&mut open)?;
        }
        Some(Scan {
            tree: open.pop()?,
            at: SystemTime::UNIX_EPOCH + Duration::from_secs(at),
            used,
            total,
            admin: admin == 1,
        })
    }

    /// The saved scan of the drive at `drive`, from the last run.
    pub fn load(drive: &Path) -> Option<Scan> {
        Scan::from_text(&std::fs::read_to_string(saved(drive)?).ok()?)
    }

    fn save(&self, drive: &Path) {
        let Some(file) = saved(drive) else { return };
        let temporary = file.with_extension("new");
        // Written aside and renamed over the last, so a crash never leaves half a scan.
        let saved = std::fs::create_dir_all(file.parent().expect("in the cache folder"))
            .and_then(|()| std::fs::write(&temporary, self.to_text()))
            .and_then(|()| std::fs::rename(&temporary, &file));
        if let Err(error) = saved {
            eprintln!(
                "sebwatch: cannot save the scan of {}: {error}",
                drive.display()
            );
        }
    }
}

/// Where a drive's scan is kept: `$XDG_CACHE_HOME/sebwatch/disk/<mount point>`, its slashes
/// written as `%2F`.
fn saved(drive: &Path) -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    let name = drive
        .to_string_lossy()
        .replace('%', "%25")
        .replace('/', "%2F");
    Some(cache.join("sebwatch/disk").join(name))
}

/// How a scan ended.
#[derive(Debug, PartialEq)]
pub enum Ended {
    Done(Scan),
    /// Cancelled, or the admin password dismissed: the last scan stays.
    Cancelled,
    Failed(String),
}

/// Scans `drive` and saves the result; as root through `pkexec` when `admin`. Runs off the UI
/// thread: a whole system disk takes tens of seconds.
pub fn run(drive: &Path, progress: &Progress, admin: bool) -> Ended {
    let ended = if admin {
        match std::env::current_exe() {
            Ok(exe) => as_admin(&["pkexec".as_ref(), exe.as_os_str()], drive, progress),
            Err(error) => Ended::Failed(format!("Can't find SebWatch to scan as admin: {error}")),
        }
    } else {
        match sebwatch_core::disk::scan(drive, progress) {
            Some(tree) => {
                let (used, total) = sebwatch_core::disk::space(drive).unwrap_or_default();
                Ended::Done(Scan {
                    tree,
                    at: SystemTime::now(),
                    used,
                    total,
                    admin: false,
                })
            }
            None => Ended::Cancelled,
        }
    };
    if let Ended::Done(scan) = &ended {
        scan.save(drive);
    }
    ended
}

/// The scan as root: `<command> --scan-disk <drive>` ([`serve`]) under pkexec, reading its
/// progress and then its scan from a pipe. A Cancel closes the pipe, which ends it at its next
/// progress line: a process of this user can't signal root's.
fn as_admin(command: &[&std::ffi::OsStr], drive: &Path, progress: &Progress) -> Ended {
    let child = Command::new(command[0])
        .args(&command[1..])
        .arg(SERVE)
        .arg(drive)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => return Ended::Failed(format!("Can't run pkexec: {error}.")),
    };
    let mut text = String::new();
    for line in BufReader::new(child.stdout.take().expect("piped")).lines() {
        let Ok(line) = line else { break };
        if progress.cancel.load(Ordering::Relaxed) {
            break;
        }
        match line
            .strip_prefix("progress ")
            .and_then(|p| p.split_once(' '))
        {
            Some((files, bytes)) => {
                let n = |s: &str| s.parse().unwrap_or(0);
                progress.files.store(n(files), Ordering::Relaxed);
                progress.bytes.store(n(bytes), Ordering::Relaxed);
            }
            None => {
                text.push_str(&line);
                text.push('\n');
            }
        }
    }
    let mut err = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
    }
    let code = child.wait().ok().and_then(|s| s.code());
    if progress.cancel.load(Ordering::Relaxed) {
        return Ended::Cancelled;
    }
    match code {
        Some(0) => Scan::from_text(&text).map_or_else(
            || Ended::Failed("The scan as admin sent nothing back.".into()),
            Ended::Done,
        ),
        // pkexec: 126 when the password prompt was dismissed.
        Some(126) => Ended::Cancelled,
        // pkexec: 127 when not authorised, or no prompt to ask with.
        Some(127) => Ended::Failed("Not allowed to scan as admin.".into()),
        _ => Ended::Failed(match err.lines().last() {
            Some(line) => format!("The scan as admin failed: {line}"),
            None => "The scan as admin failed.".into(),
        }),
    }
}

/// The argument that makes SebWatch the root half of a scan as admin.
pub const SERVE: &str = "--scan-disk";

/// The root half of a scan as admin: scans `drive`, writing `progress <files> <bytes>` lines
/// every 250 ms and then the scan to `out`. Stops when `out` is closed; false then.
pub fn serve(drive: &Path, out: &mut impl std::io::Write) -> bool {
    let progress = Arc::new(Progress::default());
    let (done, finished) = std::sync::mpsc::channel();
    let scanner = std::thread::Builder::new().stack_size(64 << 20).spawn({
        let (drive, progress) = (drive.to_path_buf(), progress.clone());
        move || {
            let tree = sebwatch_core::disk::scan(&drive, &progress);
            let _ = done.send(());
            tree
        }
    });
    let Ok(scanner) = scanner else { return false };
    loop {
        let over = !matches!(
            finished.recv_timeout(Duration::from_millis(250)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        let line = format!(
            "progress {} {}",
            progress.files.load(Ordering::Relaxed),
            progress.bytes.load(Ordering::Relaxed)
        );
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            progress.cancel.store(true, Ordering::Relaxed);
            let _ = scanner.join();
            return false;
        }
        if over {
            break;
        }
    }
    let Some(tree) = scanner.join().ok().flatten() else {
        return false;
    };
    let (used, total) = sebwatch_core::disk::space(drive).unwrap_or_default();
    let scan = Scan {
        tree,
        at: SystemTime::now(),
        used,
        total,
        admin: true,
    };
    out.write_all(scan.to_text().as_bytes())
        .and_then(|()| out.flush())
        .is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Folder,
    Other,
    /// Used space no folder scanned holds: Other used space.
    Uncounted,
    Free,
}

/// One arc of the sunburst.
#[derive(Debug)]
struct Piece {
    kind: Kind,
    /// 1 for the innermost ring.
    ring: usize,
    from: f64,
    to: f64,
    size: u64,
    /// Indexes from the centre down to this folder (its parent's, for "Other folders").
    trail: Vec<usize>,
    /// The ring-1 arc it sits under, which is its row in the list.
    row: usize,
    /// The folders "Other folders" holds, biggest first.
    folded: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hover {
    None,
    Centre,
    Piece(usize),
}

/// What a scan is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The drive shows: scanned if it has no scan, or one older than [`STALE`].
    IfOld,
    /// Rescan.
    Again,
    /// Scan as admin.
    Admin,
}

#[derive(Default)]
pub struct Disk {
    drives: Vec<Mount>,
    chosen: Option<PathBuf>,
    scans: HashMap<PathBuf, Scan>,
    scanning: Option<(PathBuf, Arc<Progress>)>,
    /// A Rescan or scan as admin asked for while another drive's scan ran.
    queued: Option<(PathBuf, Ask)>,
    /// Why the last scan failed, until the next.
    error: Option<String>,
    /// Indexes from the drive's top folder down to the centre.
    zoom: Vec<usize>,
    pieces: Vec<Piece>,
    hover: Option<Hover>,
}

impl Disk {
    /// The mounted drives now; the chosen one stays chosen while mounted, else `/`'s drive is.
    pub fn set_drives(&mut self, drives: Vec<Mount>) {
        self.drives = drives;
        if !self
            .drives
            .iter()
            .any(|d| Some(&d.path) == self.chosen.as_ref())
        {
            let root = self.drives.iter().find(|d| d.path == Path::new("/"));
            self.chosen = root.or(self.drives.first()).map(|d| d.path.clone());
            self.zoom.clear();
            self.hover = None;
        }
    }

    /// Picks the drive at `path`, if it is mounted: as remembered, or chosen in the picker.
    pub fn choose(&mut self, path: &Path) {
        if self.drives.iter().any(|d| d.path == path) && self.chosen.as_deref() != Some(path) {
            self.chosen = Some(path.into());
            self.zoom.clear();
            self.hover = None;
        }
    }

    fn drive(&self) -> Option<&Mount> {
        self.drives
            .iter()
            .find(|d| Some(&d.path) == self.chosen.as_ref())
    }

    /// A scan of the chosen drive starts, if `ask` calls for one: what to scan, its progress and
    /// whether as admin. Asked again while another drive's scan runs, it starts when that ends.
    pub fn start(&mut self, ask: Ask, now: SystemTime) -> Option<(PathBuf, Arc<Progress>, bool)> {
        let path = self.chosen.clone()?;
        if let Some((running, _)) = &self.scanning {
            if ask != Ask::IfOld && *running != path {
                self.queued = Some((path, ask));
            }
            return None;
        }
        let ask = match self.queued.take() {
            Some((queued, asked)) if queued == path && ask == Ask::IfOld => asked,
            _ => ask,
        };
        let old = self
            .scans
            .get(&path)
            .is_none_or(|s| now.duration_since(s.at).unwrap_or_default() >= STALE);
        if ask == Ask::IfOld && !old {
            return None;
        }
        let progress = Arc::new(Progress::default());
        self.scanning = Some((path.clone(), progress.clone()));
        self.error = None;
        Some((path, progress, ask == Ask::Admin))
    }

    pub fn cancel(&mut self) {
        if let Some((_, progress)) = &self.scanning {
            progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// A scan of `path` ended.
    pub fn finished(&mut self, path: PathBuf, ended: Ended) {
        self.scanning = None;
        match ended {
            Ended::Done(scan) => self.add(path, scan),
            Ended::Cancelled => {}
            Ended::Failed(error) => self.error = Some(error),
        }
    }

    /// `path`'s scan, newly made or saved by the last run.
    pub fn add(&mut self, path: PathBuf, scan: Scan) {
        if self.chosen.as_ref() == Some(&path) {
            // The old tree's zoom and arcs mean nothing in the new one.
            self.zoom.clear();
            self.hover = None;
        }
        self.scans.insert(path, scan);
    }

    /// The pointer at (`x`, `y`), as shares of the chart's width and height; whether what it
    /// is over changed.
    pub fn point(&mut self, x: f32, y: f32) -> bool {
        let (dx, dy) = (x as f64 * SIDE - SIDE / 2.0, y as f64 * SIDE - SIDE / 2.0);
        let r = dx.hypot(dy);
        let hover = if r < HOLE {
            if self.zoom.is_empty() {
                Hover::None
            } else {
                Hover::Centre
            }
        } else {
            let ring = ((r - HOLE) / ring_width()) as usize + 1;
            let angle = dx.atan2(-dy).rem_euclid(TAU);
            self.pieces
                .iter()
                .position(|p| p.ring == ring && (p.from..p.to).contains(&angle))
                .map_or(Hover::None, Hover::Piece)
        };
        self.hover.replace(hover) != Some(hover)
    }

    pub fn leave(&mut self) -> bool {
        self.hover.take().is_some_and(|h| h != Hover::None)
    }

    /// A click where the pointer is: into a folder with folders, or out from the centre.
    pub fn click(&mut self) -> bool {
        match self.hover {
            Some(Hover::Centre) => {
                self.zoom.pop();
                self.hover = None;
                true
            }
            Some(Hover::Piece(i)) => match self.pieces.get(i) {
                Some(p) if p.kind == Kind::Folder => self.zoom_into(p.trail.clone()),
                _ => false,
            },
            _ => false,
        }
    }

    /// A click on a row of the list: into its folder.
    pub fn row(&mut self, index: usize) -> bool {
        let trail = self
            .pieces
            .iter()
            .find(|p| p.ring == 1 && p.row == index && p.kind == Kind::Folder)
            .map(|p| p.trail.clone());
        trail.is_some_and(|t| self.zoom_into(t))
    }

    /// A click on the path's `index`th part: 0 for the drive.
    pub fn crumb(&mut self, index: usize) -> bool {
        let changed = index < self.zoom.len();
        self.zoom.truncate(index);
        changed
    }

    fn zoom_into(&mut self, trail: Vec<usize>) -> bool {
        let mut zoom = self.zoom.clone();
        zoom.extend(trail);
        let has_folders = self
            .tree()
            .and_then(|t| descend(t, &zoom))
            .is_some_and(|f| !f.folders.is_empty());
        if has_folders {
            self.zoom = zoom;
            self.hover = None;
        }
        has_folders
    }

    fn tree(&self) -> Option<&Folder> {
        self.scans.get(self.chosen.as_ref()?).map(|s| &s.tree)
    }

    pub fn render(&mut self, now: SystemTime) -> DiskView {
        let drives: Vec<Drive> = self
            .drives
            .iter()
            .map(|d| Drive {
                path: d.path.display().to_string().into(),
                label: d.label.as_str().into(),
                space: format!("{} of {}", bytes(d.used), bytes(d.total)).into(),
                note: match (self.scans.contains_key(&d.path), &self.scanning) {
                    (_, Some((p, _))) if *p == d.path => "scanning".into(),
                    (true, _) => "".into(),
                    (false, _) => "not scanned".into(),
                },
            })
            .collect();
        let mut view = DiskView {
            drive: self
                .drives
                .iter()
                .position(|d| Some(&d.path) == self.chosen.as_ref())
                .map_or(-1, |i| i as i32),
            drives: model(drives),
            ..DiskView::default()
        };
        let Some(drive) = self.drive().cloned() else {
            self.pieces.clear();
            return view;
        };
        // The drive's space now; the chart keeps the space at its scan.
        let space = format!("{} used of {}", bytes(drive.used), bytes(drive.total));
        view.error = self.error.clone().unwrap_or_default().into();
        if let Some((path, progress)) = &self.scanning
            && *path == drive.path
        {
            let done = progress.bytes.load(Ordering::Relaxed);
            view.scanning = true;
            view.progress = (done as f64 / drive.used.max(1) as f64).min(1.0) as f32;
            let files = progress.files.load(Ordering::Relaxed);
            view.progress_text = match files {
                // Before the first file, or while pkexec asks for the password.
                0 => format!("Scanning {}", drive.path.display()),
                _ => format!(
                    "Scanning {} · {} files, {} so far",
                    drive.path.display(),
                    thousands(files),
                    bytes(done)
                ),
            }
            .into();
        }
        let Some(scan) = self.scans.get(&drive.path) else {
            view.space = space.into();
            self.pieces.clear();
            return view;
        };
        let tree = &scan.tree;
        view.scanned = true;
        let age = now.duration_since(scan.at).unwrap_or_default();
        view.space = format!("{space} · scanned {}", ago(age)).into();
        let centre = descend(tree, &self.zoom).expect("the zoom is a path in the tree");
        let top = self.zoom.is_empty().then_some(scan);
        self.pieces = layout(centre, top);
        let base = top.map_or(centre.size, |s| s.used).max(1);

        // Where it is: the drive, then each folder zoomed into.
        let mut names = vec![drive.path.display().to_string()];
        let mut folder = tree;
        for &i in &self.zoom {
            folder = &folder.folders[i];
            names.push(folder.name.clone());
        }
        let full = |trail: &[usize]| {
            let mut path = drive.path.clone();
            path.extend(names.iter().skip(1));
            let mut f = centre;
            for &i in trail {
                f = &f.folders[i];
                path.push(&f.name);
            }
            path.display().to_string()
        };
        let hovered = match self.hover {
            Some(Hover::Piece(i)) if i < self.pieces.len() => Some(i),
            _ => None,
        };
        view.centre_hovered = self.hover == Some(Hover::Centre);
        view.pointer = view.centre_hovered
            || hovered.is_some_and(|i| {
                let p = &self.pieces[i];
                p.kind == Kind::Folder && !folder_at(centre, &p.trail).folders.is_empty()
            });
        view.zoomed = !self.zoom.is_empty();
        view.centre_size = bytes(top.map_or(centre.size, |s| s.used)).into();
        view.centre_name = if view.zoomed {
            centre.name.as_str().into()
        } else {
            "used".into()
        };
        view.crumbs = model(names.iter().map(SharedString::from).collect());
        view.arcs = model(
            self.pieces
                .iter()
                .enumerate()
                .map(|(i, p)| arc(p, hovered == Some(i)))
                .collect(),
        );
        let hovered_row = hovered.map(|i| self.pieces[i].row);
        let uncounted = uncounted(scan.admin);
        let admin_worth = !view.scanning && !scan.admin;
        view.rows = model(
            self.pieces
                .iter()
                .filter(|p| p.ring == 1)
                .map(|p| DiskRow {
                    name: match p.kind {
                        Kind::Folder => folder_at(centre, &p.trail).name.as_str().into(),
                        _ => name(p.kind).into(),
                    },
                    size: bytes(p.size).into(),
                    share: match p.kind {
                        Kind::Free => "".into(),
                        _ => share(p.size, base).into(),
                    },
                    series: series(p),
                    kind: segment_kind(p.kind),
                    tip: match p.kind {
                        Kind::Uncounted => uncounted.into(),
                        _ => "".into(),
                    },
                    admin: p.kind == Kind::Uncounted
                        && admin_worth
                        && p.size as f64 >= ADMIN_WORTH * scan.total as f64,
                    hovered: hovered_row == Some(p.row),
                    zoomable: p.kind == Kind::Folder
                        && !folder_at(centre, &p.trail).folders.is_empty(),
                })
                .collect(),
        );
        if let Some(p) = hovered.map(|i| &self.pieces[i]) {
            let size = bytes(p.size);
            let (title, detail) = match p.kind {
                Kind::Folder => (format!("{} · {size}", full(&p.trail)), String::new()),
                Kind::Other => (
                    format!("Other folders in {} · {size}", full(&p.trail)),
                    folded(&p.folded, &names[names.len() - 1]),
                ),
                Kind::Uncounted => (format!("{} · {size}", name(p.kind)), uncounted.into()),
                Kind::Free => (format!("Free · {size}"), String::new()),
            };
            (view.tip_title, view.tip_detail) = (title.into(), detail.into());
        }
        view
    }
}

fn ring_width() -> f64 {
    (SIDE / 2.0 - HOLE) / RINGS as f64
}

fn descend<'a>(tree: &'a Folder, trail: &[usize]) -> Option<&'a Folder> {
    trail.iter().try_fold(tree, |f, &i| f.folders.get(i))
}

fn folder_at<'a>(centre: &'a Folder, trail: &[usize]) -> &'a Folder {
    descend(centre, trail).expect("a piece's trail is in the tree")
}

/// The rings around `centre`. At the drive's top (`drive`, its space at the scan), the first ring
/// also holds the used space no folder counted and the free space, so the circle is the whole
/// drive; zoomed in, it is the centre folder.
fn layout(centre: &Folder, drive: Option<&Scan>) -> Vec<Piece> {
    let (base, circle) = match drive {
        Some(d) => (d.used, d.total.max(centre.size)),
        None => (centre.size, centre.size),
    };
    let mut pieces = Vec::new();
    if circle == 0 {
        return pieces;
    }
    let per_byte = TAU / circle as f64;
    let end = place(&mut pieces, centre, &[], 1, 0.0, per_byte, base, None);
    if let Some(d) = drive {
        let mut at = end;
        for (kind, size) in [
            (Kind::Uncounted, d.used.saturating_sub(centre.size)),
            // Files that grew during the scan can count past the drive's used space.
            (Kind::Free, d.total.saturating_sub(d.used.max(centre.size))),
        ] {
            let to = at + size as f64 * per_byte;
            if size > 0 {
                pieces.push(Piece {
                    kind,
                    ring: 1,
                    from: at,
                    to,
                    size,
                    trail: Vec::new(),
                    row: pieces.iter().filter(|p| p.ring == 1).count(),
                    folded: Vec::new(),
                });
            }
            at = to;
        }
    }
    pieces
}

/// Places `folder`'s folders in `ring` from angle `from`, and their folders further out;
/// returns where they end. `row` is the ring-1 arc they sit under, None for ring 1 itself.
#[allow(clippy::too_many_arguments)]
fn place(
    pieces: &mut Vec<Piece>,
    folder: &Folder,
    trail: &[usize],
    ring: usize,
    from: f64,
    per_byte: f64,
    base: u64,
    row: Option<usize>,
) -> f64 {
    let mut at = from;
    let mut shown = 0;
    let mut folded = Vec::new();
    for (i, sub) in folder.folders.iter().enumerate() {
        if (sub.size as f64) < FOLDED * base as f64 {
            folded.push(sub.name.clone());
            continue;
        }
        let row = row.unwrap_or_else(|| pieces.iter().filter(|p| p.ring == 1).count());
        let mut sub_trail = trail.to_vec();
        sub_trail.push(i);
        let to = at + sub.size as f64 * per_byte;
        pieces.push(Piece {
            kind: Kind::Folder,
            ring,
            from: at,
            to,
            size: sub.size,
            trail: sub_trail.clone(),
            row,
            folded: Vec::new(),
        });
        if ring < RINGS {
            place(
                pieces,
                sub,
                &sub_trail,
                ring + 1,
                at,
                per_byte,
                base,
                Some(row),
            );
        }
        shown += sub.size;
        at = to;
    }
    // The rest: the folders folded and the files directly in this folder. A folder holding only
    // files shows nothing further out.
    let rest = folder.size.saturating_sub(shown);
    if rest > 0 && (!folder.folders.is_empty() || ring == 1) {
        let to = at + rest as f64 * per_byte;
        pieces.push(Piece {
            kind: Kind::Other,
            ring,
            from: at,
            to,
            size: rest,
            trail: trail.to_vec(),
            row: row.unwrap_or_else(|| pieces.iter().filter(|p| p.ring == 1).count()),
            folded,
        });
        at = to;
    }
    at
}

fn arc(p: &Piece, hovered: bool) -> DiskArc {
    let r0 = HOLE + (p.ring - 1) as f64 * ring_width() + GAP / 2.0;
    let r1 = r0 + ring_width() - GAP;
    // The same gap between arcs at both radii; arcs too thin for it aren't drawn.
    let (inner, outer) = (GAP / 2.0 / r0, GAP / 2.0 / r1);
    let span = (p.to - p.from).min(TAU - 0.002);
    let commands = if span > 2.0 * inner {
        let point = |r: f64, a: f64| {
            let (x, y) = (SIDE / 2.0 + r * a.sin(), SIDE / 2.0 - r * a.cos());
            format!("{x:.1} {y:.1}")
        };
        let (a0, a1) = (p.from + outer, p.from + span - outer);
        let (b0, b1) = (p.from + inner, p.from + span - inner);
        let large = |s: f64| if s > std::f64::consts::PI { 1 } else { 0 };
        format!(
            "M {} A {r1:.1} {r1:.1} 0 {} 1 {} L {} A {r0:.1} {r0:.1} 0 {} 0 {} Z",
            point(r1, a0),
            large(a1 - a0),
            point(r1, a1),
            point(r0, b1),
            large(b1 - b0),
            point(r0, b0)
        )
    } else {
        String::new()
    };
    DiskArc {
        commands: commands.into(),
        series: series(p),
        kind: segment_kind(p.kind),
        // Lighter further out, full colour under the pointer.
        shade: if hovered {
            0.0
        } else {
            [0.0, 0.35, 0.55][p.ring - 1]
        },
        hovered,
    }
}

/// A folder's colour comes from the ring-1 folder it sits in.
fn series(p: &Piece) -> i32 {
    match p.kind {
        Kind::Folder => (p.row % SERIES) as i32,
        _ => -1,
    }
}

/// Drawn as the bars draw these: a folder in its series colour, Other folders as Other apps,
/// Other used space as Left by closed apps, Free as free.
fn segment_kind(kind: Kind) -> SegmentKind {
    match kind {
        Kind::Folder => SegmentKind::App,
        Kind::Other => SegmentKind::Other,
        Kind::Uncounted => SegmentKind::Closed,
        Kind::Free => SegmentKind::Free,
    }
}

fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::Folder => "",
        Kind::Other => "Other folders",
        Kind::Uncounted => "Other used space",
        Kind::Free => "Free",
    }
}

/// What "Other folders" holds, as its tooltip's second line.
fn folded(names: &[String], centre: &str) -> String {
    match names {
        [] => "Files only".into(),
        [one] => format!("{one}, under 5% of {centre}, and files"),
        [first, rest @ ..] => format!(
            "{first} and {} more, each under 5% of {centre}, and files",
            rest.len()
        ),
    }
}

fn share(part: u64, whole: u64) -> String {
    let p = part as f64 / whole as f64 * 100.0;
    if p < 1.0 {
        "<1%".into()
    } else {
        format!("{p:.0}%")
    }
}

/// What Other used space holds: in folders this account can't open, unless scanned as admin.
fn uncounted(admin: bool) -> &'static str {
    if admin {
        "Used, but not in a folder: other subvolumes and the filesystem's own records."
    } else {
        "Used, but in folders this account can't open (root's, other users'), other subvolumes \
         and the filesystem's own records."
    }
}

fn ago(d: Duration) -> String {
    match d.as_secs() / 60 {
        0 => "just now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m @ 60..1440 => format!("{} h ago", m / 60),
        1440..2880 => "1 day ago".into(),
        m => format!("{} days ago", m / 1440),
    }
}

/// 184000 as "184,000".
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const G: u64 = 1 << 30;

    fn folder(name: &str, size: u64, folders: Vec<Folder>) -> Folder {
        Folder {
            name: name.into(),
            size,
            folders,
        }
    }

    /// A scanned `/`, as `scripts/screenshots` shows it.
    pub fn sample() -> (Mount, Scan) {
        let leaf = |name: &str, gb: f64| folder(name, (gb * G as f64) as u64, Vec::new());
        let tree = folder(
            "/",
            412 * G,
            vec![
                folder(
                    "home",
                    268 * G,
                    vec![folder(
                        "tony",
                        266 * G,
                        vec![
                            folder(
                                "t3-apps",
                                72 * G,
                                vec![leaf("SebWatch", 31.0), leaf("SebChat", 22.0)],
                            ),
                            folder(
                                "Android",
                                58 * G,
                                vec![leaf("avd", 44.0), leaf("platform-tools", 0.3)],
                            ),
                            folder(
                                "cache",
                                48 * G,
                                vec![leaf("pip", 21.0), leaf("uv", 14.0), leaf("mesa", 1.2)],
                            ),
                            folder(".local", 41 * G, vec![leaf("share", 38.0)]),
                            leaf("Downloads", 19.0),
                            leaf("Documents", 2.1),
                        ],
                    )],
                ),
                folder(
                    "var",
                    64 * G,
                    vec![
                        folder(
                            "lib",
                            51 * G,
                            vec![leaf("flatpak", 28.0), leaf("docker", 18.0)],
                        ),
                        leaf("log", 6.0),
                    ],
                ),
                folder(
                    "usr",
                    38 * G,
                    vec![leaf("lib", 22.0), leaf("share", 11.0), leaf("bin", 1.9)],
                ),
                folder(
                    "opt",
                    27 * G,
                    vec![leaf("wechat", 9.0), leaf("zscaler", 4.0)],
                ),
                leaf("snap", 9.0),
                leaf("boot", 0.3),
            ],
        );
        let mount = Mount {
            path: "/".into(),
            label: "Samsung SSD 980".into(),
            used: 415 * G,
            total: 931 * G,
        };
        let scan = Scan {
            tree,
            at: SystemTime::now(),
            used: mount.used,
            total: mount.total,
            admin: false,
        };
        (mount, scan)
    }

    fn scanned() -> Disk {
        let (mount, scan) = sample();
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        disk.add("/".into(), scan);
        disk
    }

    fn names(view: &DiskView) -> Vec<String> {
        slint::Model::iter(&view.rows)
            .map(|r| r.name.to_string())
            .collect()
    }

    #[test]
    fn folders_under_5_percent_fold_into_other_folders_and_the_drive_adds_up() {
        let mut disk = scanned();
        let view = disk.render(SystemTime::now());
        // snap (9 GB) and boot are under 5% of 415 GB used.
        assert_eq!(
            names(&view),
            [
                "home",
                "var",
                "usr",
                "opt",
                "Other folders",
                "Other used space",
                "Free"
            ]
        );
        let ring1: u64 = disk
            .pieces
            .iter()
            .filter(|p| p.ring == 1)
            .map(|p| p.size)
            .sum();
        assert_eq!(ring1, 931 * G);
        let other = disk
            .pieces
            .iter()
            .find(|p| p.ring == 1 && p.kind == Kind::Other)
            .unwrap();
        assert_eq!(other.folded, ["snap", "boot"]);
        // A folder of files only (Downloads) has no ring outside it.
        assert!(disk.pieces.iter().all(|p| p.ring <= RINGS));
        // 3 GB the scan couldn't open, 0.3% of the drive: not worth a scan as admin.
        let rows: Vec<DiskRow> = slint::Model::iter(&view.rows).collect();
        assert!(rows.iter().all(|r| !r.admin));
        assert!(
            rows[5]
                .tip
                .starts_with("Used, but in folders this account can't open")
        );

        // The drive fills up after the scan: the chart still adds up to the drive, as scanned.
        let (mut mount, _) = sample();
        mount.used = 900 * G;
        disk.set_drives(vec![mount]);
        let view = disk.render(SystemTime::now());
        let ring1: u64 = disk
            .pieces
            .iter()
            .filter(|p| p.ring == 1)
            .map(|p| p.size)
            .sum();
        assert_eq!(ring1, 931 * G);
        let space = format!("{} used of {} · scanned", bytes(900 * G), bytes(931 * G));
        assert!(view.space.starts_with(&space));

        // Root-owned folders hide 140 GB: Scan as admin shows on that row.
        let (_, mut scan) = sample();
        scan.used = 552 * G;
        disk.add("/".into(), scan);
        let view = disk.render(SystemTime::now());
        let rows: Vec<DiskRow> = slint::Model::iter(&view.rows).collect();
        let admin: Vec<&str> = rows
            .iter()
            .filter(|r| r.admin)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(admin, ["Other used space"]);
    }

    /// A hovered arc that the next scan's smaller tree no longer has.
    #[test]
    fn a_new_scan_under_the_pointer_renders() {
        let mut disk = scanned();
        disk.render(SystemTime::now());
        disk.hover = Some(Hover::Piece(disk.pieces.len() - 1));
        let (_, mut scan) = sample();
        scan.tree.folders.truncate(1);
        disk.finished("/".into(), Ended::Done(scan));
        let view = disk.render(SystemTime::now());
        assert_eq!(
            names(&view),
            ["home", "Other folders", "Other used space", "Free"]
        );
        assert!(!disk.click());
    }

    #[test]
    fn a_drive_scans_when_new_or_a_day_old_and_rescan_waits_for_the_running_scan() {
        let (root, _) = sample();
        let home = Mount {
            path: "/home".into(),
            ..root.clone()
        };
        let mut disk = scanned();
        disk.set_drives(vec![root, home]);
        let now = SystemTime::now();
        // Scanned just now: shown as it is.
        assert!(disk.start(Ask::IfOld, now).is_none());
        // A day later it scans again.
        let (path, ..) = disk.start(Ask::IfOld, now + STALE).unwrap();
        assert_eq!(path, Path::new("/"));
        // /home is chosen and Rescan pressed while / scans: it waits, then starts.
        disk.choose(Path::new("/home"));
        assert!(disk.start(Ask::Again, now).is_none());
        let (_, scan) = sample();
        disk.finished("/".into(), Ended::Done(scan.clone()));
        disk.add("/home".into(), scan);
        let (path, _, admin) = disk.start(Ask::IfOld, now).unwrap();
        assert_eq!((path.as_path(), admin), (Path::new("/home"), false));
        disk.finished(path, Ended::Failed("Not allowed to scan as admin.".into()));
        assert_eq!(disk.render(now).error, "Not allowed to scan as admin.");
    }

    #[test]
    fn a_scan_saves_as_text_and_comes_back_the_same() {
        let (_, mut scan) = sample();
        scan.at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        scan.tree.folders[0].name = "two words".into();
        let text = scan.to_text();
        assert!(text.starts_with("sebwatch disk scan 1\n1790000000 "));
        assert_eq!(Scan::from_text(&text), Some(scan));
        assert_eq!(
            Scan::from_text("sebwatch disk scan 1\n1 2 3 0\n0 5 /\n2 1 deep\n"),
            None
        );
    }

    /// pkexec stands in as a script: what it prints, and how it exits.
    #[test]
    fn a_scan_as_admin_reads_progress_then_the_scan_and_maps_pkexec_exits() {
        let dir = tempfile::tempdir().unwrap();
        let (_, mut scan) = sample();
        // Saved to the second.
        scan.at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        let reply = dir.path().join("reply");
        std::fs::write(&reply, format!("progress 12 4096\n{}", scan.to_text())).unwrap();
        let run = |script: String| {
            let stub = dir.path().join("pkexec");
            std::fs::write(&stub, format!("#!/bin/sh\n{script}\n")).unwrap();
            let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(&stub, executable).unwrap();
            let progress = Progress::default();
            let ended = as_admin(&[stub.as_os_str()], Path::new("/"), &progress);
            (ended, progress.files.load(Ordering::Relaxed))
        };
        let shown = format!(
            "[ \"$1\" = {SERVE} ] && [ \"$2\" = / ] && cat {}",
            reply.display()
        );
        assert_eq!(run(shown), (Ended::Done(scan), 12));
        assert_eq!(run("exit 126".into()).0, Ended::Cancelled);
        let refused =
            "echo 'Error executing command as another user: Not authorized' >&2; exit 127";
        assert_eq!(
            run(refused.into()).0,
            Ended::Failed("Not allowed to scan as admin.".into())
        );
    }

    /// The root half writes what the app half reads.
    #[test]
    fn serve_writes_progress_lines_then_the_scan() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("big")).unwrap();
        std::fs::write(root.path().join("big/data"), vec![1u8; 2 << 20]).unwrap();
        let mut out = Vec::new();
        assert!(serve(root.path(), &mut out));
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("progress "));
        let scan = Scan::from_text(&text[text.find(HEADER).unwrap()..]).unwrap();
        assert!(scan.admin);
        assert_eq!(scan.tree.folders[0].name, "big");
    }

    #[test]
    fn a_click_zooms_into_a_folder_and_the_centre_or_path_goes_back() {
        let mut disk = scanned();
        disk.render(SystemTime::now());
        // Straight up, in the first ring: home, the first folder.
        assert!(disk.point(0.5, 0.5 - 0.17));
        assert!(disk.click());
        let view = disk.render(SystemTime::now());
        assert_eq!(view.centre_name, "home");
        // The 2 GB beside tony is files and small folders.
        assert_eq!(names(&view), ["tony", "Other folders"]);
        assert!(disk.row(0));
        let view = disk.render(SystemTime::now());
        assert_eq!(slint::Model::row_count(&view.crumbs), 3);
        // Under 5% of tony (266 GB): Documents folds, Downloads (19 GB, 7%) stays.
        assert_eq!(
            names(&view),
            [
                "t3-apps",
                "Android",
                "cache",
                ".local",
                "Downloads",
                "Other folders"
            ]
        );
        disk.point(0.5, 0.5);
        assert!(disk.click());
        assert_eq!(disk.render(SystemTime::now()).centre_name, "home");
        assert!(disk.crumb(0));
        assert_eq!(disk.render(SystemTime::now()).centre_name, "used");
    }
}
