//! The Disk page: the drives to pick from, each drive's last scan, and the sunburst of the folder
//! zoomed into, laid out as rings of arcs.

use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fmt::Write as _;
#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use slint::{ModelRc, SharedString, VecModel};

use crate::i18n;
use crate::model::bytes;
use crate::{DiskArc, DiskRow, DiskView, Drive, SegmentKind};
use sebwatch_core::disk::{Folder, Mount, Progress};
use sebwatch_core::host::{Host, Native};

/// Rings around the centre.
const RINGS: usize = 3;
/// Folders smaller than this share of the centre folder fold into ring 1's remainder.
const FOLDED_INNER: f64 = 0.03;
/// Subfolders smaller than this share of the whole circle (~4.3° of arc) fold on outer rings.
const FOLDED_OUTER: f64 = 0.012;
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
/// Only Linux currently supports elevating a disk scan (via `pkexec`).
const SUPPORTS_ADMIN_SCAN: bool = cfg!(target_os = "linux");

/// A drive's scan: its folders, and the drive's space when it was scanned, so the chart adds up
/// whatever the drive holds now.
#[derive(Debug, Clone, PartialEq)]
pub struct Scan {
    pub tree: Folder,
    pub at: SystemTime,
    pub used: u64,
    pub total: u64,
    /// The filesystem scanned (`Mount::id`): a saved scan counts only for the same one.
    pub id: u64,
    /// Scanned as root, every folder open.
    pub admin: bool,
}

const HEADER: &str = "sebwatch disk scan 3";

impl Scan {
    /// The scan as text: a header, then each folder in order as
    /// `<depth> <size> <files> <small_folders> <name>`.
    fn to_text(&self) -> String {
        fn folder(out: &mut String, f: &Folder, depth: usize) {
            // A line per folder: a newline in a name is kept as a space.
            let _ = writeln!(
                out,
                "{depth} {} {} {} {}",
                f.size,
                f.files,
                u8::from(f.small_folders),
                f.name.replace('\n', " ")
            );
            for sub in &f.folders {
                folder(out, sub, depth + 1);
            }
        }
        let at = self
            .at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let mut out = format!(
            "{HEADER}\n{} {} {} {} {}\n",
            at.as_secs(),
            self.used,
            self.total,
            u8::from(self.admin),
            self.id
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
        let &[at, used, total, admin, id] = head.as_slice() else {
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
            let mut fields = line.splitn(5, ' ');
            let depth: usize = fields.next()?.parse().ok()?;
            let size = fields.next()?.parse().ok()?;
            let files = fields.next()?.parse().ok()?;
            let small_folders = match fields.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            if depth > open.len() || (depth == 0 && !open.is_empty()) {
                return None;
            }
            while open.len() > depth {
                close(&mut open)?;
            }
            open.push(Folder {
                name: fields.next()?.into(),
                size,
                files,
                small_folders,
                folders: Vec::new(),
            });
        }
        while open.len() > 1 {
            close(&mut open)?;
        }
        Some(Scan {
            tree: open.pop()?,
            at: SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(at))?,
            used,
            total,
            id,
            admin: admin == 1,
        })
    }

    /// The saved scan of `drive` from the last run, if it was of the filesystem mounted there now.
    pub fn load(drive: &Mount) -> Option<Scan> {
        Scan::read(&saved(&drive.path)?, drive)
    }

    fn read(file: &Path, drive: &Mount) -> Option<Scan> {
        Scan::from_text(&std::fs::read_to_string(file).ok()?).filter(|scan| scan.id == drive.id)
    }

    fn save(&self, drive: &Path) {
        if let Some(file) = saved(drive)
            && let Err(error) = self.write(&file)
        {
            eprintln!(
                "sebwatch: cannot save the scan of {}: {error}",
                drive.display()
            );
        }
    }

    fn write(&self, file: &Path) -> std::io::Result<()> {
        use crate::platform::files::{make_private, private_dir, private_file};
        let temporary = file.with_extension("new");
        let dir = file.parent().expect("in the cache folder");
        // Only this user may read it: a scan as admin names folders in private ones. The folder
        // made private even if it was there, and the file always made anew: a mode applies only
        // to what is created. Written aside and renamed over the last, so a crash never leaves
        // half a scan.
        private_dir(std::fs::DirBuilder::new().recursive(true))
            .create(dir)
            .and_then(|()| make_private(dir))
            .and_then(|()| match std::fs::remove_file(&temporary) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            })
            .and_then(|()| {
                private_file(std::fs::OpenOptions::new().write(true).create_new(true))
                    .open(&temporary)
            })
            .and_then(|mut f| std::io::Write::write_all(&mut f, self.to_text().as_bytes()))
            .and_then(|()| std::fs::rename(&temporary, file))
    }
}

/// Where a drive's scan is kept: `sebwatch/disk/<mount point>` in the user's cache folder
/// (`$XDG_CACHE_HOME`).
fn saved(drive: &Path) -> Option<PathBuf> {
    Some(
        crate::platform::files::cache_dir()?
            .join("sebwatch")
            .join("disk")
            .join(file_name(drive)),
    )
}

/// The mount point as one file name: `/`, `\` and `:` (Windows' `C:\`) written as `%2F`, `%5C`
/// and `%3A`.
fn file_name(drive: &Path) -> String {
    drive
        .to_string_lossy()
        .replace('%', "%25")
        .replace('/', "%2F")
        .replace('\\', "%5C")
        .replace(':', "%3A")
}

/// Why a disk scan failed, kept structured so it renders live in the active language.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum ScanError {
    StartScan(String),
    FindBinary(String),
    OpenDrive(PathBuf),
    DriveChanged,
    RunPkexec(String),
    EmptyAdminOutput,
    NotAllowedAdmin,
    AdminFailed(Option<String>),
}

impl ScanError {
    pub fn message(&self) -> String {
        match (self, i18n::current()) {
            (ScanError::StartScan(e), i18n::Language::En) => format!("Can't start the scan: {e}."),
            (ScanError::StartScan(e), i18n::Language::ZhCn) => format!("无法开始扫描：{e}。"),
            (ScanError::FindBinary(e), i18n::Language::En) => {
                format!("Can't find SebWatch to scan as admin: {e}.")
            }
            (ScanError::FindBinary(e), i18n::Language::ZhCn) => {
                format!("找不到 SebWatch，无法以管理员身份扫描：{e}。")
            }
            (ScanError::OpenDrive(p), i18n::Language::En) => format!("Can't open {}.", p.display()),
            (ScanError::OpenDrive(p), i18n::Language::ZhCn) => {
                format!("无法打开 {}。", p.display())
            }
            (ScanError::DriveChanged, i18n::Language::En) => {
                "Another drive was mounted here during the scan.".into()
            }
            (ScanError::DriveChanged, i18n::Language::ZhCn) => {
                "扫描期间此处挂载了其他驱动器。".into()
            }
            (ScanError::RunPkexec(e), i18n::Language::En) => format!("Can't run pkexec: {e}."),
            (ScanError::RunPkexec(e), i18n::Language::ZhCn) => format!("无法运行 pkexec：{e}。"),
            (ScanError::EmptyAdminOutput, i18n::Language::En) => {
                "The scan as admin sent nothing back.".into()
            }
            (ScanError::EmptyAdminOutput, i18n::Language::ZhCn) => {
                "管理员扫描未返回任何结果。".into()
            }
            (ScanError::NotAllowedAdmin, i18n::Language::En) => {
                "Not allowed to scan as admin.".into()
            }
            (ScanError::NotAllowedAdmin, i18n::Language::ZhCn) => "未获得管理员扫描权限。".into(),
            (ScanError::AdminFailed(None), i18n::Language::En) => {
                "The scan as admin failed.".into()
            }
            (ScanError::AdminFailed(None), i18n::Language::ZhCn) => "管理员扫描失败。".into(),
            (ScanError::AdminFailed(Some(last)), i18n::Language::En) => {
                format!("The scan as admin failed: {last}")
            }
            (ScanError::AdminFailed(Some(last)), i18n::Language::ZhCn) => {
                format!("管理员扫描失败：{last}")
            }
        }
    }
}

