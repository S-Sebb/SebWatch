//! KDE Plasma: one SebWatch at a time, a second start raising the first one's window, and the
//! customizable global shortcut (#182) via `org.kde.kglobalaccel`, taking `Win+Esc` over from
//! System Monitor and giving it back when unbound or changed.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use slint::ComponentHandle;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use zbus::blocking::fdo::DBusProxy;
use zbus::blocking::{Connection, Proxy};
use zbus::fdo::RequestNameFlags;

use crate::platform::shortcut::{self, Keys};
use crate::{MainWindow, Shortcut, settings};

/// Owned while SebWatch runs, so a second start finds it.
const NAME: &str = "io.github.S_Sebb.SebWatch";
/// Meta+Esc as Qt's key code: Qt::META | Qt::Key_Escape.
const META_ESC: i32 = 0x1000_0000 | 0x0100_0000;
/// KGlobalAccel's `setShortcut` flags: mark the action present (active), and store the keys given
/// rather than the ones saved before.
const SET_PRESENT: u32 = 2;
const NO_AUTOLOADING: u32 = 4;
/// KGlobalAccel's action ids: component, action, and their names shown in System Settings.
const SYSTEM_MONITOR: &[&str] = &[
    "org.kde.plasma-systemmonitor.desktop",
    "_launch",
    "System Monitor",
    "System Monitor",
];
const SEBWATCH: &[&str] = &["sebwatch.desktop", "_launch", "SebWatch", "SebWatch"];
/// Marks the launcher entry `--bind-win-esc` / menu binding writes for an AppImage, so unbinding
/// removes only that one.
const APPIMAGE_MARK: &str = "X-SebWatch-AppImage=true";
/// Shown in the menu's Shortcut section on non-KDE desktops.
const KDE_REQUIRED: &str = "Global shortcuts require KDE Plasma.";

/// The connection that owns `NAME`, kept open until the app exits.
static OWNER: OnceLock<Connection> = OnceLock::new();

/// SebWatch's active shortcut temporarily released while the menu records a new chord, so
/// re-recording the same chord (such as `Win+Esc`) reaches the window instead of KWin.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Suspended {
    raw: Vec<i32>,
}

impl Suspended {
    fn had_meta_esc(&self) -> bool {
        self.raw.contains(&META_ESC)
    }
}

thread_local! {
    /// Session bus connection used on the UI thread for KGlobalAccel calls.
    static BUS: RefCell<Option<Connection>> = const { RefCell::new(None) };
    /// Active shortcut suspended while recording a new one.
    static SUSPENDED: RefCell<Option<Suspended>> = const { RefCell::new(None) };
}

/// Minimal `org.kde.KGlobalAccel` surface, factored behind a trait so conflict, toggle, and
/// startup sync logic can be tested without a live KWin daemon.
trait Accel {
    fn shortcut(&self, action: &[&str]) -> zbus::Result<Vec<i32>>;
    fn action(&self, key: i32) -> zbus::Result<Vec<String>>;
    fn do_register(&self, action: &[&str]) -> zbus::Result<()>;
    fn set_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<Vec<i32>>;
    fn set_foreign_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<()>;
    fn unregister(&self, component: &str, action: &str) -> zbus::Result<bool>;
}

struct KGlobalAccel<'a>(Proxy<'a>);

impl Accel for KGlobalAccel<'_> {
    fn shortcut(&self, action: &[&str]) -> zbus::Result<Vec<i32>> {
        self.0.call("shortcut", &(action,))
    }

    fn action(&self, key: i32) -> zbus::Result<Vec<String>> {
        self.0.call("action", &(key,))
    }

    fn do_register(&self, action: &[&str]) -> zbus::Result<()> {
        self.0.call("doRegister", &(action,))
    }

    fn set_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<Vec<i32>> {
        self.0
            .call("setShortcut", &(action, keys, SET_PRESENT | NO_AUTOLOADING))
    }

    fn set_foreign_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<()> {
        self.0.call("setForeignShortcut", &(action, keys))
    }

    fn unregister(&self, component: &str, action: &str) -> zbus::Result<bool> {
        self.0.call("unregister", &(component, action))
    }
}

