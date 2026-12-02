//! KDE Plasma: one SebWatch at a time, a second start raising the first one's window, and the
//! customizable global shortcut (#182) via `org.kde.kglobalaccel`, taking `Win+Esc` over from
//! System Monitor and giving it back when unbound or changed.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};

use slint::ComponentHandle;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use zbus::blocking::fdo::DBusProxy;
use zbus::blocking::{Connection, Proxy};
use zbus::fdo::RequestNameFlags;

use crate::i18n;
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
/// Shown in the menu's Shortcut section on non-KDE desktops vs when KDE's daemon fails to answer.
fn kde_required() -> &'static str {
    i18n::pick(
        "Global shortcuts require KDE Plasma.",
        "全局快捷键需要 KDE Plasma。",
    )
}

fn kde_read_error() -> &'static str {
    i18n::pick("Could not read KDE shortcuts.", "无法读取 KDE 快捷键。")
}

fn update_error() -> &'static str {
    i18n::pick("Could not update the shortcut.", "无法更新快捷键。")
}

fn custom_label() -> &'static str {
    i18n::pick("Custom", "自定义")
}

#[derive(Clone, Debug, Default)]
enum ShortcutUiState {
    #[default]
    None,
    NotKde,
    KdeUnavailable,
    Active {
        custom_keys: bool,
        error: ShortcutError,
    },
}

#[derive(Clone, Debug, Default)]
enum ShortcutError {
    #[default]
    None,
    Taken {
        keys: String,
        holder: String,
    },
    UpdateFailed,
}

/// The connection that owns `NAME`, kept open until the app exits.
static OWNER: OnceLock<Connection> = OnceLock::new();
/// Tracks whether `blockGlobalShortcuts(true)` is currently active so `BlockGuard::drop` and the
/// panic hook can balance it at most once.
static GLOBAL_SHORTCUTS_BLOCKED: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_INSTALLED: Once = Once::new();

fn install_unblock_panic_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if GLOBAL_SHORTCUTS_BLOCKED.swap(false, Ordering::SeqCst)
                && let Ok(connection) = Connection::session()
                && let Ok(accel) = global_accel(&connection)
            {
                let _ = accel.block_global_shortcuts(false);
            }
            prev(info);
        }));
    });
}

/// Guard that balances `org.kde.KGlobalAccel.blockGlobalShortcuts(true)` with `(false)` when
/// dropped (on finish, cancel, focus loss, window close, or thread exit).
struct BlockGuard;

impl Drop for BlockGuard {
    fn drop(&mut self) {
        if !GLOBAL_SHORTCUTS_BLOCKED.swap(false, Ordering::SeqCst) {
            return;
        }
        let result = BUS
            .try_with(|bus| {
                let borrow = bus.borrow();
                if let Some(connection) = borrow.as_ref() {
                    global_accel(connection)?.block_global_shortcuts(false)
                } else {
                    let connection = Connection::session()?;
                    global_accel(&connection)?.block_global_shortcuts(false)
                }
            })
            .unwrap_or_else(|_| {
                let connection = Connection::session()?;
                global_accel(&connection)?.block_global_shortcuts(false)
            });
        if let Err(error) = result {
            eprintln!("sebwatch: cannot unblock global shortcuts after recording: {error}");
        }
    }
}

thread_local! {
    /// Session bus connection used on the UI thread for KGlobalAccel calls.
    static BUS: RefCell<Option<Connection>> = const { RefCell::new(None) };
    /// Active `blockGlobalShortcuts(true)` guard while the menu is recording a new chord.
    static BLOCK_GUARD: RefCell<Option<BlockGuard>> = const { RefCell::new(None) };
    /// Last Shortcut section text state, re-translated on live language switch.
    static UI_STATE: RefCell<ShortcutUiState> = const { RefCell::new(ShortcutUiState::None) };
}

