//! The menu's Version section (#97): checks at launch and once a day while the automatic check is
//! on, shows how a check or an update went, loads the patch notes and restarts after an update.
//! The network work runs on its own threads; the window hears back on the UI thread.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, StyledText, VecModel, Weak};

use crate::i18n;
use crate::update::{self, After, Failure, Install, Release, Step};
use crate::{MainWindow, NoteLine, UpdateState, Updates, settings};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What runs in the background: one check and one install at most, and no check's result over
/// an install. Kept apart from what the menu shows, which a check would overwrite.
#[derive(Debug, Default)]
struct Work {
    /// A check runs, until its worker returns.
    checking: Option<Checking>,
    installing: bool,
    /// The window was closed while installing: quit once the install ends.
    closing: bool,
}

#[derive(Debug, Default)]
struct Checking {
    /// Someone asked for it, so its result shows even if it failed.
    asked: bool,
    /// An install started meanwhile: its result would cover the install's.
    stale: bool,
}

impl Work {
    /// Whether to start a check: none runs and nothing installs. One that runs takes `asked`.
    fn start_check(&mut self, asked: bool) -> bool {
        if self.installing {
            return false;
        }
        match &mut self.checking {
            Some(checking) => {
                checking.asked |= asked;
                false
            }
            None => {
                self.checking = Some(Checking {
                    asked,
                    stale: false,
                });
                true
            }
        }
    }

    /// The check ended: whether someone asked for it, or None when its result mustn't show.
    fn check_done(&mut self) -> Option<bool> {
        let checking = self.checking.take()?;
        (!checking.stale && !self.installing).then_some(checking.asked)
    }

    /// Whether to start an install: none runs yet. A check running goes stale.
    fn start_install(&mut self) -> bool {
        if std::mem::replace(&mut self.installing, true) {
            return false;
        }
        if let Some(checking) = &mut self.checking {
            checking.stale = true;
        }
        true
    }

    /// The window closes: whether it can quit now, or waits for the install.
    fn close(&mut self) -> bool {
        self.closing = true;
        !self.installing
    }
}

#[derive(Clone, Debug, Default)]
enum NotesStatus {
    #[default]
    None,
    Loading,
    Empty,
    Failed(update::Error),
}

#[derive(Clone, Debug, Default)]
enum DetailKind {
    #[default]
    None,
    Password,
    Installing,
    Error(update::Error),
}

