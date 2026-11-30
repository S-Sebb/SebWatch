//! The Disk page: the drives to pick from, each drive's last scan, and the sunburst of the folder
//! zoomed into, laid out as rings of arcs.

use std::collections::HashMap;
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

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
/// Series colours, as the bars have.
const SERIES: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Folder,
    Other,
    Unreadable,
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

#[derive(Default)]
pub struct Disk {
    drives: Vec<Mount>,
    chosen: Option<PathBuf>,
    scans: HashMap<PathBuf, (Folder, Instant)>,
    scanning: Option<(PathBuf, Arc<Progress>)>,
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
        }
    }

    /// Picks the drive at `path`, if it is mounted: as remembered, or chosen in the picker.
    pub fn choose(&mut self, path: &Path) {
        if self.drives.iter().any(|d| d.path == path) && self.chosen.as_deref() != Some(path) {
            self.chosen = Some(path.into());
            self.zoom.clear();
        }
    }

    fn drive(&self) -> Option<&Mount> {
        self.drives
            .iter()
            .find(|d| Some(&d.path) == self.chosen.as_ref())
    }

    /// The chosen drive has no scan yet and none is running.
    pub fn unscanned(&self) -> bool {
        self.scanning.is_none()
            && self
                .chosen
                .as_ref()
                .is_some_and(|c| !self.scans.contains_key(c))
    }

    /// A scan of the chosen drive starts: what to scan and its progress.
    pub fn start(&mut self) -> Option<(PathBuf, Arc<Progress>)> {
        if self.scanning.is_some() {
            return None;
        }
        let path = self.chosen.clone()?;
        let progress = Arc::new(Progress::default());
        self.scanning = Some((path.clone(), progress.clone()));
        Some((path, progress))
    }

    pub fn cancel(&mut self) {
        if let Some((_, progress)) = &self.scanning {
            progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// A scan ended: its tree, or None when cancelled (the last scan then stays).
    pub fn finished(&mut self, path: PathBuf, tree: Option<Folder>, at: Instant) {
        self.scanning = None;
        if let Some(tree) = tree {
            if self.chosen.as_ref() == Some(&path) {
                self.zoom.clear();
            }
            self.scans.insert(path, (tree, at));
        }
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
            Some(Hover::Piece(i)) if self.pieces[i].kind == Kind::Folder => {
                let trail = self.pieces[i].trail.clone();
                self.zoom_into(trail)
            }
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
        self.scans.get(self.chosen.as_ref()?).map(|s| &s.0)
    }

    pub fn render(&mut self, now: Instant) -> DiskView {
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
        let space = format!("{} used of {}", bytes(drive.used), bytes(drive.total));
        if let Some((path, progress)) = &self.scanning
            && *path == drive.path
        {
            let done = progress.bytes.load(Ordering::Relaxed);
            view.scanning = true;
            view.progress = (done as f64 / drive.used.max(1) as f64).min(1.0) as f32;
            view.progress_text = format!(
                "Scanning {} … {} files, {} so far",
                drive.path.display(),
                thousands(progress.files.load(Ordering::Relaxed)),
                bytes(done)
            )
            .into();
        }
        let Some((tree, at)) = self.scans.get(&drive.path) else {
            view.space = space.into();
            self.pieces.clear();
            return view;
        };
        view.scanned = true;
        view.space = format!("{space} · scanned {}", ago(now.duration_since(*at))).into();
        let centre = descend(tree, &self.zoom).expect("the zoom is a path in the tree");
        let top = self.zoom.is_empty().then_some(&drive);
        self.pieces = layout(centre, top);
        let base = top.map_or(centre.size, |d| d.used).max(1);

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
            Some(Hover::Piece(i)) => Some(i),
            _ => None,
        };
        view.centre_hovered = self.hover == Some(Hover::Centre);
        view.pointer = view.centre_hovered
            || hovered.is_some_and(|i| {
                let p = &self.pieces[i];
                p.kind == Kind::Folder && !folder_at(centre, &p.trail).folders.is_empty()
            });
        view.zoomed = !self.zoom.is_empty();
        view.centre_size = bytes(top.map_or(centre.size, |d| d.used)).into();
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
                Kind::Unreadable => (
                    format!("Unreadable · {size}"),
                    "Folders you can't open, and the filesystem's own records".into(),
                ),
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

/// The rings around `centre`. At the drive's top (`drive`), the first ring also holds what the
/// scan couldn't read and the free space, so the circle is the whole drive; zoomed in, it is the
/// centre folder.
fn layout(centre: &Folder, drive: Option<&Mount>) -> Vec<Piece> {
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
            (Kind::Unreadable, d.used.saturating_sub(centre.size)),
            (Kind::Free, d.total.saturating_sub(d.used)),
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
/// Unreadable as Left by closed apps, Free as free.
fn segment_kind(kind: Kind) -> SegmentKind {
    match kind {
        Kind::Folder => SegmentKind::App,
        Kind::Other => SegmentKind::Other,
        Kind::Unreadable => SegmentKind::Closed,
        Kind::Free => SegmentKind::Free,
    }
}

fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::Folder => "",
        Kind::Other => "Other folders",
        Kind::Unreadable => "Unreadable",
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

fn ago(d: std::time::Duration) -> String {
    match d.as_secs() / 60 {
        0 => "just now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m => format!("{} h ago", m / 60),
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
    pub fn sample() -> (Mount, Folder) {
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
        (mount, tree)
    }

    fn scanned() -> Disk {
        let (mount, tree) = sample();
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        disk.finished("/".into(), Some(tree), Instant::now());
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
        let view = disk.render(Instant::now());
        // snap (9 GB) and boot are under 5% of 415 GB used.
        assert_eq!(
            names(&view),
            [
                "home",
                "var",
                "usr",
                "opt",
                "Other folders",
                "Unreadable",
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
    }

    #[test]
    fn a_click_zooms_into_a_folder_and_the_centre_or_path_goes_back() {
        let mut disk = scanned();
        disk.render(Instant::now());
        // Straight up, in the first ring: home, the first folder.
        assert!(disk.point(0.5, 0.5 - 0.17));
        assert!(disk.click());
        let view = disk.render(Instant::now());
        assert_eq!(view.centre_name, "home");
        // The 2 GB beside tony is files and small folders.
        assert_eq!(names(&view), ["tony", "Other folders"]);
        assert!(disk.row(0));
        let view = disk.render(Instant::now());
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
        assert_eq!(disk.render(Instant::now()).centre_name, "home");
        assert!(disk.crumb(0));
        assert_eq!(disk.render(Instant::now()).centre_name, "used");
    }
}
