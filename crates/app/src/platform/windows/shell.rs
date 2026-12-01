//! One SebWatch at a time and its global shortcut (#120). The running one owns a named mutex and
//! a message-only window; a second start finds that window, lets the first take the foreground and
//! sends it a message to raise its window, which the first answers once its window is raised, then
//! exits. The shortcut is a hotkey of the same window. While the menu records new keys, a
//! low-level keyboard hook on that window's thread takes every key from Windows (`Recorder`), so
//! keys another app holds can be named as taken.

use std::cell::{Cell, RefCell};
use std::io;
use std::sync::mpsc;
use std::time::Duration;

use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Weak};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    FindWindowExW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION, HHOOK,
    HWND_MESSAGE, KBDLLHOOKSTRUCT, MB_ICONERROR, MB_OK, MSG, MessageBoxW, PostMessageW,
    RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, SendMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_HOTKEY, WM_KEYDOWN, WM_SYSKEYDOWN, WNDCLASSW,
};

use super::shortcut::{self, Keys, Recorded, Recorder};
use crate::{MainWindow, Shortcut, settings};

/// The mutex, per session as the D-Bus name is on Linux, and the listening window's class.
const NAME: &str = "Local\\io.github.S_Sebb.SebWatch";
const CLASS: &str = "io.github.S_Sebb.SebWatch";
/// Sent by a second start; answered 1 once the window is raised.
const RAISE: u32 = WM_APP;
/// Sent by the window's thread: register the keys in (WPARAM, LPARAM), or none for key 0.
const SET_KEYS: u32 = WM_APP + 1;
/// Sent by the window's thread: record with the keyboard hook (WPARAM 1) or stop (0). Stopped,
/// the hook stays until the keys it took are let go.
const RECORD: u32 = WM_APP + 2;
const HOTKEY: i32 = 1;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

thread_local! {
    /// The mutex, held until `release` or exit.
    static MUTEX: Cell<HANDLE> = const { Cell::new(std::ptr::null_mut()) };
    /// The listening window, on the UI thread.
    static LISTENER: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    /// The main window, on the listening thread.
    static RAISED: RefCell<Option<Weak<MainWindow>>> = const { RefCell::new(None) };
    /// The listening window, the keyboard hook and its recorder, on the listening thread.
    static OWN: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static HOOK: Cell<HHOOK> = const { Cell::new(std::ptr::null_mut()) };
    static RECORDER: RefCell<Recorder> = RefCell::new(Recorder::default());
}

/// Whether this is the only SebWatch running. If another one runs, its window is raised and this
/// returns false. One that is exiting may hold the mutex with its window gone or its listener no
/// longer answering: then this lets go of the mutex and tries again, for up to 10 s, so this start
/// isn't lost.
pub fn first_instance() -> bool {
    let name = wide(NAME);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        // SAFETY: the name is NUL-terminated; the handle is kept until `release` or closed here.
        let (mutex, existed) = unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            (mutex, GetLastError() == ERROR_ALREADY_EXISTS)
        };
        if !existed {
            if mutex.is_null() {
                eprintln!(
                    "sebwatch: cannot check for another SebWatch: {}",
                    io::Error::last_os_error()
                );
            }
            MUTEX.set(mutex);
            return true;
        }
        let raised = raise_running();
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe { CloseHandle(mutex) };
        if raised {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    eprintln!("sebwatch: already running, but cannot raise its window");
    false
}

/// Gives up being the running SebWatch, so the one an update starts doesn't find this one.
pub fn release() {
    // Hidden for an update without closing: no keys are recorded meanwhile.
    if !LISTENER.get().is_null() {
        hook_keyboard(false);
    }
    let mutex = MUTEX.replace(std::ptr::null_mut());
    if !mutex.is_null() {
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe { CloseHandle(mutex) };
    }
}

/// Lets the running SebWatch take the foreground and asks it to raise its window; false unless it
/// says it did (no listener yet while starting; none, or a hidden window, while exiting).
fn raise_running() -> bool {
    let class = wide(CLASS);
    // SAFETY: plain Win32 calls with a NUL-terminated class name and a local out value.
    unsafe {
        let window = FindWindowExW(
            HWND_MESSAGE,
            std::ptr::null_mut(),
            class.as_ptr(),
            std::ptr::null(),
        );
        if window.is_null() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        AllowSetForegroundWindow(pid);
        let mut raised = 0;
        SendMessageTimeoutW(window, RAISE, 0, 0, SMTO_ABORTIFHUNG, 3000, &mut raised) != 0
            && raised == 1
    }
}