/// Whether this is the only SebWatch running. If another one runs, its window is raised and this
/// returns false. Without a session bus every start runs on its own.
pub fn first_instance() -> bool {
    let claim = || -> zbus::Result<bool> {
        let connection = Connection::session()?;
        match connection.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into()) {
            Err(zbus::Error::NameTaken) => {
                if let Err(error) = raise(&connection) {
                    eprintln!("sebwatch: already running, but cannot raise its window: {error}");
                }
                Ok(false)
            }
            Err(error) => Err(error),
            Ok(_) => {
                let _ = OWNER.set(connection);
                Ok(true)
            }
        }
    };
    claim().unwrap_or_else(|error| {
        eprintln!("sebwatch: no session bus, not checking for another SebWatch: {error}");
        true
    })
}

/// Fills the menu's Shortcut section and syncs with KDE `KGlobalAccel` when Plasma is running.
pub fn serve(window: &MainWindow) {
    let global = window.global::<Shortcut>();
    let Some(connection) = connect_kglobalaccel() else {
        global.set_shown(true);
        global.set_unavailable(KDE_REQUIRED.into());
        return;
    };
    BUS.set(Some(connection));
    setup_shortcut(window);

    // Recording ends when SebWatch loses focus (Alt+Tab, click elsewhere, another app's hotkey),
    // restoring any suspended shortcut immediately.
    let weak = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        if matches!(event, WindowEvent::Focused(false))
            && let Some(window) = weak.upgrade()
        {
            let global = window.global::<Shortcut>();
            if global.get_recording() {
                global.set_recording(false);
                record(&window, false);
            }
        }
        EventResult::Propagate
    });
}

/// Gives up being the running SebWatch, so the one an update starts doesn't find this one.
pub fn release() {
    if let Some(connection) = OWNER.get() {
        let _ = connection.release_name(NAME);
    }
}

/// Raises the running SebWatch's window with a KWin script: Wayland lets no app raise another's
/// window, and KWin's script API activates it past focus-stealing prevention.
fn raise(connection: &Connection) -> zbus::Result<()> {
    let script = std::env::temp_dir().join("sebwatch-raise.js");
    std::fs::write(
        &script,
        "for (const w of workspace.windowList()) {\n\
         \x20   if (w.resourceClass === \"sebwatch\") {\n\
         \x20       w.minimized = false;\n\
         \x20       workspace.activeWindow = w;\n\
         \x20   }\n\
         }\n",
    )
    .map_err(|error| zbus::Error::Failure(error.to_string()))?;
    let scripting = Proxy::new(
        connection,
        "org.kde.KWin",
        "/Scripting",
        "org.kde.kwin.Scripting",
    )?;
    let plugin = "sebwatch-raise";
    // A copy left loaded by an earlier raise would make loading fail.
    let _: bool = scripting.call("unloadScript", &(plugin,))?;
    let id: i32 = scripting.call("loadScript", &(script.to_string_lossy().as_ref(), plugin))?;
    let path = format!("/Scripting/Script{id}");
    let run = Proxy::new(
        connection,
        "org.kde.KWin",
        path.as_str(),
        "org.kde.kwin.Script",
    )
    .and_then(|script| script.call::<_, _, ()>("run", &()));
    let _: bool = scripting.call("unloadScript", &(plugin,))?;
    let _ = std::fs::remove_file(script);
    run
}

fn global_accel(connection: &Connection) -> zbus::Result<KGlobalAccel<'_>> {
    Proxy::new(
        connection,
        "org.kde.kglobalaccel",
        "/kglobalaccel",
        "org.kde.KGlobalAccel",
    )
    .map(KGlobalAccel)
}

/// Connects to the session bus only when `org.kde.kglobalaccel` already owns a bus name, so
/// non-KDE desktops are never asked to D-Bus-activate it.
fn connect_kglobalaccel() -> Option<Connection> {
    let connection = Connection::session().ok()?;
    let dbus = DBusProxy::new(&connection).ok()?;
    let name = "org.kde.kglobalaccel".try_into().ok()?;
    dbus.name_has_owner(name).ok()?.then_some(connection)
}