/// Re-renders Shortcut section strings after a live language change.
pub fn refresh_language(window: &MainWindow) {
    let global = window.global::<Shortcut>();
    UI_STATE.with_borrow(|state| match state {
        ShortcutUiState::None => {}
        ShortcutUiState::NotKde => global.set_unavailable(kde_required().into()),
        ShortcutUiState::KdeUnavailable => global.set_unavailable(kde_read_error().into()),
        ShortcutUiState::Active { custom_keys, error } => {
            if *custom_keys {
                global.set_keys(custom_label().into());
            }
            global.set_error(
                match error {
                    ShortcutError::None => String::new(),
                    ShortcutError::Taken { keys, holder } => i18n::shortcut_taken_by(keys, holder),
                    ShortcutError::UpdateFailed => update_error().into(),
                }
                .into(),
            );
        }
    });
}

/// Minimal `org.kde.KGlobalAccel` surface, factored behind a trait so conflict, toggle, rollback,
/// recording-block, and startup sync logic can be tested without a live KWin daemon.
trait Accel {
    fn shortcut(&self, action: &[&str]) -> zbus::Result<Vec<i32>>;
    fn action(&self, key: i32) -> zbus::Result<Vec<String>>;
    fn do_register(&self, action: &[&str]) -> zbus::Result<()>;
    fn set_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<Vec<i32>>;
    fn set_foreign_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<()>;
    fn unregister(&self, component: &str, action: &str) -> zbus::Result<bool>;
    fn block_global_shortcuts(&self, block: bool) -> zbus::Result<()>;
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

    fn block_global_shortcuts(&self, block: bool) -> zbus::Result<()> {
        self.0.call("blockGlobalShortcuts", &(block,))
    }
}

/// Whether `XDG_CURRENT_DESKTOP` names KDE (case-insensitive colon-separated desktop list).
fn is_kde_desktop(xdg_current_desktop: Option<&str>) -> bool {
    xdg_current_desktop.is_some_and(|value| {
        value
            .split(':')
            .any(|entry| entry.trim().eq_ignore_ascii_case("kde"))
    })
}

enum DesktopAccel {
    Ready(Connection),
    NotKde,
    KdeUnavailable,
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
    let connection = match connect_kglobalaccel() {
        DesktopAccel::Ready(connection) => connection,
        DesktopAccel::NotKde => {
            UI_STATE.set(ShortcutUiState::NotKde);
            global.set_shown(true);
            global.set_unavailable(kde_required().into());
            return;
        }
        DesktopAccel::KdeUnavailable => {
            UI_STATE.set(ShortcutUiState::KdeUnavailable);
            global.set_shown(true);
            global.set_unavailable(kde_read_error().into());
            return;
        }
    };
    BUS.set(Some(connection));
    setup_shortcut(window);

    // Recording ends when SebWatch loses focus (Alt+Tab, click elsewhere), immediately unblocking
    // global shortcuts.
    let weak = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        if matches!(event, WindowEvent::Focused(false))
            && let Some(window) = weak.upgrade()
        {
            let global = window.global::<Shortcut>();
            if global.get_recording() {
                global.set_recording(false);
                record(false);
            }
        }
        EventResult::Propagate
    });
}