/// Listens for a second start and the shortcut, and fills the menu's Shortcut section.
pub fn serve(window: &MainWindow) {
    let (sent, listener) = mpsc::channel();
    let weak = window.as_weak();
    std::thread::spawn(move || {
        RAISED.set(Some(weak));
        let class = wide(CLASS);
        // SAFETY: the class name outlives the class (the thread runs until exit); the window
        // procedure is a plain function.
        let window = unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut info: WNDCLASSW = std::mem::zeroed();
            info.lpfnWndProc = Some(listen);
            info.hInstance = instance;
            info.lpszClassName = class.as_ptr();
            RegisterClassW(&info);
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        let _ = sent.send(window as usize);
        if window.is_null() {
            return;
        }
        OWN.set(window);
        // SAFETY: a zeroed MSG is valid; the loop runs until the app exits.
        unsafe {
            let mut message: MSG = std::mem::zeroed();
            while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                DispatchMessageW(&message);
            }
        }
    });
    let listener = listener.recv().unwrap_or_default() as HWND;
    if listener.is_null() {
        eprintln!(
            "sebwatch: no window to listen on, so no shortcut: {}",
            io::Error::last_os_error()
        );
        return;
    }
    LISTENER.set(listener);
    setup_shortcut(window);
    // Recording ends when SebWatch loses the front (Alt+Tab, a click elsewhere) or closes, as with
    // Escape: no keys are taken from other apps after.
    let weak = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        // The menu is drawn inside the main window, so it losing focus means SebWatch did.
        if matches!(
            event,
            WindowEvent::Focused(false) | WindowEvent::CloseRequested
        ) && let Some(window) = weak.upgrade()
        {
            stop_recording(&window.global::<Shortcut>());
        }
        EventResult::Propagate
    });
}

/// The listening window's messages, on its own thread.
unsafe extern "system" fn listen(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        RAISE => {
            // Answered once the UI thread raised the window, or not: it may be closing.
            let (done, raised) = mpsc::channel();
            let asked = RAISED.with_borrow(|weak| {
                weak.as_ref().is_some_and(|weak| {
                    weak.upgrade_in_event_loop(move |window| {
                        let _ = done.send(raise(window));
                    })
                    .is_ok()
                })
            });
            LRESULT::from(asked && raised.recv_timeout(Duration::from_secs(2)) == Ok(true))
        }
        WM_HOTKEY => {
            RAISED.with_borrow(|weak| {
                if let Some(weak) = weak {
                    let _ = weak.upgrade_in_event_loop(|window| {
                        raise(window);
                    });
                }
            });
            0
        }
        SET_KEYS => {
            // SAFETY: the window is this thread's; the hotkey's id is this module's.
            unsafe {
                UnregisterHotKey(window, HOTKEY);
                LRESULT::from(
                    lparam == 0
                        || RegisterHotKey(
                            window,
                            HOTKEY,
                            wparam as u32 | MOD_NOREPEAT,
                            lparam as u32,
                        ) != 0,
                )
            }
        }
        RECORD => {
            RECORDER.with_borrow_mut(|r| r.armed = wparam != 0);
            let busy = RECORDER.with_borrow(Recorder::busy);
            let hook = HOOK.get();
            // SAFETY: the hook is this thread's, set and removed only here; the thread pumps
            // messages, as a low-level hook needs.
            unsafe {
                if busy && hook.is_null() {
                    HOOK.set(SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(keyboard),
                        GetModuleHandleW(std::ptr::null()),
                        0,
                    ));
                } else if !busy && !hook.is_null() {
                    UnhookWindowsHookEx(hook);
                    HOOK.set(std::ptr::null_mut());
                }
            }
            0
        }
        // SAFETY: the arguments are the ones Windows passed.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Every key event anywhere while hooked: the recorder says which it takes from Windows, and
/// what goes to the menu. Injected keys count as typed ones (an on-screen keyboard, the device
/// test's keybd_event).
unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, LPARAM points at the key's KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let down = wparam == WM_KEYDOWN as WPARAM || wparam == WM_SYSKEYDOWN as WPARAM;
        let (taken, recorded) = RECORDER.with_borrow_mut(|r| r.key(info.vkCode, down, in_front()));
        if let Some(recorded) = recorded {
            RAISED.with_borrow(|weak| {
                if let Some(weak) = weak {
                    let _ = weak.upgrade_in_event_loop(move |window| show(&window, recorded));
                }
            });
        }
        if !RECORDER.with_borrow(Recorder::busy) {
            // Unhooked from the window procedure, not from inside the hook.
            // SAFETY: the listening window is this thread's.
            unsafe { PostMessageW(OWN.get(), RECORD, 0, 0) };
        }
        if taken {
            return 1;
        }
    }
    // SAFETY: the arguments are the ones Windows passed.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// What the recorder took, in the menu.