fn with_accel<T>(f: impl FnOnce(&KGlobalAccel<'_>) -> zbus::Result<T>) -> zbus::Result<T> {
    BUS.with_borrow(|bus| {
        if let Some(connection) = bus.as_ref() {
            let accel = global_accel(connection)?;
            f(&accel)
        } else {
            let connection = Connection::session()?;
            let accel = global_accel(&connection)?;
            f(&accel)
        }
    })
}

fn is_action(holders: &[String], expected: &[&str]) -> bool {
    holders.first().map(String::as_str) == Some(expected[0])
        && holders.get(1).map(String::as_str) == Some(expected[1])
}

/// Returns the conflicting app's display name if `keys` is owned by an unrelated action in
/// `KGlobalAccel`. Taking `Win+Esc` from KDE System Monitor is allowed; taking any other shortcut
/// from System Monitor or any shortcut from another app reports a conflict.
fn holder_conflict(accel: &impl Accel, keys: Keys) -> zbus::Result<Option<String>> {
    let holders = accel.action(keys.to_qt())?;
    if holders.is_empty() || is_action(&holders, SEBWATCH) {
        return Ok(None);
    }
    if keys == shortcut::DEFAULT && is_action(&holders, SYSTEM_MONITOR) {
        return Ok(None);
    }
    let name = holders
        .get(2)
        .filter(|s| !s.is_empty())
        .or_else(|| holders.first().filter(|s| !s.is_empty()))
        .map_or_else(|| "another app".to_string(), Clone::clone);
    Ok(Some(name))
}

#[derive(Debug, PartialEq, Eq)]
enum BindOutcome {
    Bound,
    Conflict(String),
}

fn restore_system_monitor(accel: &impl Accel) -> zbus::Result<()> {
    let holders = accel.action(META_ESC)?;
    if holders.is_empty() {
        let mut keys = accel.shortcut(SYSTEM_MONITOR)?;
        if !keys.contains(&META_ESC) {
            keys.push(META_ESC);
            accel.set_foreign_shortcut(SYSTEM_MONITOR, &keys)?;
        }
    }
    Ok(())
}

/// Binds `new` to SebWatch in `KGlobalAccel`, checking for conflicts first. Takes `Win+Esc` from
/// System Monitor when binding `Win+Esc`, and restores `Win+Esc` to System Monitor when switching
/// away from it.
fn bind_keys(accel: &impl Accel, new: Keys, had_meta_esc: bool) -> zbus::Result<BindOutcome> {
    if let Some(holder) = holder_conflict(accel, new)? {
        return Ok(BindOutcome::Conflict(holder));
    }
    let old = accel.shortcut(SEBWATCH)?;
    let had_meta_esc = had_meta_esc || old.contains(&META_ESC);
    let mut took_from_system_monitor = false;
    if new == shortcut::DEFAULT {
        let mut sm = accel.shortcut(SYSTEM_MONITOR)?;
        if sm.contains(&META_ESC) {
            sm.retain(|&key| key != META_ESC);
            accel.set_foreign_shortcut(SYSTEM_MONITOR, &sm)?;
            took_from_system_monitor = true;
        }
    }
    let code = new.to_qt();
    accel.do_register(SEBWATCH)?;
    // Set as present, the way an app sets its own shortcut: a foreign one stays inactive, not
    // grabbed, until KGlobalAccel reloads the entry at the next login.
    let assigned = accel.set_shortcut(SEBWATCH, &[code])?;
    if !assigned.contains(&code) {
        if took_from_system_monitor {
            let _ = restore_system_monitor(accel);
        }
        let holder = holder_conflict(accel, new)?.unwrap_or_else(|| "another app".into());
        return Ok(BindOutcome::Conflict(holder));
    }
    if had_meta_esc && new != shortcut::DEFAULT {
        restore_system_monitor(accel)?;
    }
    Ok(BindOutcome::Bound)
}

/// Unregisters SebWatch's shortcut from `KGlobalAccel`, restoring `Win+Esc` to System Monitor if
/// SebWatch held it (or `always_restore_meta_esc` is set) and nothing else holds it now.
fn unbind_keys(accel: &impl Accel, always_restore_meta_esc: bool) -> zbus::Result<()> {
    let old = accel.shortcut(SEBWATCH)?;
    let had_meta_esc = always_restore_meta_esc || old.contains(&META_ESC);
    accel.set_foreign_shortcut(SEBWATCH, &[])?;
    let _ = accel.unregister(SEBWATCH[0], SEBWATCH[1])?;
    if had_meta_esc {
        restore_system_monitor(accel)?;
    }
    Ok(())
}

/// Temporarily releases SebWatch's active shortcut during recording without restoring System
/// Monitor yet, so re-recording the same chord reaches the menu.
fn suspend_for_recording(accel: &impl Accel) -> zbus::Result<Option<Suspended>> {
    let raw = accel.shortcut(SEBWATCH)?;
    if raw.is_empty() {
        return Ok(None);
    }
    accel.set_foreign_shortcut(SEBWATCH, &[])?;
    let _ = accel.unregister(SEBWATCH[0], SEBWATCH[1])?;
    Ok(Some(Suspended { raw }))
}

/// Restores a shortcut suspended by `suspend_for_recording`.
fn resume_suspended(accel: &impl Accel, suspended: &Suspended) -> zbus::Result<()> {
    if suspended.raw.is_empty() {
        return Ok(());
    }
    accel.do_register(SEBWATCH)?;
    let _ = accel.set_shortcut(SEBWATCH, &suspended.raw)?;
    Ok(())
}

fn taken(keys: Keys, holder: &str) -> String {
    format!("{} is taken by {holder}.", keys.name())
}

/// Tries `saved` if set, otherwise `DEFAULT` then `FALLBACK`.
fn pick_and_bind(accel: &impl Accel, saved: Option<Keys>) -> zbus::Result<(Keys, Option<String>)> {
    let candidates: &[Keys] = match saved {
        Some(ref k) => std::slice::from_ref(k),
        None => &[shortcut::DEFAULT, shortcut::FALLBACK],
    };
    let mut last = (shortcut::DEFAULT, None);
    for &keys in candidates {
        match bind_keys(accel, keys, false)? {
            BindOutcome::Bound => return Ok((keys, None)),
            BindOutcome::Conflict(holder) => last = (keys, Some(holder)),
        }
    }
    Ok(last)
}

#[derive(Debug, PartialEq, Eq)]
struct SyncResult {
    keys_label: String,
    on: bool,
    error: String,
    save_keys: Option<Keys>,
    save_on: Option<bool>,
}

/// Syncs SebWatch's Shortcut UI state with KDE `KGlobalAccel` and saved settings at startup.
/// Respects whatever shortcut is already configured in KDE System Settings when present; when
/// KDE has no shortcut for SebWatch, stays off if `use-shortcut=off` was saved, otherwise binds
/// the saved shortcut (or default/fallback).
fn startup_sync(
    accel: &impl Accel,
    saved_keys: Option<Keys>,
    saved_on: Option<bool>,
) -> zbus::Result<SyncResult> {
    let kde_raw = accel.shortcut(SEBWATCH)?;
    if !kde_raw.is_empty() {
        if let Some(kde_keys) = kde_raw.iter().copied().find_map(Keys::from_qt) {
            return Ok(SyncResult {
                keys_label: kde_keys.name(),
                on: true,
                error: String::new(),
                save_keys: (saved_keys != Some(kde_keys)).then_some(kde_keys),
                save_on: (saved_on == Some(false)).then_some(true),
            });
        }
        return Ok(SyncResult {
            keys_label: "Custom".into(),
            on: true,
            error: String::new(),
            save_keys: None,
            save_on: (saved_on == Some(false)).then_some(true),
        });
    }
    if saved_on == Some(false) {
        return Ok(SyncResult {
            keys_label: saved_keys.unwrap_or(shortcut::DEFAULT).name(),
            on: false,
            error: String::new(),
            save_keys: None,
            save_on: None,
        });
    }
    let (keys, conflict) = pick_and_bind(accel, saved_keys)?;
    Ok(SyncResult {
        keys_label: keys.name(),
        on: true,
        error: conflict.map_or_else(String::new, |holder| taken(keys, &holder)),
        save_keys: None,
        save_on: None,
    })
}

fn ensure_appimage_launcher() {
    if let Some((appimage, appdir)) = own_appimage()
        && let Err(error) = add_appimage_launcher(&appimage, &appdir)
    {
        eprintln!("sebwatch: cannot write AppImage launcher: {error}");
    }
}

fn saved() -> Option<Keys> {
    settings::shortcut().as_deref().and_then(Keys::parse)
}

fn record(window: &MainWindow, on: bool) {
    let global = window.global::<Shortcut>();
    if on {
        if !global.get_on() {
            return;
        }
        if SUSPENDED.with_borrow(Option::is_some) {
            return;
        }
        match with_accel(|accel| suspend_for_recording(accel)) {
            Ok(suspended) => SUSPENDED.set(suspended),
            Err(error) => {
                eprintln!("sebwatch: cannot suspend shortcut while recording: {error}");
            }
        }
    } else if let Some(suspended) = SUSPENDED.take()
        && let Err(error) = with_accel(|accel| resume_suspended(accel, &suspended))
    {
        eprintln!("sebwatch: cannot restore shortcut after recording: {error}");
    }
}

fn take(window: &MainWindow, new: Keys) {
    let global = window.global::<Shortcut>();
    if !global.get_recording() {
        return;
    }
    global.set_recording(false);
    let suspended = SUSPENDED.take();
    if global.get_on() {
        ensure_appimage_launcher();
        let had_meta_esc = suspended.as_ref().is_some_and(Suspended::had_meta_esc);
        match with_accel(|accel| bind_keys(accel, new, had_meta_esc)) {
            Ok(BindOutcome::Bound) => {}
            Ok(BindOutcome::Conflict(holder)) => {
                if let Some(suspended) = suspended
                    && let Err(error) = with_accel(|accel| resume_suspended(accel, &suspended))
                {
                    eprintln!("sebwatch: cannot restore previous shortcut: {error}");
                }
                global.set_error(taken(new, &holder).into());
                return;
            }
            Err(error) => {
                eprintln!("sebwatch: cannot change the shortcut: {error}");
                if let Some(suspended) = suspended {
                    let _ = with_accel(|accel| resume_suspended(accel, &suspended));
                }
                global.set_error("Could not update the shortcut.".into());
                return;
            }
        }
        settings::save_shortcut_on(true);
    }
    global.set_error("".into());
    global.set_keys(new.name().into());
    settings::save_shortcut(&new.name());
}

fn turn_on(global: &Shortcut) {
    ensure_appimage_launcher();
    match with_accel(|accel| pick_and_bind(accel, saved())) {
        Ok((keys, conflict)) => {
            global.set_keys(keys.name().into());
            global.set_error(
                conflict
                    .map_or_else(String::new, |holder| taken(keys, &holder))
                    .into(),
            );
        }
        Err(error) => {
            eprintln!("sebwatch: cannot enable the shortcut: {error}");
            global.set_error("Could not update the shortcut.".into());
        }
    }
}

fn setup_shortcut(window: &MainWindow) {
    let global = window.global::<Shortcut>();
    let saved_keys = saved();
    let saved_on = settings::shortcut_on_saved();
    if saved_on != Some(false) {
        ensure_appimage_launcher();
    }
    match with_accel(|accel| startup_sync(accel, saved_keys, saved_on)) {
        Ok(sync) => {
            global.set_keys(sync.keys_label.into());
            global.set_on(sync.on);
            global.set_error(sync.error.into());
            global.set_unavailable("".into());
            global.set_shown(true);
            if let Some(keys) = sync.save_keys {
                settings::save_shortcut(&keys.name());
            }
            if let Some(on) = sync.save_on {
                settings::save_shortcut_on(on);
            }
        }
        Err(error) => {
            eprintln!("sebwatch: cannot read KDE global shortcuts: {error}");
            global.set_shown(true);
            global.set_unavailable(KDE_REQUIRED.into());
            return;
        }
    }

    let weak = window.as_weak();
    global.on_record(move |on| {
        if let Some(window) = weak.upgrade() {
            record(&window, on);
        }
    });
    let weak = window.as_weak();
    global.on_pressed(move |text, ctrl, alt, shift, win| {
        if let (Some(window), Some(new)) =
            (weak.upgrade(), Keys::pressed(&text, ctrl, alt, shift, win))
        {
            take(&window, new);
        }
    });
    let weak = window.as_weak();
    global.on_switched(move |on| {
        let Some(window) = weak.upgrade() else { return };
        let global = window.global::<Shortcut>();
        global.set_recording(false);
        let suspended = SUSPENDED.take();
        if on {
            turn_on(&global);
        } else {
            let had_meta_esc = suspended.as_ref().is_some_and(Suspended::had_meta_esc);
            if let Err(error) = with_accel(|accel| unbind_keys(accel, had_meta_esc)) {
                eprintln!("sebwatch: cannot disable the shortcut: {error}");
                global.set_error("Could not update the shortcut.".into());
            } else {
                global.set_error("".into());
            }
        }
        settings::save_shortcut_on(on);
    });
}

/// Gives Win+Esc to SebWatch and takes it from System Monitor, which stays in the app menu.
pub fn bind_win_esc() -> zbus::Result<()> {
    if let Some((appimage, appdir)) = own_appimage() {
        add_appimage_launcher(&appimage, &appdir)
            .map_err(|error| zbus::Error::Failure(error.to_string()))?;
    }
    let connection = Connection::session()?;
    let accel = global_accel(&connection)?;
    let mut keys = accel.shortcut(SYSTEM_MONITOR)?;
    keys.retain(|&key| key != META_ESC);
    accel.set_foreign_shortcut(SYSTEM_MONITOR, &keys)?;
    accel.do_register(SEBWATCH)?;
    // Set as present, the way an app sets its own shortcut: a foreign one stays inactive, not
    // grabbed, until KGlobalAccel reloads the entry at the next login.
    let _ = accel.set_shortcut(SEBWATCH, &[META_ESC])?;
    Ok(())
}

/// Takes Win+Esc from SebWatch and gives it back to System Monitor, unless something else has
/// taken it since.
pub fn unbind_win_esc() -> zbus::Result<()> {
    let connection = Connection::session()?;
    let accel = global_accel(&connection)?;
    unbind_keys(&accel, true)?;
    remove_appimage_launcher().map_err(|error| zbus::Error::Failure(error.to_string()))
}

/// The user's launcher entry and icon, where an AppImage's go.
fn user_files() -> (PathBuf, PathBuf) {
    let data = std::env::var_os("XDG_DATA_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"),
        PathBuf::from,
    );
    (
        data.join("applications/sebwatch.desktop"),
        data.join("icons/hicolor/256x256/apps/sebwatch.png"),
    )
}