/// How a scan ended.
#[derive(Debug, PartialEq)]
pub enum Ended {
    Done(Scan),
    /// Cancelled, or the admin password dismissed: the last scan stays.
    Cancelled,
    Failed(ScanError),
}

/// `tree`, scanned just now, with its filesystem's space and id.
fn scanned(tree: Folder, space: sebwatch_core::disk::Space, admin: bool) -> Scan {
    Scan {
        tree,
        at: SystemTime::now(),
        used: space.used,
        total: space.total,
        id: space.id,
        admin,
    }
}

/// A scan to run: of the drive at `path`, the filesystem `id` there when it was asked for.
pub struct Job {
    pub path: PathBuf,
    pub progress: Arc<Progress>,
    pub admin: bool,
    pub id: u64,
}

/// Runs `job` and saves its scan; as root through `pkexec` when it is as admin. Runs off the UI
/// thread: a whole system disk takes tens of seconds. A scan of another filesystem than the one
/// asked for (the drive swapped meanwhile) fails.
pub fn run(job: &Job) -> Ended {
    let (drive, progress) = (job.path.as_path(), job.progress.as_ref());
    let ended = if job.admin {
        #[cfg(target_os = "linux")]
        {
            // An AppImage's binary sits in this user's FUSE mount, which root can't open: root runs
            // the AppImage file itself.
            let program = match crate::update::Install::detect() {
                crate::update::Install::AppImage(file) => Ok(file),
                _ => std::env::current_exe(),
            };
            match program {
                Ok(program) => as_admin(&["pkexec".as_ref(), program.as_os_str()], drive, progress),
                Err(error) => Ended::Failed(ScanError::FindBinary(error.to_string())),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ended::Failed(ScanError::NotAllowedAdmin)
        }
    } else {
        match Native::scan(drive, progress) {
            Some((tree, space)) => Ended::Done(scanned(tree, space, false)),
            // Cancelled, or the mount point is no longer a folder.
            None if progress.cancel.load(Ordering::Relaxed) => Ended::Cancelled,
            None => Ended::Failed(ScanError::OpenDrive(drive.to_path_buf())),
        }
    };
    let ended = match ended {
        Ended::Done(scan) if scan.id != job.id => Ended::Failed(ScanError::DriveChanged),
        ended => ended,
    };
    if let Ended::Done(scan) = &ended {
        scan.save(drive);
    }
    ended
}

/// The scan as root: `<command> --scan-disk <drive>` ([`serve`]) under pkexec, reading its
/// progress and then its scan from a pipe while its errors drain. Cancel kills pkexec while it
/// still asks for the password; once root's scan runs, this user can't signal it, so Cancel
/// closes the pipe instead, which ends it at its next progress line.
#[cfg(target_os = "linux")]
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
        Err(error) => {
            return Ended::Failed(ScanError::RunPkexec(error.to_string()));
        }
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let cancelled = || progress.cancel.load(Ordering::Relaxed);
    let (text, err, code) = std::thread::scope(|threads| {
        let out = threads.spawn(|| {
            let mut text = String::new();
            for line in BufReader::new(stdout.expect("piped")).lines() {
                let Ok(line) = line else { break };
                if cancelled() {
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
            text
        });
        let err = threads.spawn(|| {
            let mut err = String::new();
            let _ = std::io::Read::read_to_string(&mut stderr.expect("piped"), &mut err);
            err
        });
        let mut killed = false;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) => {}
                Err(_) => break None,
            }
            if cancelled() && !killed {
                // Fails once pkexec has become root; the pipe ends that one.
                let _ = child.kill();
                killed = true;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        (
            out.join().unwrap_or_default(),
            err.join().unwrap_or_default(),
            code,
        )
    });
    if cancelled() {
        return Ended::Cancelled;
    }
    let last = err.lines().last().unwrap_or_default();
    match code {
        Some(0) => {
            Scan::from_text(&text).map_or(Ended::Failed(ScanError::EmptyAdminOutput), Ended::Done)
        }
        // pkexec: 126 when the password prompt was dismissed.
        Some(126) => Ended::Cancelled,
        // pkexec: 127 when not authorised, or when it couldn't run the program.
        Some(127) if err.contains("Not authorized") => Ended::Failed(ScanError::NotAllowedAdmin),
        _ if last.is_empty() => Ended::Failed(ScanError::AdminFailed(None)),
        _ => Ended::Failed(ScanError::AdminFailed(Some(last.to_string()))),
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
            let tree = Native::scan(&drive, &progress);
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
    let (tree, space) = tree;
    out.write_all(scanned(tree, space, true).to_text().as_bytes())
        .and_then(|()| out.flush())
        .is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Folder,
    Other,
    /// Used space of an unscanned drive, before folder breakdown is known.
    Used,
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
    /// 0-based index among shown sibling folders of the same parent, for subtle shade steps.
    sibling: usize,
    /// The folders `Kind::Other` holds, biggest first.
    folded: Vec<String>,
    /// Whether the parent folder holds direct files (`Folder::files > 0`), for accurate labeling.
    has_files: bool,
    /// Whether `< KEPT` subfolders were dropped into the parent's `size`.
    has_small_folders: bool,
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
    /// Scans asked for while another drive's ran, one per drive, first asked first: kept until
    /// they run, are cancelled or their drive goes.
    queued: Vec<(PathBuf, Ask)>,
    /// Drives whose last scan was cancelled (None) or failed (why), until their next: a drive
    /// showing again doesn't start them, only Rescan does. With the id of the filesystem it was
    /// for: another one mounted there starts afresh.
    stopped: HashMap<PathBuf, (u64, Option<ScanError>)>,
    /// Indexes from the drive's top folder down to the centre.
    zoom: Vec<usize>,
    pieces: Vec<Piece>,
    hover: Option<Hover>,
}

impl Disk {
    /// The mounted drives now; the chosen one stays chosen while mounted, else `/`, `%SystemDrive%\`,
    /// `C:\`, or the first drive is.
    pub fn set_drives(&mut self, drives: Vec<Mount>) {
        self.drives = drives;
        if !self
            .drives
            .iter()
            .any(|d| Some(&d.path) == self.chosen.as_ref())
        {
            let system_drive = std::env::var("SystemDrive").ok();
            self.chosen =
                default_drive(&self.drives, system_drive.as_deref()).map(|d| d.path.clone());
            self.zoom.clear();
            self.hover = None;
        }
        let drives = &self.drives;
        self.queued
            .retain(|(path, _)| drives.iter().any(|d| d.path == *path));
        self.stopped
            .retain(|path, (id, _)| drives.iter().any(|d| d.path == *path && d.id == *id));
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

    /// A scan of the chosen drive starts, if `ask` calls for one. Asked while another drive's
    /// scan runs, it waits for that one.
    pub fn start(&mut self, ask: Ask, now: SystemTime) -> Option<Job> {
        let path = self.chosen.clone()?;
        if ask == Ask::IfOld && !self.due(&path, now) {
            return None;
        }
        match &self.scanning {
            Some((running, _)) if *running == path => None,
            Some(_) => {
                match self.queued.iter_mut().find(|(p, _)| *p == path) {
                    // Rescan or as admin outranks a scan because it showed.
                    Some(queued) if ask != Ask::IfOld => queued.1 = ask,
                    Some(_) => {}
                    None => self.queued.push((path, ask)),
                }
                None
            }
            None => self.begin(path, ask),
        }
    }

    /// When a scan ended: the next one waiting, the chosen drive's first. One that waited only
    /// because its drive showed is dropped once another drive shows or it was scanned since.
    pub fn next(&mut self, now: SystemTime) -> Option<Job> {
        if self.scanning.is_some() {
            return None;
        }
        let queued = std::mem::take(&mut self.queued);
        self.queued = queued
            .into_iter()
            .filter(|(path, ask)| {
                *ask != Ask::IfOld || (self.chosen.as_ref() == Some(path) && self.due(path, now))
            })
            .collect();
        let first = self
            .queued
            .iter()
            .position(|(path, _)| self.chosen.as_ref() == Some(path))
            .or((!self.queued.is_empty()).then_some(0))?;
        let (path, ask) = self.queued.remove(first);
        self.begin(path, ask)
    }

    /// Showing `path` calls for a scan: none of it, or one over a day old, and its last scan
    /// wasn't cancelled and didn't fail.
    fn due(&self, path: &Path, now: SystemTime) -> bool {
        self.stopped_of(path).is_none()
            && self
                .scan_of(path)
                .is_none_or(|s| now.duration_since(s.at).unwrap_or_default() >= STALE)
    }

    /// How `path`'s last scan stopped, if it did on the filesystem mounted there now.
    /// Always of the filesystem there now: outcomes are kept only for one mounted, and
    /// `set_drives` drops them once it isn't.
    fn stopped_of(&self, path: &Path) -> Option<&Option<ScanError>> {
        self.stopped.get(path).map(|(_, why)| why)
    }

    /// `path`'s last scan, of the filesystem `id` mounted there, was cancelled (None) or failed
    /// (why).
    fn stop(&mut self, path: PathBuf, id: u64, why: Option<ScanError>) {
        self.stopped.insert(path, (id, why));
    }

    /// `path`'s scan, if it is of the filesystem mounted there now.
    fn scan_of(&self, path: &Path) -> Option<&Scan> {
        scan_of(&self.drives, &self.scans, path)
    }

    fn begin(&mut self, path: PathBuf, ask: Ask) -> Option<Job> {
        let id = self.drives.iter().find(|d| d.path == path)?.id;
        let progress = Arc::new(Progress::default());
        self.scanning = Some((path.clone(), progress.clone()));
        self.queued.retain(|(p, _)| *p != path);
        self.stopped.remove(&path);
        Some(Job {
            path,
            progress,
            admin: ask == Ask::Admin,
            id,
        })
    }

    /// Cancel on the chosen drive: its running scan, or the one waiting for another's.
    pub fn cancel(&mut self) {
        let Some(chosen) = self.chosen.clone() else {
            return;
        };
        match &self.scanning {
            Some((path, progress)) if *path == chosen => {
                progress.cancel.store(true, Ordering::Relaxed)
            }
            _ => {
                let before = self.queued.len();
                self.queued.retain(|(p, _)| *p != chosen);
                if let Some(id) = self.drives.iter().find(|d| d.path == chosen).map(|d| d.id)
                    && self.queued.len() < before
                {
                    self.stop(chosen, id, None);
                }
            }
        }
    }

    /// A scan of `path` ended.
    pub fn finished(&mut self, path: PathBuf, id: u64, ended: Ended) {
        self.scanning = None;
        // Another drive mounted there meanwhile starts afresh: neither the scan nor how it
        // ended is its.
        if !self.drives.iter().any(|d| d.path == path && d.id == id) {
            return;
        }
        match ended {
            Ended::Done(scan) => self.add(path, scan),
            Ended::Cancelled => self.stop(path, id, None),
            Ended::Failed(error) => self.stop(path, id, Some(error)),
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
                .position(|p| {
                    p.ring == ring
                        && p.to - p.from > min_drawable_span(ring)
                        && (p.from..p.to).contains(&angle)
                })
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
        self.scan_of(self.chosen.as_ref()?).map(|s| &s.tree)
    }

    pub fn render(&mut self, now: SystemTime) -> DiskView {
        let drives: Vec<Drive> = self
            .drives
            .iter()
            .map(|d| Drive {
                path: d.path.display().to_string().into(),
                label: d.label.as_str().into(),
                space: i18n::of_total(&bytes(d.used), &bytes(d.total)).into(),
                note: match &self.scanning {
                    Some((p, _)) if *p == d.path => i18n::pick("scanning", "扫描中").into(),
                    _ if self.queued.iter().any(|(p, _)| *p == d.path) => {
                        i18n::pick("waiting", "等待中").into()
                    }
                    _ if self.scan_of(&d.path).is_some() => "".into(),
                    _ => i18n::pick("not scanned", "未扫描").into(),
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
        let space = i18n::used_of(&bytes(drive.used), &bytes(drive.total));
        view.error = match self.stopped_of(&drive.path) {
            Some(Some(error)) => error.message().into(),
            _ => "".into(),
        };
        let waiting = self.queued.iter().any(|(p, _)| *p == drive.path);
        if let (true, Some((running, _))) = (waiting, &self.scanning) {
            // Shown with Cancel, which takes it out of the queue.
            view.scanning = true;
            view.progress_text = i18n::disk_waiting_for(&running.display().to_string()).into();
        } else if let Some((path, progress)) = &self.scanning
            && *path == drive.path
        {
            let done = progress.bytes.load(Ordering::Relaxed);
            view.scanning = true;
            view.progress = (done as f64 / drive.used.max(1) as f64).min(1.0) as f32;
            let files = progress.files.load(Ordering::Relaxed);
            let display_path = drive.path.display().to_string();
            view.progress_text = match files {
                // Before the first file, or while pkexec asks for the password.
                0 => i18n::disk_scanning(&display_path),
                _ => i18n::disk_scanning_progress(&display_path, &thousands(files), &bytes(done)),
            }
            .into();
        }
        let Some(scan) = scan_of(&self.drives, &self.scans, &drive.path) else {
            view.space = space.into();
            self.pieces = layout_unscanned(&drive);
            let hovered = match self.hover {
                Some(Hover::Piece(i)) if i < self.pieces.len() => Some(i),
                _ => None,
            };
            view.centre_size = bytes(drive.used).into();
            view.centre_name = i18n::pick("used", "已用").into();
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
                    .map(|p| DiskRow {
                        name: name(p).into(),
                        size: bytes(p.size).into(),
                        share: share_angle(p.to - p.from).into(),
                        series: series(p),
                        kind: segment_kind(p),
                        admin: false,
                        hovered: hovered_row == Some(p.row),
                        zoomable: false,
                    })
                    .collect(),
            );
            if let Some(p) = hovered.map(|i| &self.pieces[i]) {
                view.tip_title = format!("{} · {}", name(p), bytes(p.size)).into();
            }
            return view;
        };
        let tree = &scan.tree;
        view.scanned = true;
        let age = now.duration_since(scan.at).unwrap_or_default();
        // Match the donut centre and rows: use the drive's space as recorded at scan time.
        view.space =
            i18n::disk_scanned_space(&bytes(scan.used), &bytes(scan.total), age.as_secs()).into();
        let centre = descend(tree, &self.zoom).expect("the zoom is a path in the tree");
        let top = self.zoom.is_empty().then_some(scan);
        self.pieces = layout(centre, top);

        // Where it is: the drive, then each folder zoomed into.
        let mut names = vec![drive.path.display().to_string()];
        let mut folder = tree;
        for &i in &self.zoom {
            folder = &folder.folders[i];
            names.push(folder.name.clone());
        }
        let full = |trail: &[usize]| {
            let mut parts: Vec<&str> = names.iter().skip(1).map(String::as_str).collect();
            let mut f = centre;
            for &i in trail {
                f = &f.folders[i];
                parts.push(f.name.as_str());
            }
            join_display_path(&drive.path, parts)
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
            i18n::pick("used", "已用").into()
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
        let admin_worth = SUPPORTS_ADMIN_SCAN && !view.scanning && !scan.admin;
        view.rows = model(
            self.pieces
                .iter()
                .filter(|p| p.ring == 1)
                .map(|p| DiskRow {
                    name: match p.kind {
                        Kind::Folder => folder_at(centre, &p.trail).name.as_str().into(),
                        _ => name(p).into(),
                    },
                    size: bytes(p.size).into(),
                    share: share_angle(p.to - p.from).into(),
                    series: series(p),
                    kind: segment_kind(p),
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
                    i18n::disk_other_in(name(p), &full(&p.trail), &size),
                    folded_detail(&p.folded, p.has_files),
                ),
                Kind::Used | Kind::Uncounted | Kind::Free => {
                    (format!("{} · {size}", name(p)), String::new())
                }
            };
            (view.tip_title, view.tip_detail) = (title.into(), detail.into());
        } else if view.centre_hovered {
            // For a chart too small for its centre to say it.
            view.tip_title = format!("{} · {}", full(&[]), view.centre_size).into();
        }
        view
    }
}

/// Picks the initial drive when none is chosen: `/` on Unix, else `%SystemDrive%\`, else `C:\`,
/// else the first mounted drive.
fn default_drive<'a>(drives: &'a [Mount], system_drive: Option<&str>) -> Option<&'a Mount> {
    if let Some(root) = drives.iter().find(|d| d.path == Path::new("/")) {
        return Some(root);
    }
    if let Some(sys) = system_drive.map(str::trim).filter(|s| !s.is_empty()) {
        let mut target = sys.to_string();
        if !target.ends_with('\\') && !target.ends_with('/') {
            target.push('\\');
        }
        if let Some(found) = drives
            .iter()
            .find(|d| d.path.to_string_lossy().eq_ignore_ascii_case(&target))
        {
            return Some(found);
        }
    }
    drives
        .iter()
        .find(|d| d.path.to_string_lossy().eq_ignore_ascii_case(r"C:\"))
        .or_else(|| drives.first())
}

/// Joins subfolder names onto a drive root for tooltips without double separators on Windows
/// drive roots (`C:\` + `Users` -> `C:\Users`, even when tested on Linux).
fn join_display_path<'a>(root: &Path, parts: impl IntoIterator<Item = &'a str>) -> String {
    let root_str = root.to_string_lossy();
    let bytes = root_str.as_bytes();
    let windows_path = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/');
    if windows_path {
        let mut out = root_str.into_owned();
        for part in parts {
            if !out.ends_with('\\') && !out.ends_with('/') {
                out.push('\\');
            }
            out.push_str(part);
        }
        return out;
    }
    let mut path = root.to_path_buf();
    for part in parts {
        path.push(part);
    }
    path.display().to_string()
}

/// `path`'s scan, if it is of the filesystem mounted there now: a drive swapped while the app
/// runs doesn't show the last one's.
fn scan_of<'a>(
    drives: &[Mount],
    scans: &'a HashMap<PathBuf, Scan>,
    path: &Path,
) -> Option<&'a Scan> {
    let mounted = drives.iter().find(|d| d.path == path)?;
    scans.get(path).filter(|s| s.id == mounted.id)
}

fn ring_width() -> f64 {
    (SIDE / 2.0 - HOLE) / RINGS as f64
}

/// Minimum angular span an arc on `ring` needs to be drawn past its radial gap.
fn min_drawable_span(ring: usize) -> f64 {
    let r0 = HOLE + (ring - 1) as f64 * ring_width() + GAP / 2.0;
    GAP / r0
}

fn descend<'a>(tree: &'a Folder, trail: &[usize]) -> Option<&'a Folder> {
    trail.iter().try_fold(tree, |f, &i| f.folders.get(i))
}

fn folder_at<'a>(centre: &'a Folder, trail: &[usize]) -> &'a Folder {
    descend(centre, trail).expect("a piece's trail is in the tree")
}