fn show(window: &MainWindow, recorded: Recorded) {
    let global = window.global::<Shortcut>();
    match recorded {
        Recorded::Held(modifiers) => global.set_held(shortcut::held_name(modifiers).into()),
        Recorded::Cancelled => stop_recording(&global),
        Recorded::Keys(keys) => take(window, keys),
    }
}

/// Whether a window of this app is the one in front.
fn in_front() -> bool {
    let mut pid = 0;
    // SAFETY: plain Win32 calls with a local out value.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        pid == GetCurrentProcessId()
    }
}

/// Restores and activates the main window; false while it is hidden (closing).
fn raise(window: MainWindow) -> bool {
    window.window().is_visible()
        && window
            .window()
            .with_winit_window(|window| {
                window.set_minimized(false);
                window.focus_window();
            })
            .is_some()
}

/// Registers `keys` as the shortcut in place of the one before; None unregisters it. False when
/// another app has the keys, leaving no shortcut.
fn register(keys: Option<Keys>) -> bool {
    let (modifiers, key) = keys.map_or((0, 0), |k| (k.modifiers, k.key));
    // SAFETY: the listening window lives until exit; its thread answers the message.
    unsafe { SendMessageW(LISTENER.get(), SET_KEYS, modifiers as WPARAM, key as LPARAM) != 0 }
}

fn taken(keys: Keys) -> String {
    format!("{} is taken by another app.", keys.name())
}

/// Hooks the keyboard while the menu records new keys, and unhooks it after.
fn hook_keyboard(on: bool) {
    // SAFETY: the listening window lives until exit; its thread answers the message.
    unsafe { SendMessageW(LISTENER.get(), RECORD, WPARAM::from(on), 0) };
}

/// Ends recording, as Escape, closing the menu, losing the front and closing the window do.
fn stop_recording(global: &Shortcut) {
    global.set_recording(false);
    hook_keyboard(false);
}

/// The keys saved in the settings, if any.
fn saved() -> Option<Keys> {
    settings::shortcut().as_deref().and_then(Keys::parse)
}

/// The keys to show and, with the shortcut on, registered: `shortcut::pick`'s.
fn turn_on(global: &Shortcut) {
    let (keys, registered) = shortcut::pick(saved(), |keys| register(Some(keys)));
    global.set_keys(keys.name().into());
    global.set_error(
        if registered {
            String::new()
        } else {
            taken(keys)
        }
        .into(),
    );
}

/// New keys from the menu: registered in place of the old ones (with the shortcut on) and saved,
/// or named as taken.
fn take(window: &MainWindow, new: Keys) {
    let global = window.global::<Shortcut>();
    if !global.get_recording() {
        return;
    }
    stop_recording(&global);
    let old = Keys::parse(&global.get_keys());
    if global.get_on() && Some(new) != old && !register(Some(new)) {
        register(old);
        global.set_error(taken(new).into());
        return;
    }
    global.set_error("".into());
    global.set_keys(new.name().into());
    settings::save_shortcut(&new.name());
}

fn setup_shortcut(window: &MainWindow) {
    let global = window.global::<Shortcut>();
    let on = settings::shortcut_on();
    if on {
        turn_on(&global);
    } else {
        global.set_keys(saved().unwrap_or(shortcut::DEFAULT).name().into());
    }
    global.set_shown(true);
    global.set_on(on);

    global.on_record(hook_keyboard);
    // Keys Slint saw: the hook takes those that make a shortcut first, so these come only if it
    // couldn't be set.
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
        if on {
            turn_on(&global);
        } else {
            register(None);
            global.set_error("".into());
        }
        settings::save_shortcut_on(on);
    });
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "KDE Plasma only")
}

pub fn bind_win_esc() -> io::Result<()> {
    Err(unsupported())
}

pub fn unbind_win_esc() -> io::Result<()> {
    Err(unsupported())
}

/// A start that failed: started from Explorer, there is no stderr to read it on.
pub fn fatal(error: &str) {
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(error).as_ptr(),
            wide("SebWatch").as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}