/// The AppImage this binary runs from and where it is mounted. Both variables are inherited by
/// whatever an AppImage starts, so they count only when this binary is inside that mount.
fn own_appimage() -> Option<(String, PathBuf)> {
    let appimage = std::env::var("APPIMAGE").ok()?;
    let appdir = PathBuf::from(std::env::var_os("APPDIR")?);
    std::env::current_exe()
        .ok()?
        .starts_with(&appdir)
        .then_some((appimage, appdir))
}

/// A launcher entry for the AppImage at `appimage`, with its icon, so the shortcut has an entry
/// to start: an AppImage installs none.
fn add_appimage_launcher(appimage: &str, appdir: &Path) -> std::io::Result<()> {
    let (launcher, icon) = user_files();
    std::fs::create_dir_all(icon.parent().expect("a folder"))?;
    std::fs::copy(
        appdir.join("usr/share/icons/hicolor/256x256/apps/sebwatch.png"),
        icon,
    )?;
    std::fs::create_dir_all(launcher.parent().expect("a folder"))?;
    let entry = include_str!("../../../../../packaging/sebwatch.desktop").replace(
        "Exec=sebwatch",
        &format!("Exec=\"{appimage}\"\n{APPIMAGE_MARK}"),
    );
    std::fs::write(launcher, entry)
}