#[derive(Default)]
struct State {
    /// GitHub's API, a missing folder in tests.
    api: String,
    install: Option<Install>,
    /// The newer release out, from the last check.
    latest: Option<Release>,
    /// The running version's notes are loaded or loading.
    running_notes: bool,
    notes_status: NotesStatus,
    detail_kind: DetailKind,
    work: Work,
    daily: Option<slint::Timer>,
    /// What to run once the window has closed, after an update.
    after: Option<After>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn running() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The patch notes, block by block, for the dialog.
pub fn lines(markdown: &str) -> ModelRc<NoteLine> {
    let styled = |text: &str| {
        StyledText::from_markdown(text).unwrap_or_else(|_| StyledText::from_plain_text(text))
    };
    let lines: Vec<NoteLine> = update::notes(markdown)
        .into_iter()
        .map(|note| match note {
            update::Note::Heading(text) => NoteLine {
                heading: true,
                item: false,
                text: styled(&format!("**{text}**")),
            },
            update::Note::Item(text) => NoteLine {
                heading: false,
                item: true,
                text: styled(&text),
            },
            update::Note::Paragraph(text) => NoteLine {
                heading: false,
                item: false,
                text: styled(&text),
            },
        })
        .collect();
    Rc::new(VecModel::from(lines)).into()
}

/// Shows the state, with the words beside the version and below it.
fn show(window: &MainWindow, state: UpdateState, status: &str, detail: DetailKind) {
    let detail_text = format_detail(&detail);
    STATE.with_borrow_mut(|s| s.detail_kind = detail);
    let updates = window.global::<Updates>();
    updates.set_state(state);
    updates.set_status(status.into());
    updates.set_detail(detail_text.into());
    updates.set_progress(-1.0);
}

fn format_detail(detail: &DetailKind) -> String {
    match detail {
        DetailKind::None => String::new(),
        DetailKind::Password => {
            i18n::pick("Waiting for your password…", "正在等待输入密码…").into()
        }
        DetailKind::Installing => i18n::pick("Installing…", "正在安装…").into(),
        DetailKind::Error(err) => err.message(),
    }
}

fn format_notes_status(status: &NotesStatus) -> String {
    match status {
        NotesStatus::None => String::new(),
        NotesStatus::Loading => i18n::pick("Loading…", "正在加载…").into(),
        NotesStatus::Empty => {
            i18n::pick("No notes for this release.", "此版本暂无更新日志。").into()
        }
        NotesStatus::Failed(why) => i18n::notes_load_failed(&why.message()),
    }
}

/// Re-renders Version section status strings after a live language change.
pub fn refresh_language(window: &MainWindow) {
    let updates = window.global::<Updates>();
    let latest = updates.get_latest().to_string();
    match updates.get_state() {
        UpdateState::Idle => {}
        UpdateState::Checking => {
            updates.set_status(i18n::pick("Checking…", "正在检查…").into());
        }
        UpdateState::Current => {
            updates.set_status(i18n::pick("Up to date", "已是最新").into());
        }
        UpdateState::Available => {
            updates.set_status(i18n::version_available(&latest).into());
        }
        UpdateState::Updating => {}
        UpdateState::Failed => {
            updates.set_status(i18n::pick("Update failed", "更新失败").into());
        }
        UpdateState::CheckFailed => {
            updates.set_status(i18n::pick("Check failed", "检查失败").into());
        }
    }
    let (detail, notes) = STATE.with_borrow(|s| {
        (
            format_detail(&s.detail_kind),
            format_notes_status(&s.notes_status),
        )
    });
    if !detail.is_empty() {
        updates.set_detail(detail.into());
    }
    if !notes.is_empty() {
        updates.set_running_notes_status(notes.into());
    }
}

fn available(window: &MainWindow, version: &str) {
    show(
        window,
        UpdateState::Available,
        &i18n::version_available(version),
        DetailKind::None,
    );
}

/// Runs `work` on a thread of its own, then `done` with its result on the UI thread. Tests have
/// no event loop: both run at once there.
fn background<T: Send + 'static>(
    weak: Weak<MainWindow>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&MainWindow, T) + Send + 'static,
) {
    if cfg!(test) {
        if let Some(window) = weak.upgrade() {
            done(&window, work());
        }
        return;
    }
    std::thread::spawn(move || {
        let result = work();
        let _ = weak.upgrade_in_event_loop(move |window| done(&window, result));
    });
}

fn api() -> String {
    STATE.with_borrow(|s| s.api.clone())
}

/// The automatic check, at start and once a day: shows only an update, so a check without
/// network doesn't flag the menu.
fn check_quietly(weak: Weak<MainWindow>) {
    check(weak, false);
}

/// Asks GitHub for the latest release. `asked` (Check for updates) shows how it went.
fn check(weak: Weak<MainWindow>, asked: bool) {
    let Some(window) = weak.upgrade() else { return };
    let start = STATE.with_borrow_mut(|s| s.work.start_check(asked));
    if asked && STATE.with_borrow(|s| !s.work.installing) {
        show(
            &window,
            UpdateState::Checking,
            i18n::pick("Checking…", "正在检查…"),
            DetailKind::None,
        );
    }
    if !start {
        return;
    }
    let api = api();
    background(
        weak,
        move || update::latest(&api),
        |window, found| {
            let Some(asked) = STATE.with_borrow_mut(|s| s.work.check_done()) else {
                return;
            };
            let updates = window.global::<Updates>();
            match found {
                Ok(release) if update::newer(&release.version, running()) => {
                    updates.set_latest(release.version.as_str().into());
                    updates.set_new_notes(lines(&release.notes));
                    available(window, &release.version);
                    STATE.with_borrow_mut(|s| s.latest = Some(release));
                }
                Ok(_) => {
                    updates.set_latest(SharedString::new());
                    show(
                        window,
                        UpdateState::Current,
                        i18n::pick("Up to date", "已是最新"),
                        DetailKind::None,
                    );
                    STATE.with_borrow_mut(|s| s.latest = None);
                }
                Err(why) if asked => show(
                    window,
                    UpdateState::CheckFailed,
                    i18n::pick("Check failed", "检查失败"),
                    DetailKind::Error(why),
                ),
                Err(why) => eprintln!("sebwatch: the update check failed: {why}"),
            }
        },
    );
}

