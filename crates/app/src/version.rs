//! The menu's Version section (#97): checks at launch and once a day while the automatic check is
//! on, shows how a check or an update went, loads the patch notes and restarts after an update.
//! The network work runs on its own threads; the window hears back on the UI thread.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, StyledText, VecModel, Weak};

use crate::update::{self, Failure, Install, Release, Step};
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

#[derive(Default)]
struct State {
    /// GitHub's API, a missing folder in tests.
    api: String,
    install: Option<Install>,
    /// The newer release out, from the last check.
    latest: Option<Release>,
    /// The running version's notes are loaded or loading.
    running_notes: bool,
    work: Work,
    daily: Option<slint::Timer>,
    /// The program to start once the window has closed, after an update.
    restart: Option<PathBuf>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn running() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// An item's bold lead and the rest: SebChat's font has no regular face to set the lead off
/// from, so the dialog shows it on its own line there.
fn lead(text: &str) -> (&str, &str) {
    text.strip_prefix("**")
        .and_then(|t| t.split_once("**"))
        .map_or(("", text), |(lead, rest)| (lead.trim(), rest.trim()))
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
                lead: text.into(),
                ..Default::default()
            },
            update::Note::Item(text) => NoteLine {
                item: true,
                lead: lead(&text).0.into(),
                rest: styled(lead(&text).1),
                text: styled(&text),
                ..Default::default()
            },
            update::Note::Paragraph(text) => NoteLine {
                text: styled(&text),
                rest: styled(&text),
                ..Default::default()
            },
        })
        .collect();
    Rc::new(VecModel::from(lines)).into()
}

/// Shows the state, with the words beside the version and below it.
fn show(window: &MainWindow, state: UpdateState, status: &str, detail: &str) {
    let updates = window.global::<Updates>();
    updates.set_state(state);
    updates.set_status(status.into());
    updates.set_detail(detail.into());
    updates.set_progress(-1.0);
}

fn available(window: &MainWindow, version: &str) {
    show(
        window,
        UpdateState::Available,
        &format!("{version} is out"),
        "",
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
        show(&window, UpdateState::Checking, "Checking…", "");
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
                    show(window, UpdateState::Current, "Up to date", "");
                    STATE.with_borrow_mut(|s| s.latest = None);
                }
                Err(why) if asked => show(window, UpdateState::CheckFailed, "Check failed", &why),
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
    show(&window, UpdateState::Updating, "", "");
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
                        Step::Password => show(
                            &window,
                            UpdateState::Updating,
                            "",
                            "Waiting for your password…",
                        ),
                        Step::Installing => show(&window, UpdateState::Updating, "", "Installing…"),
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
                // Closed meanwhile: the next start runs the new version.
                _ if closing => {
                    let _ = slint::quit_event_loop();
                }
                Ok(()) => {
                    STATE.with_borrow_mut(|s| s.restart = install.program());
                    crate::save_size(&window);
                    let _ = window.hide();
                    let _ = slint::quit_event_loop();
                }
                Err(Failure::Cancelled) => available(&window, &version),
                Err(Failure::Failed(why)) => {
                    show(&window, UpdateState::Failed, "Update failed", &why)
                }
            }
        });
    });
}

/// Loads the running version's notes the first time they are shown.
fn load_running_notes(weak: Weak<MainWindow>) {
    if STATE.with_borrow_mut(|s| std::mem::replace(&mut s.running_notes, true)) {
        return;
    }
    if let Some(window) = weak.upgrade() {
        window
            .global::<Updates>()
            .set_running_notes_status("Loading…".into());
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
                    updates.set_running_notes_status("No notes for this release.".into());
                    updates.set_running_notes(lines(&release.notes));
                }
                Err(why) => {
                    updates.set_running_notes_status(
                        format!("Can't load the patch notes. {why}").into(),
                    );
                    // Tried again the next time they are opened.
                    STATE.with_borrow_mut(|s| s.running_notes = false);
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
    updates.on_release_page(update::open_release_page);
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

/// The program to start after the window closed, when it closed for an update.
pub fn restart() -> Option<PathBuf> {
    STATE.with_borrow_mut(|s| s.restart.take())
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

    #[test]
    fn lead_splits_off_the_bold_sentence() {
        assert_eq!(
            lead("**See your RAM.** The parts add up."),
            ("See your RAM.", "The parts add up.")
        );
        assert_eq!(lead("Remembers its size."), ("", "Remembers its size."));
    }
}