/// Removes the launcher entry and icon `add_appimage_launcher` wrote, if it wrote them.
fn remove_appimage_launcher() -> std::io::Result<()> {
    let (launcher, icon) = user_files();
    match std::fs::read_to_string(&launcher) {
        Ok(entry) if entry.contains(APPIMAGE_MARK) => {
            let _ = std::fs::remove_file(icon);
            std::fs::remove_file(launcher)
        }
        _ => Ok(()),
    }
}

/// Opens `url` in the user's browser.
pub fn open_url(url: &str) {
    if let Err(error) = std::process::Command::new("xdg-open").arg(url).spawn() {
        eprintln!("sebwatch: can't open {url}: {error}");
    }
}

/// A start that failed: stderr, already written, says it.
pub fn fatal(_error: &str) {}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    type ActionKey = (String, String);
    type ActionEntry = (Vec<String>, Vec<i32>);

    #[derive(Default)]
    struct FakeAccel {
        actions: RefCell<BTreeMap<ActionKey, ActionEntry>>,
    }

    impl FakeAccel {
        fn with_system_monitor() -> Self {
            let fake = Self::default();
            fake.set_entry(SYSTEM_MONITOR, vec![META_ESC]);
            fake
        }

        fn set_entry(&self, action: &[&str], keys: Vec<i32>) {
            let id = (action[0].to_string(), action[1].to_string());
            let full = action.iter().map(|s| (*s).to_string()).collect();
            self.actions.borrow_mut().insert(id, (full, keys));
        }

        fn keys_of(&self, action: &[&str]) -> Vec<i32> {
            let id = (action[0].to_string(), action[1].to_string());
            self.actions
                .borrow()
                .get(&id)
                .map(|(_, keys)| keys.clone())
                .unwrap_or_default()
        }
    }

    impl Accel for FakeAccel {
        fn shortcut(&self, action: &[&str]) -> zbus::Result<Vec<i32>> {
            Ok(self.keys_of(action))
        }

        fn action(&self, key: i32) -> zbus::Result<Vec<String>> {
            for (full, keys) in self.actions.borrow().values() {
                if keys.contains(&key) {
                    return Ok(full.clone());
                }
            }
            Ok(Vec::new())
        }

        fn do_register(&self, action: &[&str]) -> zbus::Result<()> {
            let id = (action[0].to_string(), action[1].to_string());
            let full = action.iter().map(|s| (*s).to_string()).collect();
            self.actions
                .borrow_mut()
                .entry(id)
                .or_insert((full, vec![]));
            Ok(())
        }

        fn set_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<Vec<i32>> {
            let id = (action[0].to_string(), action[1].to_string());
            let full = action.iter().map(|s| (*s).to_string()).collect();
            let mut map = self.actions.borrow_mut();
            let mut accepted = Vec::new();
            for &k in keys {
                let held_elsewhere = map
                    .iter()
                    .any(|(other_id, (_, other_keys))| other_id != &id && other_keys.contains(&k));
                if !held_elsewhere {
                    accepted.push(k);
                }
            }
            map.insert(id, (full, accepted.clone()));
            Ok(accepted)
        }

        fn set_foreign_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<()> {
            let id = (action[0].to_string(), action[1].to_string());
            let full = action.iter().map(|s| (*s).to_string()).collect();
            self.actions.borrow_mut().insert(id, (full, keys.to_vec()));
            Ok(())
        }

        fn unregister(&self, component: &str, action: &str) -> zbus::Result<bool> {
            Ok(self
                .actions
                .borrow_mut()
                .remove(&(component.to_string(), action.to_string()))
                .is_some())
        }
    }

    #[test]
    fn switching_away_from_win_esc_restores_system_monitor_and_switching_back_takes_it() {
        let accel = FakeAccel::with_system_monitor();
        let ctrl_alt_m = Keys::parse("Ctrl+Alt+M").unwrap();

        // Take Win+Esc from System Monitor.
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT, false).unwrap(),
            BindOutcome::Bound
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());

        // Switch to Ctrl+Alt+M: System Monitor gets Win+Esc back.
        assert_eq!(
            bind_keys(&accel, ctrl_alt_m, false).unwrap(),
            BindOutcome::Bound
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![ctrl_alt_m.to_qt()]);
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // Switch back to Win+Esc: taken from System Monitor again.
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT, false).unwrap(),
            BindOutcome::Bound
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());
    }

    #[test]
    fn conflict_reports_holder_and_keeps_previous_shortcut_intact() {
        let accel = FakeAccel::with_system_monitor();
        let konsole = &["org.kde.konsole.desktop", "_launch", "Konsole", "Konsole"];
        let ctrl_alt_t = Keys::parse("Ctrl+Alt+T").unwrap();
        let ctrl_alt_s = Keys::parse("Ctrl+Alt+S").unwrap();
        accel.set_entry(konsole, vec![ctrl_alt_t.to_qt()]);

        // Bind Win+Esc to SebWatch first.
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT, false).unwrap(),
            BindOutcome::Bound
        );

        // Trying to take Konsole's chord fails cleanly without changing SebWatch or System Monitor.
        assert_eq!(
            bind_keys(&accel, ctrl_alt_t, false).unwrap(),
            BindOutcome::Conflict("Konsole".into())
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());

        // Even if System Monitor holds a non-default chord, SebWatch does not steal it.
        accel.set_entry(SYSTEM_MONITOR, vec![ctrl_alt_s.to_qt()]);
        assert_eq!(
            bind_keys(&accel, ctrl_alt_s, false).unwrap(),
            BindOutcome::Conflict("System Monitor".into())
        );
    }

    #[test]
    fn toggle_off_restores_system_monitor_only_when_sebwatch_held_win_esc() {
        let accel = FakeAccel::with_system_monitor();
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT, false).unwrap(),
            BindOutcome::Bound
        );
        unbind_keys(&accel, false).unwrap();
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // If user cleared System Monitor and bound SebWatch to Ctrl+Alt+M, toggling off does not
        // re-add Win+Esc to System Monitor.
        let accel = FakeAccel::default();
        let ctrl_alt_m = Keys::parse("Ctrl+Alt+M").unwrap();
        assert_eq!(
            bind_keys(&accel, ctrl_alt_m, false).unwrap(),
            BindOutcome::Bound
        );
        unbind_keys(&accel, false).unwrap();
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());
    }

    #[test]
    fn suspend_and_resume_preserves_shortcut_and_allows_rerecording_win_esc() {
        let accel = FakeAccel::with_system_monitor();
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT, false).unwrap(),
            BindOutcome::Bound
        );

        // Suspending clears SebWatch without handing Win+Esc back to System Monitor yet.
        let suspended = suspend_for_recording(&accel).unwrap().unwrap();
        assert!(suspended.had_meta_esc());
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());

        // Cancelling restores SebWatch's Win+Esc.
        resume_suspended(&accel, &suspended).unwrap();
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());

        // Suspending then binding a new chord restores System Monitor's Win+Esc.
        let suspended = suspend_for_recording(&accel).unwrap().unwrap();
        let ctrl_alt_m = Keys::parse("Ctrl+Alt+M").unwrap();
        assert_eq!(
            bind_keys(&accel, ctrl_alt_m, suspended.had_meta_esc()).unwrap(),
            BindOutcome::Bound
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![ctrl_alt_m.to_qt()]);
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);
    }

    #[test]
    fn startup_sync_respects_kde_system_settings_and_saved_preferences() {
        // 1. KDE already has a custom shortcut configured in System Settings.
        let accel = FakeAccel::with_system_monitor();
        let kde_custom = Keys::parse("Alt+F1").unwrap();
        accel.set_entry(SEBWATCH, vec![kde_custom.to_qt()]);
        let sync = startup_sync(&accel, Some(shortcut::DEFAULT), Some(false)).unwrap();
        assert_eq!(
            sync,
            SyncResult {
                keys_label: "Alt+F1".into(),
                on: true,
                error: String::new(),
                save_keys: Some(kde_custom),
                save_on: Some(true),
            }
        );

        // 2. KDE has nothing, user saved use-shortcut=off: stays off, nothing registered.
        let accel = FakeAccel::with_system_monitor();
        let ctrl_alt_m = Keys::parse("Ctrl+Alt+M").unwrap();
        let sync = startup_sync(&accel, Some(ctrl_alt_m), Some(false)).unwrap();
        assert_eq!(
            sync,
            SyncResult {
                keys_label: "Ctrl+Alt+M".into(),
                on: false,
                error: String::new(),
                save_keys: None,
                save_on: None,
            }
        );
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // 3. Fresh install (nothing in KDE or settings): takes Win+Esc from System Monitor.
        let accel = FakeAccel::with_system_monitor();
        let sync = startup_sync(&accel, None, None).unwrap();
        assert_eq!(sync.keys_label, "Win+Esc");
        assert!(sync.on);
        assert!(sync.error.is_empty());
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());

        // 4. Fresh start where another app owns Win+Esc: falls back to Ctrl+Alt+Esc.
        let accel = FakeAccel::default();
        accel.set_entry(&["kwin", "Custom", "KWin", "Custom"], vec![META_ESC]);
        let sync = startup_sync(&accel, None, None).unwrap();
        assert_eq!(sync.keys_label, "Ctrl+Alt+Esc");
        assert!(sync.on);
        assert!(sync.error.is_empty());
        assert_eq!(accel.keys_of(SEBWATCH), vec![shortcut::FALLBACK.to_qt()]);

        // 5. Saved shortcut conflicts with Konsole: kept shown with error, nothing overwritten.
        let accel = FakeAccel::with_system_monitor();
        let konsole = &["org.kde.konsole.desktop", "_launch", "Konsole", "Konsole"];
        let ctrl_alt_t = Keys::parse("Ctrl+Alt+T").unwrap();
        accel.set_entry(konsole, vec![ctrl_alt_t.to_qt()]);
        let sync = startup_sync(&accel, Some(ctrl_alt_t), Some(true)).unwrap();
        assert_eq!(sync.keys_label, "Ctrl+Alt+T");
        assert!(sync.on);
        assert_eq!(sync.error, "Ctrl+Alt+T is taken by Konsole.");
        assert!(accel.keys_of(SEBWATCH).is_empty());

        // 6. Unrecognized exotic KDE keycode stays untouched and displays "Custom".
        let accel = FakeAccel::default();
        accel.set_entry(SEBWATCH, vec![0x0100_0055]);
        let sync = startup_sync(&accel, None, None).unwrap();
        assert_eq!(sync.keys_label, "Custom");
        assert!(sync.on);
        assert!(sync.error.is_empty());
        assert_eq!(accel.keys_of(SEBWATCH), vec![0x0100_0055]);
    }
}
