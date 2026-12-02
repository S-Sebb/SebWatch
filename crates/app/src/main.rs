// A window app on Windows: no console window beside it. Its messages still reach a redirected
// stderr.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod art;
mod clock;
mod disk;
mod ending;
mod frame;
mod history;
mod i18n;
mod icons;
mod live;
mod model;
mod net_helper;
mod platform;
#[cfg(test)]
mod sample;
// Drawn with Linux's fonts, and End and Kill on a fake /proc.
#[cfg(all(test, target_os = "linux"))]
mod screenshots;
mod settings;
mod setup;
mod update;
mod version;

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

use sebwatch_core::host::{Host, Native};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};

slint::include_modules!();

/// How often the window reads, while it is shown.
const REFRESH: Duration = Duration::from_secs(2);

/// How long End waits before it offers Kill.
const END_GRACE: Duration = Duration::from_secs(5);

thread_local! {
    /// The window's view. It lives on the UI thread; readings come from the reader thread.
    static VIEW: RefCell<model::View> = RefCell::default();
    /// The Disk page: the drives, their scans and where it is zoomed in.
    static DISK: RefCell<disk::Disk> = RefCell::default();
    /// Shows a running scan's progress.
    static SCAN_TICKS: slint::Timer = slint::Timer::default();
    static ENDING: RefCell<Ending> = RefCell::new(Ending {
        system: ending::System::new(),
        last: None,
        strip: None,
        watch: slint::Timer::default(),
    });
}

/// End and Kill: the system they act on and the last one done, watched until its row goes.
struct Ending {
    system: ending::System,
    last: Option<Ended>,
    strip: Option<StripState>,
    watch: slint::Timer,
}

enum StripState {
    StillRunning,
    Failed {
        kill: bool,
        name: String,
        why: ending::EndError,
    },
}

impl StripState {
    fn text(&self) -> String {
        match self {
            StripState::StillRunning => i18n::still_running_after_end(END_GRACE.as_secs()),
            StripState::Failed { kill, name, why } => i18n::end_failed(*kill, name, &why.message()),
        }
    }
}

struct Ended {
    key: model::RowId,
    plan: ending::Plan,
    at: Instant,
    killed: bool,
}

/// End and Kill for the selected row, and End's news while it stays selected.
fn offer(window: &MainWindow, selected: Option<model::Selected>) {
    let plan = ENDING.with_borrow(|e| selected.as_ref().map(|s| e.system.plan(&s.endable)));
    let (key, name, full) = selected.as_ref().map_or((String::new(), "", ""), |s| {
        (s.key.text(), &*s.name, &*s.full)
    });
    window.set_end_name(name.into());
    window.set_end_full(full.into());
    window.set_can_end(matches!(plan, Some(Ok(_))));
    window.set_end_asks(matches!(plan, Some(Ok(ref p)) if p.desktop));
    window.set_kill_refused(match plan {
        Some(Ok(ref p)) => p.kill_refused().unwrap_or_default().into(),
        _ => "".into(),
    });
    window.set_nothing(match plan {
        Some(Err(why)) => why.message().into(),
        _ => "".into(),
    });
    // The news is about one row: it goes when the selection moves on.
    if window.get_strip_key() != key.as_str() {
        window.set_strip("".into());
        ENDING.with_borrow_mut(|e| e.strip = None);
    }
}

/// Ends or kills the selected row, then watches it go.
fn end(window: &MainWindow, kill: bool) {
    let Some(selected) = VIEW.with_borrow(|view| view.selected()) else {
        return;
    };
    let done = ENDING.with_borrow(|e| {
        let plan = e.system.plan(&selected.endable)?;
        match kill {
            true => e.system.kill(&plan),
            false => e.system.end(&plan),
        }
        .map(|()| plan)
    });
    window.set_strip_key(selected.key.text().into());
    match done {
        Ok(plan) => {
            window.set_strip("".into());
            ENDING.with_borrow_mut(|e| e.strip = None);
            VIEW.with_borrow_mut(|view| {
                view.note(&selected.key, model::Note::Ending);
                show(window, view.render());
            });
            let weak = window.as_weak();
            ENDING.with_borrow_mut(|e| {
                e.last = Some(Ended {
                    key: selected.key,
                    plan,
                    at: Instant::now(),
                    killed: kill,
                });
                e.watch.start(
                    slint::TimerMode::Repeated,
                    Duration::from_millis(250),
                    move || {
                        if let Some(window) = weak.upgrade() {
                            watch(&window);
                        }
                    },
                );
            });
        }
        Err(why) => {
            let strip = StripState::Failed {
                kill,
                name: selected.name,
                why,
            };
            window.set_strip(strip.text().into());
            window.set_strip_error(true);
            ENDING.with_borrow_mut(|e| e.strip = Some(strip));
        }
    }
}