/// A 1-ring `Used` + `Free` donut for a drive that hasn't finished its first scan yet.
fn layout_unscanned(drive: &Mount) -> Vec<Piece> {
    let circle = drive.total.max(drive.used);
    if circle == 0 {
        return Vec::new();
    }
    let per_byte = TAU / circle as f64;
    let mut pieces = Vec::new();
    let mut at = 0.0;
    for (kind, size) in [
        (Kind::Used, drive.used),
        (Kind::Free, drive.total.saturating_sub(drive.used)),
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
                row: pieces.len(),
                sibling: 0,
                folded: Vec::new(),
                has_files: false,
                has_small_folders: false,
            });
        }
        at = to;
    }
    pieces
}

/// The rings around `centre`. At the drive's top (`drive`, its space at the scan), the first ring
/// also holds the used space no folder counted and the free space, so the circle is the whole
/// drive; zoomed in, it is the centre folder. When scanned bytes exceed `d.used` (e.g. Btrfs
/// compression or reflinks), `Free` keeps its exact `d.total - d.used` share and the scanned
/// folders scale proportionally into `d.used`'s portion of the circle.
fn layout(centre: &Folder, drive: Option<&Scan>) -> Vec<Piece> {
    let mut pieces = Vec::new();
    match drive {
        Some(d) => {
            let total = d.total.max(d.used);
            if total == 0 {
                return pieces;
            }
            let per_byte_disk = TAU / total as f64;
            let per_byte_scanned = if centre.size > d.used && centre.size > 0 {
                (TAU * d.used as f64 / total as f64) / centre.size as f64
            } else {
                per_byte_disk
            };
            let end = place(&mut pieces, centre, &[], 1, 0.0, per_byte_scanned, None);
            let mut at = end;
            for (kind, size) in [
                (Kind::Uncounted, d.used.saturating_sub(centre.size)),
                (Kind::Free, total.saturating_sub(d.used)),
            ] {
                let to = at + size as f64 * per_byte_disk;
                if size > 0 {
                    pieces.push(Piece {
                        kind,
                        ring: 1,
                        from: at,
                        to,
                        size,
                        trail: Vec::new(),
                        row: pieces.iter().filter(|p| p.ring == 1).count(),
                        sibling: 0,
                        folded: Vec::new(),
                        has_files: false,
                        has_small_folders: false,
                    });
                }
                at = to;
            }
        }
        None => {
            if centre.size == 0 {
                return pieces;
            }
            let per_byte = TAU / centre.size as f64;
            place(&mut pieces, centre, &[], 1, 0.0, per_byte, None);
        }
    }
    pieces
}