/// Gives up being the running SebWatch, so the one an update starts doesn't find this one.
pub fn release() {
    let _ = BLOCK_GUARD.try_with(|guard| guard.borrow_mut().take());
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

/// Checks `XDG_CURRENT_DESKTOP` for KDE and verifies `org.kde.kglobalaccel` already owns a bus
/// name, so non-KDE desktops (even if KDE Connect spawned `kglobalaccel`) are never treated as KDE
/// Plasma and `kglobalaccel` is never D-Bus-activated.
fn connect_kglobalaccel() -> DesktopAccel {
    if !is_kde_desktop(std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref()) {
        return DesktopAccel::NotKde;
    }
    let Ok(connection) = Connection::session() else {
        return DesktopAccel::KdeUnavailable;
    };
    let Ok(dbus) = DBusProxy::new(&connection) else {
        return DesktopAccel::KdeUnavailable;
    };
    let Ok(name) = "org.kde.kglobalaccel".try_into() else {
        return DesktopAccel::KdeUnavailable;
    };
    match dbus.name_has_owner(name) {
        Ok(true) => DesktopAccel::Ready(connection),
        _ => DesktopAccel::KdeUnavailable,
    }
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
/// System Monitor when binding `Win+Esc` (rolling it back if registering SebWatch fails), and
/// restores `Win+Esc` to System Monitor when switching away from it.
fn bind_keys(accel: &impl Accel, new: Keys) -> zbus::Result<BindOutcome> {
    if let Some(holder) = holder_conflict(accel, new)? {
        return Ok(BindOutcome::Conflict(holder));
    }
    let old = accel.shortcut(SEBWATCH)?;
    let had_meta_esc = old.contains(&META_ESC);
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
    let assign = (|| -> zbus::Result<Vec<i32>> {
        accel.do_register(SEBWATCH)?;
        // Set as present, the way an app sets its own shortcut: a foreign one stays inactive, not
        // grabbed, until KGlobalAccel reloads the entry at the next login.
        accel.set_shortcut(SEBWATCH, &[code])
    })();
    let assigned = match assign {
        Ok(assigned) => assigned,
        Err(error) => {
            if took_from_system_monitor {
                let _ = restore_system_monitor(accel);
            }
            if !old.is_empty() {
                let _ = accel.do_register(SEBWATCH);
                let _ = accel.set_shortcut(SEBWATCH, &old);
            }
            return Err(error);
        }
    };
    if !assigned.contains(&code) {
        if took_from_system_monitor {
            let _ = restore_system_monitor(accel);
        }
        if !old.is_empty() {
            let _ = accel.do_register(SEBWATCH);
            let _ = accel.set_shortcut(SEBWATCH, &old);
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

fn taken(keys: Keys, holder: &str) -> String {
    i18n::shortcut_taken_by(&keys.name(), holder)
}

/// Tries `saved` if set, otherwise `DEFAULT` then `FALLBACK`.
fn pick_and_bind(accel: &impl Accel, saved: Option<Keys>) -> zbus::Result<(Keys, Option<String>)> {
    let candidates: &[Keys] = match saved {
        Some(ref k) => std::slice::from_ref(k),
        None => &[shortcut::DEFAULT, shortcut::FALLBACK],
    };
    let mut last = (shortcut::DEFAULT, None);
    for &keys in candidates {
        match bind_keys(accel, keys)? {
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
    save_keys: Option<Keys>,
    save_on: Option<bool>,
}

/// Syncs SebWatch's Shortcut UI state with KDE `KGlobalAccel` at startup without mutating KDE:
/// - If KDE has a shortcut bound for SebWatch, shows it as ON and syncs saved settings.
/// - If KDE has no shortcut bound for SebWatch (fresh AppImage, cleared in KDE System Settings, or
///   `--unbind-win-esc`), respects KDE and shows it as OFF, ready to enable from the menu.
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
                save_keys: (saved_keys != Some(kde_keys)).then_some(kde_keys),
                save_on: (saved_on == Some(false)).then_some(true),
            });
        }
        return Ok(SyncResult {
            keys_label: custom_label().into(),
            on: true,
            save_keys: None,
            save_on: (saved_on == Some(false)).then_some(true),
        });
    }
    Ok(SyncResult {
        keys_label: saved_keys.unwrap_or(shortcut::DEFAULT).name(),
        on: false,
        save_keys: None,
        save_on: (saved_on == Some(true)).then_some(false),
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

/// Blocks or unblocks global shortcuts in `KGlobalAccel` while recording so existing chords
/// (including `Win+Esc` held by System Monitor or chords owned by other apps) reach Slint's key
/// handler without modifying SebWatch's existing KDE binding until a new chord is accepted.
fn record(on: bool) {
    if on {
        if BLOCK_GUARD.with_borrow(Option::is_some) {
            return;
        }
        install_unblock_panic_hook();
        match with_accel(|accel| accel.block_global_shortcuts(true)) {
            Ok(()) => {
                GLOBAL_SHORTCUTS_BLOCKED.store(true, Ordering::SeqCst);
                BLOCK_GUARD.set(Some(BlockGuard));
            }
            Err(error) => {
                eprintln!("sebwatch: cannot block global shortcuts while recording: {error}");
            }
        }
    } else {
        BLOCK_GUARD.take();
    }
}

fn take(window: &MainWindow, new: Keys) {
    let global = window.global::<Shortcut>();
    if !global.get_recording() {
        return;
    }
    global.set_recording(false);
    record(false);
    ensure_appimage_launcher();
    match with_accel(|accel| bind_keys(accel, new)) {
        Ok(BindOutcome::Bound) => {
            UI_STATE.set(ShortcutUiState::Active {
                custom_keys: false,
                error: ShortcutError::None,
            });
            global.set_on(true);
            global.set_error("".into());
            global.set_keys(new.name().into());
            settings::save_shortcut(&new.name());
            settings::save_shortcut_on(true);
        }
        Ok(BindOutcome::Conflict(holder)) => {
            let msg = taken(new, &holder);
            UI_STATE.with_borrow_mut(|state| {
                if let ShortcutUiState::Active { error, .. } = state {
                    *error = ShortcutError::Taken {
                        keys: new.name(),
                        holder,
                    };
                }
            });
            global.set_error(msg.into());
        }
        Err(error) => {
            eprintln!("sebwatch: cannot change the shortcut: {error}");
            UI_STATE.with_borrow_mut(|state| {
                if let ShortcutUiState::Active { error, .. } = state {
                    *error = ShortcutError::UpdateFailed;
                }
            });
            global.set_error(update_error().into());
        }
    }
}

fn turn_on(global: &Shortcut) {
    ensure_appimage_launcher();
    match with_accel(|accel| pick_and_bind(accel, saved())) {
        Ok((keys, conflict)) => {
            global.set_keys(keys.name().into());
            let (err_state, msg) = match conflict {
                Some(holder) => {
                    let msg = taken(keys, &holder);
                    (
                        ShortcutError::Taken {
                            keys: keys.name(),
                            holder,
                        },
                        msg,
                    )
                }
                None => (ShortcutError::None, String::new()),
            };
            UI_STATE.set(ShortcutUiState::Active {
                custom_keys: false,
                error: err_state,
            });
            global.set_error(msg.into());
        }
        Err(error) => {
            eprintln!("sebwatch: cannot enable the shortcut: {error}");
            UI_STATE.with_borrow_mut(|state| {
                if let ShortcutUiState::Active { error, .. } = state {
                    *error = ShortcutError::UpdateFailed;
                }
            });
            global.set_error(update_error().into());
        }
    }
}

fn setup_shortcut(window: &MainWindow) {
    let global = window.global::<Shortcut>();
    let saved_keys = saved();
    let saved_on = settings::shortcut_on_saved();
    match with_accel(|accel| startup_sync(accel, saved_keys, saved_on)) {
        Ok(sync) => {
            let custom_keys = sync.keys_label == custom_label();
            UI_STATE.set(ShortcutUiState::Active {
                custom_keys,
                error: ShortcutError::None,
            });
            global.set_keys(sync.keys_label.into());
            global.set_on(sync.on);
            global.set_error("".into());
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
            UI_STATE.set(ShortcutUiState::KdeUnavailable);
            global.set_shown(true);
            global.set_unavailable(kde_read_error().into());
            return;
        }
    }

    global.on_record(record);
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
        if global.get_recording() {
            global.set_recording(false);
            record(false);
        }
        if on {
            turn_on(&global);
        } else if let Err(error) = with_accel(|accel| unbind_keys(accel, false)) {
            eprintln!("sebwatch: cannot disable the shortcut: {error}");
            UI_STATE.with_borrow_mut(|state| {
                if let ShortcutUiState::Active { error, .. } = state {
                    *error = ShortcutError::UpdateFailed;
                }
            });
            global.set_error(update_error().into());
        } else {
            UI_STATE.with_borrow_mut(|state| {
                if let ShortcutUiState::Active { error, .. } = state {
                    *error = ShortcutError::None;
                }
            });
            global.set_error("".into());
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

/// Checks whether KDE Plasma's `KGlobalAccel` is active for the setup wizard's shortcut row.
pub fn setup_shortcut_unavailable() -> Option<&'static str> {
    match connect_kglobalaccel() {
        DesktopAccel::Ready(_) => None,
        DesktopAccel::NotKde => Some(kde_required()),
        DesktopAccel::KdeUnavailable => Some(kde_read_error()),
    }
}

/// Blocks/unblocks KDE global shortcuts while the setup wizard records a chord.
pub fn setup_shortcut_record(on: bool) {
    record(on);
}

/// Returns whether SebWatch currently has a global shortcut bound in KDE `KGlobalAccel`.
pub fn setup_shortcut_bound() -> bool {
    let Ok(connection) = Connection::session() else {
        return false;
    };
    let Ok(accel) = global_accel(&connection) else {
        return false;
    };
    accel.shortcut(SEBWATCH).is_ok_and(|keys| !keys.is_empty())
}

/// Applies the setup wizard's shortcut choice in KDE `KGlobalAccel`.
/// Returns `Ok(Some(conflict_message))` if another app holds the chord, `Ok(None)` on success.
pub fn setup_apply_shortcut(keys: Option<Keys>) -> Result<Option<String>, String> {
    let connection = Connection::session().map_err(|_| update_error().to_string())?;
    let accel = global_accel(&connection).map_err(|_| update_error().to_string())?;
    match keys {
        Some(keys) => match bind_keys(&accel, keys).map_err(|_| update_error().to_string())? {
            BindOutcome::Bound => Ok(None),
            BindOutcome::Conflict(holder) => Ok(Some(taken(keys, &holder))),
        },
        None => {
            unbind_keys(&accel, false).map_err(|_| update_error().to_string())?;
            Ok(None)
        }
    }
}

/// A start that failed: stderr, already written, says it.
pub fn fatal(_error: &str) {}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;

    type ActionKey = (String, String);
    type ActionEntry = (Vec<String>, Vec<i32>);

    #[derive(Default)]
    struct FakeAccel {
        actions: RefCell<BTreeMap<ActionKey, ActionEntry>>,
        blocked: RefCell<Vec<bool>>,
        fail_do_register: Cell<bool>,
        fail_set_shortcut: Cell<bool>,
        reject_key: Cell<Option<i32>>,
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
            if self.fail_do_register.get() {
                return Err(zbus::Error::Failure("doRegister failed".into()));
            }
            let id = (action[0].to_string(), action[1].to_string());
            let full = action.iter().map(|s| (*s).to_string()).collect();
            self.actions
                .borrow_mut()
                .entry(id)
                .or_insert((full, vec![]));
            Ok(())
        }

        fn set_shortcut(&self, action: &[&str], keys: &[i32]) -> zbus::Result<Vec<i32>> {
            if self.fail_set_shortcut.get() {
                return Err(zbus::Error::Failure("setShortcut failed".into()));
            }
            let id = (action[0].to_string(), action[1].to_string());
            let full = action.iter().map(|s| (*s).to_string()).collect();
            let mut map = self.actions.borrow_mut();
            let mut accepted = Vec::new();
            for &k in keys {
                if self.reject_key.get() == Some(k) {
                    continue;
                }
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

        fn block_global_shortcuts(&self, block: bool) -> zbus::Result<()> {
            self.blocked.borrow_mut().push(block);
            Ok(())
        }
    }

    #[test]
    fn switching_away_from_win_esc_restores_system_monitor_and_switching_back_takes_it() {
        let accel = FakeAccel::with_system_monitor();
        let ctrl_alt_m = Keys::parse("Ctrl+Alt+M").unwrap();

        // Take Win+Esc from System Monitor.
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT).unwrap(),
            BindOutcome::Bound
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());

        // Switch to Ctrl+Alt+M: System Monitor gets Win+Esc back.
        assert_eq!(bind_keys(&accel, ctrl_alt_m).unwrap(), BindOutcome::Bound);
        assert_eq!(accel.keys_of(SEBWATCH), vec![ctrl_alt_m.to_qt()]);
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // Switch back to Win+Esc: taken from System Monitor again.
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT).unwrap(),
            BindOutcome::Bound
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());
    }

    #[test]
    fn conflict_reports_holder_and_preserves_existing_multi_chord_shortcuts() {
        let accel = FakeAccel::with_system_monitor();
        let konsole = &["org.kde.konsole.desktop", "_launch", "Konsole", "Konsole"];
        let ctrl_alt_t = Keys::parse("Ctrl+Alt+T").unwrap();
        let ctrl_alt_s = Keys::parse("Ctrl+Alt+S").unwrap();
        let alt_f1 = Keys::parse("Alt+F1").unwrap();
        accel.set_entry(konsole, vec![ctrl_alt_t.to_qt()]);

        // SebWatch has multiple chords configured in KDE System Settings.
        accel.set_entry(SEBWATCH, vec![META_ESC, alt_f1.to_qt()]);
        accel.set_entry(SYSTEM_MONITOR, vec![]);

        // Trying to take Konsole's chord fails cleanly without disturbing SebWatch's chords.
        assert_eq!(
            bind_keys(&accel, ctrl_alt_t).unwrap(),
            BindOutcome::Conflict("Konsole".into())
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC, alt_f1.to_qt()]);
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());

        // Even if System Monitor holds a non-default chord, SebWatch does not steal it.
        accel.set_entry(SYSTEM_MONITOR, vec![ctrl_alt_s.to_qt()]);
        assert_eq!(
            bind_keys(&accel, ctrl_alt_s).unwrap(),
            BindOutcome::Conflict("System Monitor".into())
        );
    }

    #[test]
    fn bind_keys_rolls_back_system_monitor_on_dbus_errors() {
        let accel = FakeAccel::with_system_monitor();
        accel.fail_do_register.set(true);
        assert!(bind_keys(&accel, shortcut::DEFAULT).is_err());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);
        assert!(accel.keys_of(SEBWATCH).is_empty());

        let accel = FakeAccel::with_system_monitor();
        accel.fail_set_shortcut.set(true);
        assert!(bind_keys(&accel, shortcut::DEFAULT).is_err());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);
        assert!(accel.keys_of(SEBWATCH).is_empty());
    }

    #[test]
    fn rejected_set_shortcut_restores_previous_sebwatch_binding() {
        let accel = FakeAccel::with_system_monitor();
        let alt_f1 = Keys::parse("Alt+F1").unwrap();
        let ctrl_k = Keys::parse("Ctrl+K").unwrap();
        accel.set_entry(SEBWATCH, vec![alt_f1.to_qt()]);

        // Simulate Plasma rejecting `Ctrl+K` at `setShortcut` time (e.g. another app owns
        // multi-stroke `Ctrl+K, Ctrl+C`) even though `action(Ctrl+K)` returned empty.
        accel.reject_key.set(Some(ctrl_k.to_qt()));
        assert_eq!(
            bind_keys(&accel, ctrl_k).unwrap(),
            BindOutcome::Conflict("another app".into())
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![alt_f1.to_qt()]);

        // Same when taking Win+Esc from System Monitor is rejected by `setShortcut`: both
        // System Monitor's Win+Esc and SebWatch's previous binding are restored.
        accel.reject_key.set(Some(META_ESC));
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT).unwrap(),
            BindOutcome::Conflict("another app".into())
        );
        assert_eq!(accel.keys_of(SEBWATCH), vec![alt_f1.to_qt()]);
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);
    }

    #[test]
    fn toggle_off_restores_system_monitor_only_when_sebwatch_held_win_esc() {
        let accel = FakeAccel::with_system_monitor();
        assert_eq!(
            bind_keys(&accel, shortcut::DEFAULT).unwrap(),
            BindOutcome::Bound
        );
        unbind_keys(&accel, false).unwrap();
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // If user cleared System Monitor and bound SebWatch to Ctrl+Alt+M, toggling off does not
        // re-add Win+Esc to System Monitor.
        let accel = FakeAccel::default();
        let ctrl_alt_m = Keys::parse("Ctrl+Alt+M").unwrap();
        assert_eq!(bind_keys(&accel, ctrl_alt_m).unwrap(), BindOutcome::Bound);
        unbind_keys(&accel, false).unwrap();
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert!(accel.keys_of(SYSTEM_MONITOR).is_empty());
    }

    #[test]
    fn pick_and_bind_falls_back_when_win_esc_owned_by_another_app() {
        let accel = FakeAccel::default();
        accel.set_entry(&["kwin", "Custom", "KWin", "Custom"], vec![META_ESC]);
        let (keys, conflict) = pick_and_bind(&accel, None).unwrap();
        assert_eq!(keys, shortcut::FALLBACK);
        assert_eq!(conflict, None);
        assert_eq!(accel.keys_of(SEBWATCH), vec![shortcut::FALLBACK.to_qt()]);

        // Saved chord is tried directly without falling back.
        let accel = FakeAccel::with_system_monitor();
        let konsole = &["org.kde.konsole.desktop", "_launch", "Konsole", "Konsole"];
        let ctrl_alt_t = Keys::parse("Ctrl+Alt+T").unwrap();
        accel.set_entry(konsole, vec![ctrl_alt_t.to_qt()]);
        let (keys, conflict) = pick_and_bind(&accel, Some(ctrl_alt_t)).unwrap();
        assert_eq!(keys, ctrl_alt_t);
        assert_eq!(conflict.as_deref(), Some("Konsole"));
        assert!(accel.keys_of(SEBWATCH).is_empty());
    }

    #[test]
    fn startup_sync_respects_kde_without_silently_hijacking_win_esc() {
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
                save_keys: None,
                save_on: None,
            }
        );
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // 3. Fresh launch (nothing in KDE or settings): stays OFF and leaves System Monitor alone.
        let accel = FakeAccel::with_system_monitor();
        let sync = startup_sync(&accel, None, None).unwrap();
        assert_eq!(
            sync,
            SyncResult {
                keys_label: "Win+Esc".into(),
                on: false,
                save_keys: None,
                save_on: None,
            }
        );
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // 4. User cleared SebWatch's shortcut in KDE System Settings or ran `--unbind-win-esc`:
        // stays OFF and syncs use-shortcut=off without re-binding.
        let accel = FakeAccel::with_system_monitor();
        let sync = startup_sync(&accel, Some(ctrl_alt_m), Some(true)).unwrap();
        assert_eq!(
            sync,
            SyncResult {
                keys_label: "Ctrl+Alt+M".into(),
                on: false,
                save_keys: None,
                save_on: Some(false),
            }
        );
        assert!(accel.keys_of(SEBWATCH).is_empty());
        assert_eq!(accel.keys_of(SYSTEM_MONITOR), vec![META_ESC]);

        // 5. Unrecognized exotic KDE keycode stays untouched and displays "Custom".
        let accel = FakeAccel::default();
        accel.set_entry(SEBWATCH, vec![0x0100_0055]);
        let sync = startup_sync(&accel, None, None).unwrap();
        assert_eq!(sync.keys_label, "Custom");
        assert!(sync.on);
        assert_eq!(accel.keys_of(SEBWATCH), vec![0x0100_0055]);
    }

    #[test]
    fn block_global_shortcuts_does_not_touch_existing_bindings() {
        let accel = FakeAccel::with_system_monitor();
        let alt_f1 = Keys::parse("Alt+F1").unwrap();
        accel.set_entry(SEBWATCH, vec![META_ESC, alt_f1.to_qt()]);

        accel.block_global_shortcuts(true).unwrap();
        accel.block_global_shortcuts(false).unwrap();

        assert_eq!(*accel.blocked.borrow(), vec![true, false]);
        assert_eq!(accel.keys_of(SEBWATCH), vec![META_ESC, alt_f1.to_qt()]);
    }

    #[test]
    fn kde_desktop_detection_matches_xdg_current_desktop_list() {
        assert!(is_kde_desktop(Some("KDE")));
        assert!(is_kde_desktop(Some("kde")));
        assert!(is_kde_desktop(Some("Plasma:KDE")));
        assert!(is_kde_desktop(Some("KDE:Wayland")));
        assert!(!is_kde_desktop(Some("GNOME")));
        assert!(!is_kde_desktop(Some("ubuntu:GNOME")));
        assert!(!is_kde_desktop(Some("Hyprland")));
        assert!(!is_kde_desktop(Some("")));
        assert!(!is_kde_desktop(None));
    }
}