/// Installs the latest release, then closes the window for the restart.
fn start_update(weak: Weak<MainWindow>) {
    let Some(window) = weak.upgrade() else { return };
    let Some((release, install)) = STATE.with_borrow_mut(|s| {
        let found = (s.latest.clone()?, s.install.clone()?);
        s.work.start_install().then_some(found)
    }) else {
        return;
    };
    let version = release.version.clone();
    show(&window, UpdateState::Updating, "", DetailKind::None);
    std::thread::spawn(move || {
        let progress = {
            let weak = weak.clone();
            move |step: Step| {
                let _ = weak.upgrade_in_event_loop(move |window| {
                    let updates = window.global::<Updates>();
                    match step {
                        Step::Downloading(done) => {
                            updates.set_status(format!("{:.0}%", done * 100.0).into());
                            updates.set_progress(done);
                        }
                        Step::Password => {
                            show(&window, UpdateState::Updating, "", DetailKind::Password)
                        }
                        Step::Installing => {
                            show(&window, UpdateState::Updating, "", DetailKind::Installing)
                        }
                    }
                });
            }
        };
        let done = update::install(&release, &install, update::PKEXEC, &progress);
        let _ = weak.upgrade_in_event_loop(move |window| {
            let closing = STATE.with_borrow_mut(|s| {
                s.work.installing = false;
                s.work.closing
            });
            match done {
                // Closed meanwhile: discard any unlaunched Windows Setup staging; an already-
                // replaced Linux package runs on the next start.
                Ok(after) if closing => {
                    after.discard();
                    let _ = slint::quit_event_loop();
                }
                Err(_) if closing => {
                    let _ = slint::quit_event_loop();
                }
                Ok(after) => {
                    STATE.with_borrow_mut(|s| s.after = Some(after));
                    crate::save_size(&window);
                    let _ = window.hide();
                    let _ = slint::quit_event_loop();
                }
                Err(Failure::Cancelled) => available(&window, &version),
                Err(Failure::Failed(why)) => show(
                    &window,
                    UpdateState::Failed,
                    i18n::pick("Update failed", "更新失败"),
                    DetailKind::Error(why),
                ),
            }
        });
    });
}

/// Loads the running version's notes the first time they are shown.
fn load_running_notes(weak: Weak<MainWindow>) {
    if STATE.with_borrow_mut(|s| std::mem::replace(&mut s.running_notes, true)) {
        return;
    }
    STATE.with_borrow_mut(|s| s.notes_status = NotesStatus::Loading);
    if let Some(window) = weak.upgrade() {
        window
            .global::<Updates>()
            .set_running_notes_status(format_notes_status(&NotesStatus::Loading).into());
    }
    let api = api();
    background(
        weak,
        move || update::tagged(&api, running()),
        |window, release| {
            let updates = window.global::<Updates>();
            match release {
                Ok(release) => {
                    // Shown only when the release has no notes.
                    STATE.with_borrow_mut(|s| s.notes_status = NotesStatus::Empty);
                    updates
                        .set_running_notes_status(format_notes_status(&NotesStatus::Empty).into());
                    updates.set_running_notes(lines(&release.notes));
                }
                Err(why) => {
                    let status = NotesStatus::Failed(why);
                    updates.set_running_notes_status(format_notes_status(&status).into());
                    // Tried again the next time they are opened.
                    STATE.with_borrow_mut(|s| {
                        s.running_notes = false;
                        s.notes_status = status;
                    });
                }
            }
        },
    );
}