/// Places `folder`'s folders in `ring` from angle `from`, and their folders further out;
/// returns where they end. `row` is the ring-1 arc they sit under, None for ring 1 itself.
fn place(
    pieces: &mut Vec<Piece>,
    folder: &Folder,
    trail: &[usize],
    ring: usize,
    from: f64,
    per_byte: f64,
    row: Option<usize>,
) -> f64 {
    let min_span = if ring == 1 {
        min_drawable_span(1)
    } else {
        FOLDED_OUTER * TAU
    };
    let (threshold, max_shown) = if ring == 1 {
        let base = FOLDED_INNER * folder.size as f64;
        let sub_total: u64 = folder.folders.iter().map(|s| s.size).sum();
        if folder
            .folders
            .first()
            .is_some_and(|f| (f.size as f64) < base && (f.size as f64) * per_byte > min_span)
            && (sub_total as f64) >= base
        {
            // Don't collapse every real folder into "Other" when many small folders share ring 1.
            (0.0, 5)
        } else {
            (base, usize::MAX)
        }
    } else {
        (0.0, usize::MAX)
    };
    let mut at = from;
    let mut shown = 0u64;
    let mut shown_count = 0usize;
    let mut folded = Vec::new();
    for (i, sub) in folder.folders.iter().enumerate() {
        let span = sub.size as f64 * per_byte;
        let fits = if ring == 1 {
            span > min_span && (sub.size as f64) >= threshold
        } else {
            span >= min_span
        };
        if shown_count >= max_shown || !fits {
            folded.push(sub.name.clone());
            continue;
        }
        let row = row.unwrap_or_else(|| pieces.iter().filter(|p| p.ring == 1).count());
        let mut sub_trail = trail.to_vec();
        sub_trail.push(i);
        let to = at + span;
        pieces.push(Piece {
            kind: Kind::Folder,
            ring,
            from: at,
            to,
            size: sub.size,
            trail: sub_trail.clone(),
            row,
            sibling: shown_count,
            folded: Vec::new(),
            has_files: false,
            has_small_folders: false,
        });
        if ring < RINGS {
            place(pieces, sub, &sub_trail, ring + 1, at, per_byte, Some(row));
        }
        shown += sub.size;
        shown_count += 1;
        at = to;
    }
    // The rest: folded subfolders and/or direct files. On ring 1 it always shows so the circle
    // and list add up; on outer rings it shows only beside at least one real named subfolder,
    // never as a redundant full-width cap over a folder whose children didn't qualify.
    let rest = folder.size.saturating_sub(shown);
    if rest > 0 && (ring == 1 || shown_count > 0) {
        let to = at + rest as f64 * per_byte;
        pieces.push(Piece {
            kind: Kind::Other,
            ring,
            from: at,
            to,
            size: rest,
            trail: trail.to_vec(),
            row: row.unwrap_or_else(|| pieces.iter().filter(|p| p.ring == 1).count()),
            sibling: shown_count,
            folded,
            has_files: folder.files > 0,
            has_small_folders: folder.small_folders,
        });
        at = to;
    }
    at
}