/// The last End or Kill: gone, or still running after `END_GRACE`, when it offers Kill.
fn watch(window: &MainWindow) {
    let news = ENDING.with_borrow_mut(|e| {
        let last = e.last.as_ref()?;
        if !e.system.alive(&last.plan) {
            e.watch.stop();
            return e.last.take().map(|l| (l.key, model::Note::Ended));
        }
        (!last.killed && last.at.elapsed() >= END_GRACE).then(|| {
            e.watch.stop();
            (last.key.clone(), model::Note::Running)
        })
    });
    let Some((key, note)) = news else {
        return;
    };
    let gone = note == model::Note::Ended;
    // Running, the next reading drops the row; paused, it stays greyed until Resume.
    if !gone || window.get_paused() {
        VIEW.with_borrow_mut(|view| view.note(&key, note));
    }
    if window.get_strip_key() == key.text().as_str() {
        let strip = (!gone).then_some(StripState::StillRunning);
        window.set_strip(
            strip
                .as_ref()
                .map_or(String::new(), StripState::text)
                .into(),
        );
        window.set_strip_error(false);
        ENDING.with_borrow_mut(|e| e.strip = strip);
    }
    VIEW.with_borrow_mut(|view| show(window, view.render()));
}

/// The last row whose top is at or above `y`, rows `row_height` high plus `about_extra` with a
/// details line, as the table lays them out (`Table.row-y`). Uses the window's cached
/// `taller_before` model when present so smooth scrolling neither clones `Row` structs nor
/// registers per-row model trackers; falls back to tracked reads if the model was populated outside
/// `show`.
fn row_at(
    rows: &ModelRc<Row>,
    taller: &ModelRc<i32>,
    y: f32,
    row_height: f32,
    about_extra: f32,
) -> i32 {
    if y <= 0.0 {
        return 0;
    }
    let count = rows.row_count();
    if count == 0 {
        return 0;
    }
    if taller.row_count() == count {
        if taller.row_data(count - 1) == Some(0) {
            return ((y / row_height).floor() as usize).min(count - 1) as i32;
        }
        let (mut low, mut high) = (0, count);
        while low < high {
            let mid = (low + high) / 2;
            let top = mid as f32 * row_height + taller.row_data(mid).unwrap() as f32 * about_extra;
            if top <= y {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        return low.saturating_sub(1) as i32;
    }
    let top = |i: usize| {
        let row = rows.row_data_tracked(i).unwrap();
        i as f32 * row_height + row.taller_before as f32 * about_extra
    };
    rows.model_tracker().track_row_count_changes();
    // The first row whose top is below `y`, by halving: the tops only grow.
    let (mut low, mut high) = (0, count);
    while low < high {
        let mid = (low + high) / 2;
        if top(mid) <= y {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low.saturating_sub(1) as i32
}

/// Resizes `slots` in place to `0..count` and returns the same model: an integer `for` loop in
/// Slint allocates a fresh `Rc` whenever its count binding is dirtied (such as when `rows.length`
/// changes on a refresh), which makes the repeater drop and recreate every `RowView` and break
/// screen-reader identities. Backs the single `Table` repeater (not shared with another repeater).
fn row_slots(slots: &Rc<VecModel<i32>>, count: i32) -> ModelRc<i32> {
    let want = count.max(0) as usize;
    while slots.row_count() > want {
        slots.remove(slots.row_count() - 1);
    }
    while slots.row_count() < want {
        slots.push(slots.row_count() as i32);
    }
    ModelRc::from(slots.clone())
}

fn show(window: &MainWindow, shown: model::Shown) {
    window.set_memory(rebar(window.get_memory(), shown.memory));
    window.set_swap(rebar(window.get_swap(), shown.swap));
    window.set_swap_info(shown.swap_info);
    window.set_has_vram(shown.vram.is_some());
    window.set_vram(rebar(window.get_vram(), shown.vram.unwrap_or_default()));
    window.set_has_igpu(shown.igpu_memory.is_some());
    window.set_igpu_memory(rebar(
        window.get_igpu_memory(),
        shown.igpu_memory.unwrap_or_default(),
    ));
    window.global::<Columns>().set_igpu(shown.igpu.into());
    window.global::<Columns>().set_net(shown.net.is_some());
    let columns = window.global::<Columns>();
    columns.set_swap_and_cache(shown.capabilities.app_swap_and_cache);
    columns.set_cpu(shown.capabilities.app_cpu);
    columns.set_disk(shown.capabilities.app_disk);
    columns.set_apps_open(shown.capabilities.processes);
    net_helper::show(window, shown.net.as_deref());
    if let Some(new) = refill(&window.get_tiles(), shown.tiles) {
        window.set_tiles(new);
    }
    let taller: Vec<i32> = shown.rows.iter().map(|r| r.taller_before).collect();
    let cur_taller = window.get_row_taller();
    let layout_changed = match cur_taller.as_any().downcast_ref::<VecModel<i32>>() {
        Some(model)
            if model.row_count() == taller.len() && model.iter().eq(taller.iter().copied()) =>
        {
            false
        }
        Some(model) => {
            model.set_vec(taller);
            true
        }
        None => {
            window.set_row_taller(ModelRc::from(Rc::new(VecModel::from(taller))));
            true
        }
    };
    if let Some(new) = refill(&window.get_rows(), shown.rows) {
        window.set_rows(new);
    }
    if layout_changed {
        window.set_rows_layout_rev(window.get_rows_layout_rev().wrapping_add(1));
    }
    window.set_sort_column(shown.sort.column as i32);
    window.set_sort_ascending(shown.sort.ascending);
    window.set_filtered(shown.filtered.into());
    window.set_current(shown.focus);
    window.set_warning(shown.warning.into());
    window.set_unsplit(shown.unsplit);
    offer(window, shown.selected);
}

/// Puts `items` into `model` in place, changing only the items that differ, so the window keeps
/// the items it made for them and a screen reader keeps its place (a new model rebuilds them all
/// on every refresh). A new model when `model` is the window's initial empty one.
fn refill<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, items: Vec<T>) -> Option<ModelRc<T>> {
    let Some(model) = model.as_any().downcast_ref::<VecModel<T>>() else {
        return Some(ModelRc::from(Rc::new(VecModel::from(items))));
    };
    for _ in items.len()..model.row_count() {
        model.remove(model.row_count() - 1);
    }
    let kept = model.row_count();
    for (i, item) in items.iter().take(kept).enumerate() {
        if model.row_data(i).as_ref() != Some(item) {
            model.set_row_data(i, item.clone());
        }
    }
    model.extend(items.into_iter().skip(kept));
    None
}

/// Draws the icons again when the window's scale factor changed.
fn rescale(window: &MainWindow) {
    VIEW.with_borrow_mut(|view| {
        if view.scale_icons(window.window().scale_factor()) {
            show(window, view.render());
        }
    });
}

/// `new` with `old`'s segments model refilled, so a hovered segment keeps its ring and tooltip
/// across refreshes (#86).
fn rebar(old: Bar, mut new: Bar) -> Bar {
    let segments = std::mem::take(&mut new.segments).iter().collect();
    new.segments = refill(&old.segments, segments).unwrap_or(old.segments);
    new
}

/// Shows a new reading.
fn present(window: &MainWindow, snapshot: model::Snapshot) {
    VIEW.with_borrow_mut(|view| {
        view.scale_icons(window.window().scale_factor());
        show(window, view.update(snapshot))
    });
}

/// Art, the first reading, clicks and keys in the table, sorting, searching, pausing, End and
/// Kill on `system`: everything but the desktop and the reader thread. `toggled` gets the
/// expanded apps' keys whenever an app is expanded or folded, `sorted` the new order after a
/// click on a column's header, `paused` whether the window is now paused.
fn setup(
    window: &MainWindow,
    first: model::Snapshot,
    sort: model::Sort,
    system: ending::System,
    toggled: impl Fn(HashSet<String>) + 'static,
    sorted: impl Fn(model::Sort) + 'static,
    paused: impl Fn(bool) + 'static,
) {
    let art = window.global::<Art>();
    art.set_cloth(art::cloth());
    art.set_hatch(art::hatch());
    VIEW.set(model::View::default());
    window.set_row_taller(ModelRc::from(Rc::new(VecModel::<i32>::default())));
    ENDING.with_borrow_mut(|e| {
        e.system = system;
        e.last = None;
        e.strip = None;
        e.watch.stop();
    });
    VIEW.with_borrow_mut(|view| view.sort = sort);
    present(window, first);
    let weak = window.as_weak();
    window.on_sort_clicked(move |column| {
        let sort = VIEW.with_borrow_mut(|view| {
            view.sort = view.sort.click(model::Column::ALL[column as usize]);
            show(&weak.unwrap(), view.render());
            view.sort
        });
        sorted(sort);
    });
    let weak = window.as_weak();
    window.on_searched(move |text| {
        VIEW.with_borrow_mut(|view| {
            view.search = text.into();
            show(&weak.unwrap(), view.render());
        });
    });
    // Applies a click or key to the view and shows the result.
    let act = {
        let weak = window.as_weak();
        move |act: &dyn Fn(&mut model::View) -> bool| {
            let expanded = VIEW.with_borrow_mut(|view| {
                let changed = act(view);
                show(&weak.unwrap(), view.render());
                changed.then(|| view.expanded().clone())
            });
            if let Some(expanded) = expanded {
                toggled(expanded);
            }
        }
    };
    let act = Rc::new(act);
    window.on_pick({
        let act = act.clone();
        move |index| act(&|view| view.pick(index as usize))
    });
    window.on_expand({
        let act = act.clone();
        move |index| act(&|view| view.expand(index as usize))
    });
    window.on_row_at({
        let weak = window.as_weak();
        move |y, row_height, about_extra, _layout_rev| {
            let window = weak.unwrap();
            row_at(
                &window.get_rows(),
                &window.get_row_taller(),
                y,
                row_height,
                about_extra,
            )
        }
    });
    let slots = Rc::new(VecModel::<i32>::default());
    window.on_row_slots(move |count| row_slots(&slots, count));
    window.on_bar_picked({
        let act = act.clone();
        let weak = window.as_weak();
        move |key| {
            act(&|view| view.reveal(&key));
            let (search, row) = VIEW.with_borrow(|view| (view.search.clone(), view.revealed(&key)));
            weak.unwrap().set_search(search.into());
            row
        }
    });
    window.on_deselect({
        let act = act.clone();
        move || act(&|view| view.deselect())
    });
    window.on_key(move |key| act(&|view| view.press(key)));
    let weak = window.as_weak();
    window.on_end(move || end(&weak.unwrap(), false));
    let weak = window.as_weak();
    window.on_kill(move || end(&weak.unwrap(), true));
    let weak = window.as_weak();
    window.on_pause_clicked(move || {
        let window = weak.unwrap();
        let now = !window.get_paused();
        window.set_paused(now);
        window.set_paused_at(VIEW.with_borrow(|view| view.shown_at().into()));
        paused(now);
    });
}

/// A page or drive the user chose, to remember.
pub enum Chosen {
    Page(i32),
    Drive(PathBuf),
}

/// The Disk page as it is now. Its lists change in place: a new list would make new rows, and a
/// hovered row would lose its tooltip at every refresh.
fn show_disk(window: &MainWindow) {
    let mut new = DISK.with_borrow_mut(|d| d.render(SystemTime::now()));
    let old = window.get_disk();
    fn keep<T: Clone + PartialEq + 'static>(old: ModelRc<T>, new: &mut ModelRc<T>) {
        let items = new.iter().collect();
        *new = refill(&old, items).unwrap_or(old);
    }
    keep(old.drives, &mut new.drives);
    keep(old.arcs, &mut new.arcs);
    keep(old.crumbs, &mut new.crumbs);
    keep(old.rows, &mut new.rows);
    window.set_disk(new);
}

/// Scans the chosen drive off the UI thread if `ask` calls for it, showing its progress until it
/// ends.
fn scan(window: &MainWindow, ask: disk::Ask) {
    match DISK.with_borrow_mut(|d| d.start(ask, SystemTime::now())) {
        Some(scan) => launch(window, scan),
        None => show_disk(window),
    }
}

/// Runs a scan; when it ends, the next one waiting. A scan that ended, failed or cancelled,
/// isn't tried again until asked.
fn launch(window: &MainWindow, job: disk::Job) {
    let (path_of_failed, id) = (job.path.clone(), job.id);
    let weak = window.as_weak();
    SCAN_TICKS.with(|ticks| {
        ticks.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(250),
            move || {
                if let Some(window) = weak.upgrade() {
                    show_disk(&window);
                }
            },
        )
    });
    let ended = |window: &MainWindow, path, id, ended| {
        SCAN_TICKS.with(|ticks| ticks.stop());
        let next = DISK.with_borrow_mut(|d| {
            d.finished(path, id, ended);
            d.next(SystemTime::now())
        });
        match next {
            Some(scan) => launch(window, scan),
            None => show_disk(window),
        }
    };
    let weak = window.as_weak();
    // A deep folder tree recurses deep.
    let spawned = std::thread::Builder::new()
        .name("disk scan".into())
        .stack_size(64 << 20)
        .spawn({
            let path = job.path.clone();
            move || {
                let result = disk::run(&job);
                let id = job.id;
                let _ = weak.upgrade_in_event_loop(move |window| ended(&window, path, id, result));
            }
        });
    match spawned {
        Ok(_) => show_disk(window),
        Err(error) => ended(
            window,
            path_of_failed,
            id,
            disk::Ended::Failed(disk::ScanError::StartScan(error.to_string())),
        ),
    }
}

/// The bars card's pages: switching them, and the Disk page's drives, scans and zoom. A drive is
/// scanned when the Disk page shows it without a scan or with one a day old, and on Rescan.
/// `chosen` gets the page or drive the user picks; `drives` are the mounted drives, `saved` the
/// one picked last time.
fn setup_pages(
    window: &MainWindow,
    page: i32,
    drives: Vec<sebwatch_core::disk::Mount>,
    saved: Option<PathBuf>,
    chosen: impl Fn(Chosen) + 'static,
) {
    DISK.with_borrow_mut(|d| {
        d.set_drives(drives);
        if let Some(saved) = saved {
            d.choose(&saved);
        }
    });
    let chosen = Rc::new(chosen);
    let open = |window: &MainWindow| {
        if window.get_page() == 2 {
            scan(window, disk::Ask::IfOld);
        }
    };
    window.set_page(page);
    open(window);
    let weak = window.as_weak();
    window.on_page_chosen({
        let chosen = chosen.clone();
        move |page| {
            open(&weak.unwrap());
            chosen(Chosen::Page(page));
        }
    });
    let weak = window.as_weak();
    window.on_drive_chosen(move |i| {
        let window = weak.unwrap();
        let Some(drive) = window.get_disk().drives.row_data(i as usize) else {
            return;
        };
        let path = PathBuf::from(drive.path.as_str());
        DISK.with_borrow_mut(|d| d.choose(&path));
        open(&window);
        chosen(Chosen::Drive(path));
    });
    let weak = window.as_weak();
    window.on_rescan(move || scan(&weak.unwrap(), disk::Ask::Again));
    let weak = window.as_weak();
    window.on_scan_as_admin(move || scan(&weak.unwrap(), disk::Ask::Admin));
    window.on_cancel_scan(|| DISK.with_borrow_mut(|d| d.cancel()));
    // Pointer and clicks: shown again only when they change something.
    let act = {
        let weak = window.as_weak();
        move |act: &dyn Fn(&mut disk::Disk) -> bool| {
            if DISK.with_borrow_mut(act) {
                show_disk(&weak.unwrap());
            }
        }
    };
    let act = Rc::new(act);
    window.on_disk_point({
        let act = act.clone();
        move |x, y| act(&|d| d.point(x, y))
    });
    window.on_disk_leave({
        let act = act.clone();
        move || act(&|d| d.leave())
    });
    window.on_disk_clicked({
        let act = act.clone();
        move || act(&|d| d.click())
    });
    window.on_disk_row({
        let act = act.clone();
        move |i| act(&|d| d.row(i as usize))
    });
    window.on_disk_crumb(move |i| act(&|d| d.crumb(i as usize)));
}

/// The reader thread: reads every 2 s while the window shows (`shown`, see `platform::shown`;
/// `None` reads always), and at once when an app is expanded or folded or the window resumes;
/// nothing while it is paused. Ends with the window.
fn read_loop(
    mut reader: live::Reader,
    toggles: Receiver<HashSet<String>>,
    shown: Option<Arc<AtomicBool>>,
    paused: Arc<AtomicBool>,
    window: Weak<MainWindow>,
) {
    let mut expanded = HashSet::new();
    // On Windows the startup reading defers slow PDH disk and DXGI/PDH GPU initialization off
    // the critical path; run one full reading immediately in the background to populate them.
    let mut immediate = cfg!(windows);
    loop {
        if immediate {
            immediate = false;
            loop {
                match toggles.try_recv() {
                    Ok(now) => expanded = now,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            if paused.load(Ordering::Relaxed) {
                continue;
            }
        } else {
            let event = toggles.recv_timeout(REFRESH);
            if paused.load(Ordering::Relaxed) {
                if let Ok(now) = event {
                    expanded = now;
                }
                continue;
            }
            match event {
                Ok(now) => expanded = now,
                // A minimised or hidden window reads nothing.
                Err(RecvTimeoutError::Timeout) => {
                    if shown.as_deref().is_some_and(|s| !platform::shown::take(s)) {
                        continue;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        match reader.read(REFRESH, &expanded) {
            Ok(snapshot) => {
                let shown = window.upgrade_in_event_loop(move |window| {
                    // Paused while it was read: the window keeps its moment.
                    if window.get_paused() {
                        return;
                    }
                    present(&window, snapshot);
                    // The drives' space, and "scanned N min ago", while the Disk page shows.
                    if window.get_page() == 2 {
                        DISK.with_borrow_mut(|d| d.set_drives(Native::mounts()));
                        show_disk(&window);
                    }
                    // A frame even when nothing changed, so the next reading isn't skipped.
                    window.window().request_redraw();
                });
                if shown.is_err() {
                    return;
                }
            }
            // The last reading stays, with a warning saying it is not updating and why.
            Err(error) => {
                eprintln!("sebwatch: reading failed, showing the last one: {error}");
                let error = error.to_string();
                let shown = window.upgrade_in_event_loop(move |window| {
                    if window.get_paused() {
                        return;
                    }
                    VIEW.with_borrow_mut(|view| show(&window, view.failed(error)));
                });
                if shown.is_err() {
                    return;
                }
            }
        }
    }
}

/// Saves the window's size for the next start, unless maximised or full screen: the visible
/// window, without the room SebChat's shadow takes.
fn save_size(component: &MainWindow) {
    let window = component.window();
    if !window.is_maximized() && !window.is_fullscreen() {
        let size = window.size().to_logical(window.scale_factor());
        let drop = component.global::<WindowFrame>().get_drop();
        settings::save_size((size.width - drop, size.height - drop));
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("sebwatch: {error}");
        platform::shell::fatal(&error.to_string());
        std::process::exit(1);
    }
}

/// Applies a newly selected language across the entire live UI immediately without restarting.
fn apply_language(window: &MainWindow, choice: LanguageChoice) {
    i18n::apply(window, choice);
    ENDING.with_borrow(|e| {
        if let Some(strip) = &e.strip
            && !window.get_strip().is_empty()
        {
            window.set_strip(strip.text().into());
        }
    });
    VIEW.with_borrow_mut(|view| {
        if view.has_snapshot() {
            show(window, view.render());
        }
    });
    show_disk(window);
    version::refresh_language(window);
    net_helper::refresh_language(window);
    platform::shell::refresh_language(window);
}

fn run() -> Result<(), slint::PlatformError> {
    // The root half of Scan as admin, under pkexec.
    if std::env::args().nth(1).as_deref() == Some(disk::SERVE) {
        let drive = PathBuf::from(std::env::args_os().nth(2).unwrap_or_default());
        std::process::exit(i32::from(!disk::serve(
            &drive,
            &mut std::io::stdout().lock(),
        )));
    }
    let shortcut = match std::env::args().nth(1).as_deref() {
        Some("--bind-win-esc") => Some(platform::shell::bind_win_esc()),
        Some("--unbind-win-esc") => Some(platform::shell::unbind_win_esc()),
        _ => None,
    };
    if let Some(done) = shortcut {
        if let Err(error) = done {
            eprintln!("sebwatch: cannot change the Win+Esc shortcut: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some((start, cli_lang)) = setup::parse_args(&args) {
        return setup::run(start, cli_lang);
    }
    if !platform::shell::first_instance() {
        return Ok(());
    }
    update::clean_old();
    // Overlap the initial system reading with `MainWindow::new()` and shell setup so startup
    // isn't serialized behind both.
    let initial = std::thread::spawn(|| {
        let mut reader = live::Reader::new();
        let first = reader.read_initial(REFRESH, &HashSet::new());
        (reader, first)
    });
    let window = MainWindow::new()?;
    frame::decorate(&window);
    // Apply the saved language before setting up theme, shortcut, version, and readings so all
    // initial strings render in the chosen locale.
    i18n::apply(&window, settings::language());
    // The theme first: SebChat's shadow adds to the window's size.
    let theme = window.global::<Theme>();
    theme.set_choice(settings::theme());
    // The size as seen, without the shadow, as 0.2.1 saved it: saved on closing, unless
    // maximised or full screen.
    if let Some((width, height)) = settings::size() {
        let drop = window.global::<WindowFrame>().get_drop();
        window
            .window()
            .set_size(slint::LogicalSize::new(width + drop, height + drop));
    }
    let weak = window.as_weak();
    window.window().on_close_requested(move || {
        if let Some(window) = weak.upgrade() {
            save_size(&window);
            // Whether from the system or SebWatch's own close button: no shortcut is recorded
            // while the window is gone (an install can keep it running).
            let shortcut = window.global::<Shortcut>();
            if shortcut.get_recording() {
                shortcut.set_recording(false);
                shortcut.invoke_record(false);
            }
        }
        // An install running finishes first, with the window gone.
        if version::close() {
            let _ = slint::quit_event_loop();
        }
        slint::CloseRequestResponse::HideWindow
    });
    window.set_version(env!("CARGO_PKG_VERSION").into());
    // Wayland compositors pick the taskbar icon from the desktop entry whose name matches the app id.
    slint::set_xdg_app_id("sebwatch")?;
    theme.set_windows(cfg!(windows));
    theme.set_desktop_dark(platform::theme::dark());
    let weak = window.as_weak();
    platform::theme::watch(move |dark| {
        let _ = weak
            .upgrade_in_event_loop(move |window| window.global::<Theme>().set_desktop_dark(dark));
    });
    window.on_theme_chosen(settings::save_theme);
    let weak = window.as_weak();
    window.on_language_chosen(move |choice| {
        settings::save_language(choice);
        if let Some(window) = weak.upgrade() {
            apply_language(&window, choice);
        }
    });
    platform::shell::serve(&window);
    version::setup(
        &window,
        update::Install::detect(),
        update::API,
        settings::update_check(),
    );
    net_helper::setup(&window);

    let (reader, first) = initial.join().unwrap_or_else(|_| {
        eprintln!("sebwatch: initial reading panicked");
        platform::shell::fatal("initial reading panicked");
        std::process::exit(1);
    });
    let first = first.unwrap_or_else(|error| {
        eprintln!("sebwatch: cannot read memory use: {error}");
        platform::shell::fatal(&error.to_string());
        std::process::exit(1);
    });
    let (toggled, toggles) = mpsc::channel();
    let paused = Arc::new(AtomicBool::new(false));
    let resumed = toggled.clone();
    setup(
        &window,
        first,
        settings::sort(),
        ending::System::new(),
        move |expanded| {
            let _ = toggled.send(expanded);
        },
        settings::save_sort,
        {
            let paused = paused.clone();
            move |now| {
                paused.store(now, Ordering::Relaxed);
                // Resumed: a reading at once, of the apps expanded now.
                if !now {
                    let _ = resumed.send(VIEW.with_borrow(|view| view.expanded().clone()));
                }
            }
        },
    );

    let drives = Native::mounts();
    DISK.with_borrow_mut(|d| {
        for drive in &drives {
            if let Some(scan) = disk::Scan::load(drive) {
                d.add(drive.path.clone(), scan);
            }
        }
    });
    setup_pages(
        &window,
        settings::page(),
        drives,
        settings::drive(),
        |chosen| match chosen {
            Chosen::Page(page) => settings::save_page(page),
            Chosen::Drive(path) => settings::save_drive(&path),
        },
    );

    let shown = Arc::new(AtomicBool::new(false));
    let watched = platform::shown::watch(&window, shown.clone(), {
        let weak = window.as_weak();
        let mut scale = 0.0;
        move || {
            // Moved to a screen of another scale: icons for it now, even while paused.
            let Some(window) = weak.upgrade() else { return };
            if window.window().scale_factor() != scale {
                scale = window.window().scale_factor();
                let weak = weak.clone();
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(window) = weak.upgrade() {
                        rescale(&window);
                    }
                });
            }
        }
    });
    if let Err(error) = &watched {
        eprintln!("sebwatch: refreshing even while hidden, no frame notifications: {error}");
    }
    let shown = watched.is_ok().then_some(shown);
    let weak = window.as_weak();
    std::thread::spawn(move || read_loop(reader, toggles, shown, paused, weak));

    // Runs on after the window hides, until `quit_event_loop`: closing waits for an install.
    window.show()?;
    slint::run_event_loop_until_quit()?;
    // Closed for an update: release the single-instance lock, then start the new version or hand
    // off to the staged Windows installer.
    if let Some(after) = version::after() {
        platform::shell::release();
        update::finish(after);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use slint::{Model, ModelRc};

    #[test]
    fn refill_keeps_the_model_across_growing_and_shrinking() {
        let model: ModelRc<i32> = super::refill(&ModelRc::default(), vec![1, 2]).unwrap();
        for items in [vec![1, 3, 4, 5], vec![6], vec![]] {
            assert!(super::refill(&model, items.clone()).is_none());
            assert_eq!(model.iter().collect::<Vec<_>>(), items);
        }
    }

    /// A screen reader walking the header row hears Name first, then the figures in their
    /// visual order, and finds Name under the pointer once the figures scroll under it (#82).
    #[test]
    #[cfg_attr(
        not(slint_debug_info),
        ignore = "needs Slint's debug info: debug builds only"
    )]
    fn header_reads_name_first() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::{ComponentHandle, LogicalSize, Model};
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::MainWindow::new().unwrap();
        let cells = |ui: &crate::MainWindow| {
            ElementHandle::find_by_accessible_label(ui, "Columns")
                .find(|e| e.accessible_role() == Some(AccessibleRole::List))
                .unwrap()
                .query_descendants()
                .match_accessible_role(AccessibleRole::ListItem)
                .find_all()
        };

        // Wide enough for every column: the integrated GPU's, absent here, is left out.
        ui.window().set_size(LogicalSize::new(1000.0, 800.0));
        let columns = ui.global::<crate::Columns>();
        let (titles, widths) = (columns.get_titles(), columns.get_widths());
        let expected: Vec<_> = std::iter::once((0, "Name".into()))
            .chain(
                (0..titles.row_count())
                    .filter(|&i| widths.row_data(i).unwrap() > 0.0)
                    .map(|i| (i + 1, titles.row_data(i).unwrap())),
            )
            .collect();
        let read: Vec<_> = cells(&ui)
            .iter()
            .map(|e| {
                (
                    e.accessible_item_index().unwrap(),
                    e.accessible_label().unwrap(),
                )
            })
            .collect();
        assert_eq!(read, expected);

        // Narrow: what a screen reader finds under a point is the last header whose bounds hold
        // it, as AccessKit looks, and only where that header shows.
        ui.window().set_size(LogicalSize::new(600.0, 800.0));
        let hit = |x: f32, y: f32| {
            cells(&ui)
                .iter()
                .rev()
                .find(|e| {
                    let (p, s) = (e.absolute_position(), e.size());
                    (p.x..p.x + s.width).contains(&x) && (p.y..p.y + s.height).contains(&y)
                })
                .map(|e| e.accessible_label().unwrap())
        };
        let list = ElementHandle::find_by_accessible_label(&ui, "Columns")
            .next()
            .unwrap();
        let (top, size) = (list.absolute_position(), list.size());
        let y = top.y + size.height / 2.0;
        // The card's margin right of the table, over the header cut off there.
        assert_eq!(hit(top.x + size.width + 2.0, y), None);

        // Scrolled sideways, just left of the name column's edge, over the cut-off figures.
        let view = ElementHandle::find_by_element_id(&ui, "Table::view")
            .next()
            .unwrap();
        view.scroll(-150.0, 0.0);
        let cells = cells(&ui);
        let name = &cells[0];
        let edge = name.absolute_position().x + name.size().width;
        assert!(cells[1].absolute_position().x < edge, "not scrolled");
        assert_eq!(hit(edge - 30.0, y).as_deref(), Some("Name"));
    }

    #[test]
    fn row_slots_keeps_the_same_model_across_resizes() {
        use std::rc::Rc;

        use slint::{Model, VecModel};

        let slots = Rc::new(VecModel::<i32>::default());
        let a = crate::row_slots(&slots, 4);
        assert_eq!(a.iter().collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        let b = crate::row_slots(&slots, 4);
        assert_eq!(a, b);
        assert_eq!(b.iter().collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        let c = crate::row_slots(&slots, 6);
        assert_eq!(a, c);
        assert_eq!(c.iter().collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
        let d = crate::row_slots(&slots, 2);
        assert_eq!(a, d);
        assert_eq!(d.iter().collect::<Vec<_>>(), vec![0, 1]);
        let e = crate::row_slots(&slots, -3);
        assert_eq!(a, e);
        assert_eq!(e.iter().collect::<Vec<_>>(), Vec::<i32>::new());
    }

    #[test]
    fn row_at_handles_uniform_mixed_and_edge_cases() {
        use std::rc::Rc;

        use slint::{ModelRc, VecModel};

        let make_row = |taller_before: i32| crate::Row {
            taller_before,
            ..Default::default()
        };

        // Empty model.
        let empty: ModelRc<crate::Row> = ModelRc::default();
        let empty_taller: ModelRc<i32> = ModelRc::default();
        assert_eq!(crate::row_at(&empty, &empty_taller, 50.0, 28.0, 16.0), 0);

        // Uniform rows (all taller_before == 0): fast O(1) path.
        let uniform: Vec<_> = (0..10).map(|_| make_row(0)).collect();
        let uniform_taller = ModelRc::from(Rc::new(VecModel::from(vec![0; 10])));
        let uniform_model = ModelRc::from(Rc::new(VecModel::from(uniform)));
        assert_eq!(
            crate::row_at(&uniform_model, &uniform_taller, -5.0, 28.0, 16.0),
            0
        );
        assert_eq!(
            crate::row_at(&uniform_model, &uniform_taller, 0.0, 28.0, 16.0),
            0
        );
        assert_eq!(
            crate::row_at(&uniform_model, &uniform_taller, 27.9, 28.0, 16.0),
            0
        );
        assert_eq!(
            crate::row_at(&uniform_model, &uniform_taller, 28.0, 28.0, 16.0),
            1
        );
        assert_eq!(
            crate::row_at(&uniform_model, &uniform_taller, 9999.0, 28.0, 16.0),
            9
        );

        // Mixed rows: rows 1 and 2 have `about` (height 44px), others 28px.
        // Tops: 0->0, 1->28, 2->72, 3->116, 4->144
        let mixed_vals = vec![0, 0, 1, 2, 2];
        let mixed_taller = ModelRc::from(Rc::new(VecModel::from(mixed_vals.clone())));
        let mixed: Vec<_> = mixed_vals.iter().map(|&t| make_row(t)).collect();
        let mixed_model = ModelRc::from(Rc::new(VecModel::from(mixed)));
        for (y, expected) in [
            (0.0, 0),
            (27.9, 0),
            (28.0, 1),
            (71.9, 1),
            (72.0, 2),
            (115.9, 2),
            (116.0, 3),
            (143.9, 3),
            (144.0, 4),
            (500.0, 4),
        ] {
            // Cached path:
            assert_eq!(
                crate::row_at(&mixed_model, &mixed_taller, y, 28.0, 16.0),
                expected,
                "cached y={y}"
            );
            // Fallback path (mismatched cache length):
            assert_eq!(
                crate::row_at(&mixed_model, &empty_taller, y, 28.0, 16.0),
                expected,
                "fallback y={y}"
            );
        }
    }
}