/// The Version section for an install of `kind`, asking `api`: its callbacks, and with `auto`
/// the check at launch and the daily one.
pub fn setup(window: &MainWindow, kind: Install, api: &str, auto: bool) {
    let updates = window.global::<Updates>();
    updates.set_running(running().into());
    updates.set_from_source(kind == Install::Source);
    updates.set_auto_check(auto);
    STATE.with_borrow_mut(|s| {
        s.install = Some(kind);
        s.api = api.into();
    });

    let weak = window.as_weak();
    updates.on_check(move || check(weak.clone(), true));
    let weak = window.as_weak();
    updates.on_update(move || start_update(weak.clone()));
    updates.on_release_page(|| crate::platform::shell::open_url(update::RELEASE_PAGE));
    let weak = window.as_weak();
    updates.on_notes_opened(move || load_running_notes(weak.clone()));
    let weak = window.as_weak();
    updates.on_auto_check_changed(move |on| {
        settings::save_update_check(on);
        if on {
            check(weak.clone(), true);
        }
    });

    let daily = slint::Timer::default();
    let weak = window.as_weak();
    daily.start(slint::TimerMode::Repeated, DAY, move || {
        if weak
            .upgrade()
            .is_some_and(|w| w.global::<Updates>().get_auto_check())
        {
            check_quietly(weak.clone());
        }
    });
    STATE.with_borrow_mut(|s| s.daily = Some(daily));
    if auto {
        check_quietly(window.as_weak());
    }
}

/// The window is closing: whether the app can quit now, or once the install running ends.
pub fn close() -> bool {
    STATE.with_borrow_mut(|s| s.work.close())
}

/// What to do after the window closed, when it closed for an update.
pub fn after() -> Option<After> {
    STATE.with_borrow_mut(|s| s.after.take())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_runs_one_install_and_no_check_over_it() {
        let mut work = Work::default();
        assert!(work.start_check(false));
        assert!(work.start_install());
        // A second click on Update while installing, and a check, start nothing.
        assert!(!work.start_install());
        assert!(!work.start_check(true));
        // The automatic check that ran before doesn't overwrite Updating.
        assert_eq!(work.check_done(), None);
        // Closing waits for the install.
        assert!(!work.close());
        work.installing = false;
        assert!(work.close());
    }

    /// An install failing before a check that ran returns keeps its failure on show, and the
    /// check's slot stays taken until its worker returns.
    #[test]
    fn a_check_running_when_an_install_starts_goes_stale() {
        let mut work = Work::default();
        assert!(work.start_check(true));
        assert!(work.start_install());
        work.installing = false;
        assert!(!work.start_check(true));
        assert_eq!(work.check_done(), None);
        assert!(work.start_check(false));
    }

    /// A failed check: shown after Check for updates, not after the automatic one at start.
    #[test]
    fn only_a_check_someone_asked_for_shows_its_failure() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        let updates = ui.global::<Updates>();
        let nowhere = format!("file:///nonexistent/sebwatch-{}", std::process::id());
        setup(&ui, Install::Source, &nowhere, true);
        assert_eq!(updates.get_state(), UpdateState::Idle);
        assert_eq!(updates.get_status(), "");
        updates.invoke_check();
        assert_eq!(updates.get_state(), UpdateState::CheckFailed);
        assert_eq!(updates.get_status(), "Check failed");
        assert!(updates.get_detail().starts_with("Can't reach GitHub"));
        // Switching languages live re-renders both status and structured error detail.
        i18n::apply_resolved(&ui, crate::LanguageChoice::ZhCn, i18n::Language::ZhCn);
        refresh_language(&ui);
        assert_eq!(updates.get_status(), "检查失败");
        assert!(updates.get_detail().starts_with("无法连接 GitHub"));
        i18n::apply_resolved(&ui, crate::LanguageChoice::English, i18n::Language::En);
        refresh_language(&ui);
        assert_eq!(updates.get_status(), "Check failed");
        assert!(updates.get_detail().starts_with("Can't reach GitHub"));
    }

    #[test]
    fn work_shows_a_check_someone_asked_for_while_one_ran() {
        let mut work = Work::default();
        assert!(work.start_check(false));
        assert!(!work.start_check(true));
        assert_eq!(work.check_done(), Some(true));
        assert!(work.start_check(false));
        assert_eq!(work.check_done(), Some(false));
    }
}