/// How far toward `Theme.view` an unhovered arc is tinted: ring 1 at full colour, outer rings
/// stepped across siblings so adjacent subfolders under the same parent stay distinct, and
/// outer-ring remainders softly tinted in their parent's hue.
fn shade(p: &Piece, hovered: bool) -> f32 {
    if hovered {
        return 0.0;
    }
    if p.kind == Kind::Other && p.ring >= 2 {
        return 0.76;
    }
    match p.ring {
        1 => 0.0,
        2 => [0.20, 0.28, 0.36, 0.44, 0.52, 0.32, 0.40, 0.48][p.sibling % 8],
        _ => [0.42, 0.48, 0.54, 0.60, 0.66, 0.45, 0.51, 0.57][p.sibling % 8],
    }
}

fn arc(p: &Piece, hovered: bool) -> DiskArc {
    let r0 = HOLE + (p.ring - 1) as f64 * ring_width() + GAP / 2.0;
    let r1 = r0 + ring_width() - GAP;
    // The same gap between arcs at both radii; arcs too thin for it aren't drawn.
    let (inner, outer) = (GAP / 2.0 / r0, GAP / 2.0 / r1);
    let span = (p.to - p.from).min(TAU - 0.002);
    let commands = if span > min_drawable_span(p.ring) {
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
        kind: segment_kind(p),
        shade: shade(p, hovered),
        hovered,
    }
}

/// A folder's colour comes from the ring-1 folder it sits in; outer-ring remainders use a soft
/// tint of the same family, and unscanned `Used` uses the first series colour.
fn series(p: &Piece) -> i32 {
    match p.kind {
        Kind::Folder => (p.row % SERIES) as i32,
        Kind::Other if p.ring >= 2 => (p.row % SERIES) as i32,
        Kind::Used => 0,
        _ => -1,
    }
}

/// Drawn as the bars draw these: folders (and outer-ring remainders) in their series colour,
/// ring-1 remainders as Other apps, Other used space as Left by closed apps, Free as free.
fn segment_kind(p: &Piece) -> SegmentKind {
    match p.kind {
        Kind::Folder | Kind::Used => SegmentKind::App,
        Kind::Other if p.ring >= 2 => SegmentKind::App,
        Kind::Other => SegmentKind::Other,
        Kind::Uncounted => SegmentKind::Closed,
        Kind::Free => SegmentKind::Free,
    }
}

fn name(p: &Piece) -> &'static str {
    match p.kind {
        Kind::Folder => "",
        Kind::Other => {
            let has_folders = !p.folded.is_empty() || p.has_small_folders;
            match (has_folders, p.has_files) {
                (false, true) => i18n::pick("Files", "文件"),
                (true, true) => i18n::pick("Other folders & files", "其他文件夹与文件"),
                (_, false) => i18n::pick("Other folders", "其他文件夹"),
            }
        }
        Kind::Used => i18n::pick("Used", "已用"),
        Kind::Uncounted => i18n::pick("Other used space", "其他已用空间"),
        Kind::Free => i18n::pick("Free", "可用"),
    }
}

/// What `Kind::Other` holds, as its tooltip's second line.
fn folded_detail(names: &[String], has_files: bool) -> String {
    i18n::disk_folded_detail(names, has_files)
}

fn share_angle(span: f64) -> String {
    let p = span / TAU * 100.0;
    if p < 1.0 {
        "<1%".into()
    } else {
        format!("{p:.0}%")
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
            files: 0,
            small_folders: false,
            folders,
        }
    }

    fn folder_with_files(name: &str, size: u64, files: u64, folders: Vec<Folder>) -> Folder {
        Folder {
            name: name.into(),
            size,
            files,
            small_folders: false,
            folders,
        }
    }

    /// A scanned `/`, as `scripts/screenshots` shows it.
    pub fn sample() -> (Mount, Scan) {
        let leaf = |name: &str, gb: f64| {
            let size = (gb * G as f64) as u64;
            folder_with_files(name, size, size, Vec::new())
        };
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
            id: 7,
        };
        let scan = Scan {
            tree,
            at: SystemTime::now(),
            used: mount.used,
            total: mount.total,
            id: mount.id,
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
    fn folders_under_threshold_fold_into_other_folders_and_the_drive_adds_up() {
        let mut disk = scanned();
        let view = disk.render(SystemTime::now());
        // snap (9 GB, 2.2%) and boot are under 3% of 412 GB scanned.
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
        // Each share is of the whole circle, the drive: home 268 GB and Free 516 GB of 931 GB.
        let share = |name: &str| {
            rows.iter()
                .find(|r| r.name == name)
                .unwrap()
                .share
                .to_string()
        };
        assert_eq!((share("home"), share("Free")), ("29%".into(), "55%".into()));

        // The drive fills up after the scan: the chart and subtitle keep the space as scanned.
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
        let space = format!("{} used of {} · scanned", bytes(415 * G), bytes(931 * G));
        assert!(view.space.starts_with(&space), "got {}", view.space);
        assert_eq!(view.centre_size, bytes(415 * G));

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
        if SUPPORTS_ADMIN_SCAN {
            assert_eq!(admin, ["Other used space"]);
        } else {
            assert!(admin.is_empty());
        }
    }

    #[test]
    fn large_other_used_space_does_not_fold_all_scanned_folders_on_ring_1() {
        let tree = folder(
            "/",
            58 * G,
            vec![
                folder("usr", 22 * G, vec![]),
                folder("var", 18 * G, vec![]),
                folder("opt", 10 * G, vec![]),
                folder("etc", G, vec![]),
            ],
        );
        let mount = Mount {
            path: "/".into(),
            label: "NVMe".into(),
            used: 758 * G,
            total: 951 * G,
            id: 1,
        };
        let scan = Scan {
            tree,
            at: SystemTime::now(),
            used: mount.used,
            total: mount.total,
            id: mount.id,
            admin: false,
        };
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        disk.add("/".into(), scan);
        let view = disk.render(SystemTime::now());
        // Folded against centre.size (58 GB), not drive.used (758 GB): usr, var, opt stay visible.
        assert_eq!(
            names(&view),
            [
                "usr",
                "var",
                "opt",
                "Other folders",
                "Other used space",
                "Free"
            ]
        );
    }

    #[test]
    fn two_tb_drive_shows_outer_ring_subfolders_without_redundant_other_caps() {
        let leaf = |name: &str, gb: u64| folder_with_files(name, gb * G, gb * G, vec![]);
        let tree = folder(
            "/mnt/Storage",
            1268 * G,
            vec![
                folder_with_files(
                    "Videos",
                    560 * G,
                    120 * G,
                    vec![
                        leaf("Trips", 180),
                        leaf("Recordings", 110),
                        leaf("Clips", 60),
                        leaf("Raw", 40),
                        leaf("Exports", 30),
                        leaf("Thumbnails", 20),
                    ],
                ),
                folder(
                    "Downloads",
                    258 * G,
                    vec![leaf("ISOs", 90), leaf("Games", 80), leaf("Docs", 10)],
                ),
                // Small subfolders below outer threshold: must NOT emit a 100%-span ring-2 Other cap.
                folder("Repos", 84 * G, vec![leaf("a", 10), leaf("b", 8)]),
            ],
        );
        let mount = Mount {
            path: "/mnt/Storage".into(),
            label: "2TB SSD".into(),
            used: 1268 * G,
            total: 2000 * G,
            id: 42,
        };
        let scan = Scan {
            tree,
            at: SystemTime::now(),
            used: mount.used,
            total: mount.total,
            id: mount.id,
            admin: false,
        };
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        disk.add("/mnt/Storage".into(), scan);
        let view = disk.render(SystemTime::now());
        // 1268 GiB formats as "1.2 TB" so it fits cleanly inside the donut centre.
        assert_eq!(view.centre_size, "1.2 TB");

        // Videos's 40 GB and 30 GB subfolders show as real ring-2 Folder slices, not Other.
        let videos_ring2: Vec<&Piece> = disk
            .pieces
            .iter()
            .filter(|p| p.ring == 2 && p.row == 0)
            .collect();
        let shown_names: Vec<&str> = videos_ring2
            .iter()
            .filter(|p| p.kind == Kind::Folder)
            .map(|p| {
                folder_at(&disk.scans[Path::new("/mnt/Storage")].tree, &p.trail)
                    .name
                    .as_str()
            })
            .collect();
        assert_eq!(
            shown_names,
            ["Trips", "Recordings", "Clips", "Raw", "Exports"]
        );

        // Sibling slices under Videos have distinct shades, and Videos's remainder uses parent series tint.
        let arcs: Vec<DiskArc> = slint::Model::iter(&view.arcs).collect();
        let videos_arcs: Vec<&DiskArc> = disk
            .pieces
            .iter()
            .zip(&arcs)
            .filter(|(p, _)| p.ring == 2 && p.row == 0)
            .map(|(_, a)| a)
            .collect();
        assert_ne!(videos_arcs[0].shade, videos_arcs[1].shade);
        let videos_other_arc = videos_arcs.last().unwrap();
        assert_eq!(videos_other_arc.kind, SegmentKind::App);
        assert_eq!(videos_other_arc.series, 0);
        assert!(videos_other_arc.shade > 0.7);

        // Repos (row 2) has no qualifying ring-2 subfolders, so it emits NO ring-2 pieces at all.
        assert!(
            !disk.pieces.iter().any(|p| p.ring == 2 && p.row == 2),
            "folder with no visible outer subfolders must not emit a full-width Other cap"
        );
    }

    #[test]
    fn other_piece_labels_distinguish_files_folders_and_mixed() {
        let render_other = |tree: Folder| -> (String, String, String) {
            let mount = Mount {
                path: "/data".into(),
                label: "SSD".into(),
                used: tree.size,
                total: tree.size,
                id: 1,
            };
            let scan = Scan {
                tree,
                at: SystemTime::now(),
                used: mount.used,
                total: mount.total,
                id: mount.id,
                admin: false,
            };
            let mut disk = Disk::default();
            disk.set_drives(vec![mount]);
            disk.add("/data".into(), scan);
            disk.render(SystemTime::now());
            let idx = disk
                .pieces
                .iter()
                .position(|p| p.ring == 1 && p.kind == Kind::Other)
                .expect("ring-1 Other piece");
            disk.hover = Some(Hover::Piece(idx));
            let view = disk.render(SystemTime::now());
            let row_name = slint::Model::iter(&view.rows)
                .last()
                .unwrap()
                .name
                .to_string();
            (
                row_name,
                view.tip_title.to_string(),
                view.tip_detail.to_string(),
            )
        };

        // 1. Direct files only (no folded subfolders): "Files", empty detail.
        let files_only = folder_with_files(
            "/data",
            100 * G,
            40 * G,
            vec![folder("big", 60 * G, vec![])],
        );
        assert_eq!(
            render_other(files_only),
            (
                "Files".into(),
                "Files in /data · 40.0 GB".into(),
                String::new()
            )
        );

        // 2. Folded subfolders only (files == 0): "Other folders", no "+ files".
        let folders_only = folder_with_files(
            "/data",
            100 * G,
            0,
            vec![
                folder("big", 96 * G, vec![]),
                folder("a", 2 * G, vec![]),
                folder("b", 2 * G, vec![]),
            ],
        );
        assert_eq!(
            render_other(folders_only),
            (
                "Other folders".into(),
                "Other folders in /data · 4.0 GB".into(),
                "a + 1 more".into()
            )
        );

        // 3. Both folded subfolders and direct files: "Other folders & files", "... + files".
        let mixed = folder_with_files(
            "/data",
            100 * G,
            10 * G,
            vec![
                folder("big", 86 * G, vec![]),
                folder("a", 2 * G, vec![]),
                folder("b", 2 * G, vec![]),
            ],
        );
        assert_eq!(
            render_other(mixed),
            (
                "Other folders & files".into(),
                "Other folders & files in /data · 14.0 GB".into(),
                "a + 1 more + files".into()
            )
        );

        // 4. Dropped < KEPT subfolders plus a small direct file: "Other folders & files", NOT "Files".
        let mut dropped_and_file =
            folder_with_files("/data", 100 * G, 4096, vec![folder("big", 60 * G, vec![])]);
        dropped_and_file.small_folders = true;
        assert_eq!(
            render_other(dropped_and_file),
            (
                "Other folders & files".into(),
                "Other folders & files in /data · 40.0 GB".into(),
                String::new()
            )
        );
    }

    #[test]
    fn scanned_larger_than_used_preserves_true_free_space() {
        // 100 GiB total, 40 GiB used (statvfs), 70 GiB scanned (e.g. Btrfs compression/reflinks).
        let tree = folder(
            "/",
            70 * G,
            vec![folder("a", 42 * G, vec![]), folder("b", 28 * G, vec![])],
        );
        let mount = Mount {
            path: "/".into(),
            label: "Btrfs SSD".into(),
            used: 40 * G,
            total: 100 * G,
            id: 9,
        };
        let scan = Scan {
            tree,
            at: SystemTime::now(),
            used: mount.used,
            total: mount.total,
            id: mount.id,
            admin: false,
        };
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        disk.add("/".into(), scan);
        let view = disk.render(SystemTime::now());
        // Free keeps its exact 60 GiB (60% of the circle); Uncounted is absent.
        assert_eq!(names(&view), ["a", "b", "Free"]);
        let rows: Vec<DiskRow> = slint::Model::iter(&view.rows).collect();
        let free = rows.iter().find(|r| r.name == "Free").unwrap();
        assert_eq!(free.size, "60.0 GB");
        assert_eq!(free.share, "60%");
        let free_piece = disk.pieces.iter().find(|p| p.kind == Kind::Free).unwrap();
        assert_eq!(free_piece.size, 60 * G);
        let free_frac = (free_piece.to - free_piece.from) / TAU;
        assert!((free_frac - 0.6).abs() < 1e-6, "free fraction {free_frac}");
        // All ring-1 arcs sum to the full circle (TAU).
        let total_angle: f64 = disk
            .pieces
            .iter()
            .filter(|p| p.ring == 1)
            .map(|p| p.to - p.from)
            .sum();
        assert!(
            (total_angle - TAU).abs() < 1e-6,
            "total angle {total_angle}"
        );
    }

    #[test]
    fn invisible_ring_one_slivers_fold_and_are_not_hoverable() {
        // 1000 GiB drive with only 5 GiB scanned (0.5% of circle < min_drawable_span(1)):
        // individual folders too thin to draw fold into Other, and pointing at an invisible
        // sliver never produces a phantom hover.
        let tree = folder(
            "/",
            5 * G,
            vec![folder("a", 3 * G, vec![]), folder("b", 2 * G, vec![])],
        );
        let mount = Mount {
            path: "/".into(),
            label: "NVMe".into(),
            used: 800 * G,
            total: 1000 * G,
            id: 3,
        };
        let scan = Scan {
            tree,
            at: SystemTime::now(),
            used: mount.used,
            total: mount.total,
            id: mount.id,
            admin: false,
        };
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        disk.add("/".into(), scan);
        let view = disk.render(SystemTime::now());
        // Neither a (0.3%) nor b (0.2%) is drawable on ring 1, so both fold into Other folders.
        assert_eq!(names(&view), ["Other folders", "Other used space", "Free"]);
        // Pointing at angle 0 (inside the 0.5% invisible Other folders sliver) must not hover it.
        disk.point(0.5, 0.5 - 0.17);
        assert_eq!(disk.hover, Some(Hover::None));
    }

    #[test]
    fn unscanned_drive_renders_used_and_free_donut_and_rows() {
        let (mount, _) = sample();
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        let view = disk.render(SystemTime::now());
        assert!(!view.scanned);
        assert_eq!(view.centre_size, "415.0 GB");
        assert_eq!(view.centre_name, "used");
        assert_eq!(names(&view), ["Used", "Free"]);
        assert_eq!(slint::Model::row_count(&view.arcs), 2);
        // Hovering the first ring-1 piece highlights Used and sets its tooltip.
        disk.hover = Some(Hover::Piece(0));
        let view = disk.render(SystemTime::now());
        assert_eq!(view.tip_title, "Used · 415.0 GB");
        assert!(!disk.click());
    }

    /// A hovered arc that the next scan's smaller tree no longer has.
    #[test]
    fn a_new_scan_under_the_pointer_renders() {
        let mut disk = scanned();
        disk.render(SystemTime::now());
        disk.hover = Some(Hover::Piece(disk.pieces.len() - 1));
        let (_, mut scan) = sample();
        scan.tree.folders.truncate(1);
        disk.finished("/".into(), 7, Ended::Done(scan));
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
        let drive = |path: &str| Mount {
            path: path.into(),
            ..root.clone()
        };
        let mut disk = scanned();
        disk.set_drives(vec![root.clone(), drive("/home"), drive("/data")]);
        let now = SystemTime::now();
        // Scanned just now: shown as it is.
        assert!(disk.start(Ask::IfOld, now).is_none());
        // A day later it scans again.
        let job = disk.start(Ask::IfOld, now + STALE).unwrap();
        assert_eq!((job.path.as_path(), job.id), (Path::new("/"), 7));
        // Rescan on /home while / scans, then /data shown: both wait, and /home's Rescan
        // isn't lost to /data.
        disk.choose(Path::new("/home"));
        assert!(disk.start(Ask::Again, now).is_none());
        disk.choose(Path::new("/data"));
        assert!(disk.start(Ask::IfOld, now).is_none());
        let view = disk.render(now);
        assert!(view.scanning);
        assert_eq!(view.progress_text, "Waiting for / to finish");
        let (_, scan) = sample();
        disk.finished("/".into(), 7, Ended::Done(scan));
        // The drive shown first, then the Rescan asked for.
        let job = disk.next(now).unwrap();
        assert_eq!(job.path, Path::new("/data"));
        disk.finished(
            job.path,
            job.id,
            Ended::Failed(ScanError::OpenDrive(PathBuf::from("/data"))),
        );
        let job = disk.next(now).unwrap();
        assert_eq!((job.path.as_path(), job.admin), (Path::new("/home"), false));
        disk.finished(
            job.path,
            job.id,
            Ended::Failed(ScanError::AdminFailed(None)),
        );
        assert!(disk.next(now).is_none());
        // Each drive keeps its own failure, and showing it again doesn't retry it.
        assert_eq!(disk.render(now).error, "Can't open /data.");
        i18n::set(i18n::Language::ZhCn);
        assert_eq!(disk.render(now).error, "无法打开 /data。");
        i18n::set(i18n::Language::En);
        assert!(disk.start(Ask::IfOld, now).is_none());
        disk.choose(Path::new("/home"));
        assert_eq!(disk.render(now).error, "The scan as admin failed.");
        // Rescan tries again, and clears it.
        let job = disk.start(Ask::Again, now).unwrap();
        assert_eq!(disk.render(now).error, "");

        // Cancel on a drive waiting takes it out of the queue, and it stays unscanned.
        disk.choose(Path::new("/"));
        assert!(disk.start(Ask::Again, now).is_none());
        disk.cancel();
        assert!(!job.progress.cancel.load(Ordering::Relaxed));
        assert!(!disk.render(now).scanning);
        disk.finished(job.path, job.id, Ended::Cancelled);
        assert!(disk.next(now).is_none());
        assert!(disk.start(Ask::IfOld, now + STALE).is_none());

        // A drive swapped out during its scan: neither the scan's end nor the old chart counts
        // against the drive there now, which shows unscanned and scans.
        let job = disk.start(Ask::Again, now).unwrap();
        disk.set_drives(vec![Mount { id: 8, ..root }]);
        disk.finished(job.path, job.id, Ended::Cancelled);
        assert_eq!(disk.render(now).error, "");
        assert!(disk.tree().is_none());
        assert_eq!(disk.start(Ask::IfOld, now).unwrap().id, 8);
    }

    #[test]
    fn a_drive_is_one_file_name() {
        assert_eq!(file_name(Path::new("/")), "%2F");
        assert_eq!(file_name(Path::new("/media/50%")), "%2Fmedia%2F50%25");
        assert_eq!(file_name(Path::new(r"C:\")), "C%3A%5C");
    }

    #[test]
    fn a_scan_saves_as_text_and_comes_back_the_same() {
        let (_, mut scan) = sample();
        scan.at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        scan.tree.folders[0].name = "two words".into();
        scan.tree.small_folders = true;
        let text = scan.to_text();
        assert!(text.starts_with("sebwatch disk scan 3\n1790000000 "));
        assert_eq!(Scan::from_text(&text), Some(scan.clone()));
        // A folder two deeper than its parent, or a time past what the clock holds: none.
        let bad = |head: &str, folders: &str| format!("sebwatch disk scan 3\n{head}\n{folders}");
        assert_eq!(
            Scan::from_text(&bad("1 2 3 0 9", "0 5 0 0 /\n2 1 0 0 deep\n")),
            None
        );
        assert_eq!(
            Scan::from_text(&bad("18446744073709551615 2 3 0 9", "0 5 0 0 /\n")),
            None
        );

        // Saved for this user only, even over a folder and a half-written file left open to
        // others, and kept only for the filesystem it scanned.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("disk/%2F");
        std::fs::create_dir(dir.path().join("disk")).unwrap();
        std::fs::write(file.with_extension("new"), "").unwrap();
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            let open = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(dir.path().join("disk"), open.clone()).unwrap();
            std::fs::set_permissions(file.with_extension("new"), open).unwrap();
            |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        };
        scan.write(&file).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(mode(&dir.path().join("disk")), 0o700);
            assert_eq!(mode(&file), 0o600);
        }
        let (mut mount, _) = sample();
        assert_eq!(Scan::read(&file, &mount), Some(scan));
        mount.id = 8;
        assert_eq!(Scan::read(&file, &mount), None);
    }

    /// pkexec stands in as a script: what it prints, and how it exits.
    // pkexec is Linux's.
    #[cfg(target_os = "linux")]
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
            // Run by sh rather than executed: a file just written can't be run while another test's
            // fork still holds it open for writing (ETXTBSY).
            let ended = as_admin(
                &["sh".as_ref(), stub.as_os_str()],
                Path::new("/"),
                &progress,
            );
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
            Ended::Failed(ScanError::NotAllowedAdmin)
        );
        // 127 for a program root can't run: what pkexec said, not a refusal.
        let unrunnable =
            "echo 'Cannot run program /tmp/.mount_x/sebwatch: Permission denied' >&2; exit 127";
        assert_eq!(
            run(unrunnable.into()).0,
            Ended::Failed(ScanError::AdminFailed(Some(
                "Cannot run program /tmp/.mount_x/sebwatch: Permission denied".into()
            )))
        );
    }

    /// Cancel while pkexec still waits for the password ends the wait.
    // pkexec is Linux's.
    #[cfg(target_os = "linux")]
    #[test]
    fn cancel_ends_a_scan_as_admin_waiting_for_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("pkexec");
        std::fs::write(&stub, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&stub, executable).unwrap();
        let progress = Progress::default();
        let started = std::time::Instant::now();
        let ended = std::thread::scope(|threads| {
            threads.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                progress.cancel.store(true, Ordering::Relaxed);
            });
            as_admin(
                &["sh".as_ref(), stub.as_os_str()],
                Path::new("/"),
                &progress,
            )
        });
        assert_eq!(ended, Ended::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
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
        // The centre names the folder it goes back from, for a chart too small to show it.
        disk.point(0.5, 0.5);
        let view = disk.render(SystemTime::now());
        // Joined with the platform's separator, as a real drive's path is.
        let tony = Path::new("/").join("home").join("tony");
        assert_eq!(view.tip_title, format!("{} · 266.0 GB", tony.display()));
        assert!(disk.click());
        assert_eq!(disk.render(SystemTime::now()).centre_name, "home");
        assert!(disk.crumb(0));
        assert_eq!(disk.render(SystemTime::now()).centre_name, "used");
    }

    #[test]
    fn default_drive_prefers_root_then_system_drive_then_c_drive() {
        let mount = |path: &str| Mount {
            path: path.into(),
            label: "SSD".into(),
            used: 10 * G,
            total: 100 * G,
            id: 1,
        };
        let linux = [mount("/mnt/Storage"), mount("/")];
        assert_eq!(
            default_drive(&linux, Some("C:")).unwrap().path,
            Path::new("/")
        );

        let win_with_b = [mount(r"B:\"), mount(r"C:\"), mount(r"D:\")];
        assert_eq!(
            default_drive(&win_with_b, None).unwrap().path,
            Path::new(r"C:\")
        );
        assert_eq!(
            default_drive(&win_with_b, Some("D:")).unwrap().path,
            Path::new(r"D:\")
        );
        assert_eq!(
            default_drive(&win_with_b, Some(r"d:\")).unwrap().path,
            Path::new(r"D:\")
        );

        let no_c = [mount(r"D:\"), mount(r"E:\")];
        assert_eq!(default_drive(&no_c, None).unwrap().path, Path::new(r"D:\"));
    }

    #[test]
    fn windows_drive_breadcrumbs_and_tooltip_paths_join_cleanly() {
        assert_eq!(join_display_path(Path::new(r"C:\"), []), r"C:\");
        assert_eq!(
            join_display_path(Path::new(r"C:\"), ["Users", "tony", "Downloads"]),
            r"C:\Users\tony\Downloads"
        );
        assert_eq!(
            join_display_path(Path::new(r"D:\Data"), ["Games"]),
            r"D:\Data\Games"
        );

        let tree = folder(
            r"C:\",
            200 * G,
            vec![
                folder(
                    "Users",
                    150 * G,
                    vec![folder(
                        "tony",
                        140 * G,
                        vec![folder_with_files("Downloads", 80 * G, 80 * G, vec![])],
                    )],
                ),
                folder("Windows", 50 * G, vec![]),
            ],
        );
        let mount = Mount {
            path: r"C:\".into(),
            label: "Windows".into(),
            used: 200 * G,
            total: 500 * G,
            id: 0x1234_5678,
        };
        let scan = Scan {
            tree,
            at: SystemTime::now(),
            used: mount.used,
            total: mount.total,
            id: mount.id,
            admin: false,
        };
        let mut disk = Disk::default();
        disk.set_drives(vec![mount]);
        disk.add(r"C:\".into(), scan);
        disk.render(SystemTime::now());
        assert!(disk.row(0)); // Users
        disk.render(SystemTime::now());
        assert!(disk.row(0)); // tony
        disk.point(0.5, 0.5);
        let view = disk.render(SystemTime::now());
        let crumbs: Vec<String> = slint::Model::iter(&view.crumbs)
            .map(|s| s.to_string())
            .collect();
        assert_eq!(crumbs, [r"C:\", "Users", "tony"]);
        assert_eq!(view.tip_title, r"C:\Users\tony · 140.0 GB");
    }
}
