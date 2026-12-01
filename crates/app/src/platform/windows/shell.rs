//! One SebWatch at a time and its global shortcut (#120). The running one owns a named mutex and
//! a message-only window; a second start finds that window, lets the first take the foreground and
//! posts it a message to raise its window, then exits. The shortcut is a hotkey of the same window.
//! While the menu records new keys, a low-level keyboard hook on that window's thread takes them
//! before any app's hotkey does, so keys another app holds can be named as taken.

use std::cell::{Cell, RefCell};
use std::io;
use std::sync::mpsc;
use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Weak};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, SendInput, UnregisterHotKey,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    FindWindowExW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION, HHOOK,
    HWND_MESSAGE, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MB_ICONERROR, MB_OK, MSG, MessageBoxW,
    PostMessageW, RegisterClassW, SendMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WM_APP, WM_HOTKEY, WM_KEYDOWN, WM_SYSKEYDOWN, WNDCLASSW,
};

use super::shortcut::{self, Keys};
use crate::{MainWindow, Shortcut, settings};

/// The mutex, per session as the D-Bus name is on Linux, and the listening window's class.
const NAME: &str = "Local\\io.github.S_Sebb.SebWatch";
const CLASS: &str = "io.github.S_Sebb.SebWatch";
/// Posted by a second start.
const RAISE: u32 = WM_APP;
/// Sent by the window's thread: register the keys in (WPARAM, LPARAM), or none for key 0.
const SET_KEYS: u32 = WM_APP + 1;
/// Sent by the window's thread: hook the keyboard while recording (WPARAM 1) or stop (0).
const RECORD: u32 = WM_APP + 2;
const HOTKEY: i32 = 1;
/// An unassigned virtual key, pressed after a recorded Win chord so that letting go of Win
/// doesn't open the Start menu.
const QUIET: u16 = 0xE8;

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
    /// The keyboard hook while recording, on the listening thread.
    static HOOK: Cell<HHOOK> = const { Cell::new(std::ptr::null_mut()) };
}

/// Whether this is the only SebWatch running. If another one runs, its window is raised and this
/// returns false. One that is exiting may hold the mutex without listening any more: then this
/// lets go of it and tries again, for a few seconds, so this start isn't lost.
pub fn first_instance() -> bool {
    let name = wide(NAME);
    for _ in 0..50 {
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
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("sebwatch: already running, but cannot raise its window");
    false
}

/// Gives up being the running SebWatch, so the one an update starts doesn't find this one.
pub fn release() {
    let mutex = MUTEX.replace(std::ptr::null_mut());
    if !mutex.is_null() {
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe { CloseHandle(mutex) };
    }
}

/// Lets the running SebWatch take the foreground and asks it to raise its window; false while it
/// has no listening window (starting, or exiting).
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
        PostMessageW(window, RAISE, 0, 0) != 0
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
}

/// The listening window's messages, on its own thread.
unsafe extern "system" fn listen(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        RAISE | WM_HOTKEY => {
            RAISED.with_borrow(|weak| {
                if let Some(weak) = weak {
                    let _ = weak.upgrade_in_event_loop(raise);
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
            let hook = HOOK.replace(std::ptr::null_mut());
            // SAFETY: the hook is this thread's, set below and removed once; the thread pumps
            // messages, as a low-level hook needs.
            unsafe {
                if !hook.is_null() {
                    UnhookWindowsHookEx(hook);
                }
                if wparam != 0 {
                    HOOK.set(SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(keyboard),
                        GetModuleHandleW(std::ptr::null()),
                        0,
                    ));
                }
            }
            0
        }
        // SAFETY: the arguments are the ones Windows passed.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Every key press anywhere while recording: one that makes a shortcut, pressed while SebWatch is
/// in front, is taken from Windows and every app and goes to the menu.
unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let down = wparam == WM_KEYDOWN as WPARAM || wparam == WM_SYSKEYDOWN as WPARAM;
    if code == HC_ACTION as i32 && down {
        // SAFETY: for HC_ACTION, LPARAM points at the key's KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let keys = Keys::from_virtual(info.vkCode as u16, held());
        if let Some(keys) = keys.filter(|_| info.flags & LLKHF_INJECTED == 0 && in_front()) {
            if keys.modifiers & MOD_WIN != 0 {
                quiet_start_menu();
            }
            RAISED.with_borrow(|weak| {
                if let Some(weak) = weak {
                    let _ = weak.upgrade_in_event_loop(move |window| take(&window, keys));
                }
            });
            return 1;
        }
    }
    // SAFETY: the arguments are the ones Windows passed.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// The modifiers held now, as `MOD_*` flags.
fn held() -> u32 {
    // SAFETY: plain reads of the keyboard state.
    let down = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
    [
        (VK_CONTROL, MOD_CONTROL),
        (VK_MENU, MOD_ALT),
        (VK_SHIFT, MOD_SHIFT),
        (VK_LWIN, MOD_WIN),
        (VK_RWIN, MOD_WIN),
    ]
    .into_iter()
    .filter(|&(key, _)| down(key))
    .fold(0, |all, (_, flag)| all | flag)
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

/// Presses and lets go of an unassigned key, so Win let go after a taken chord opens no Start menu.
fn quiet_start_menu() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: QUIET,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [key(0), key(KEYEVENTF_KEYUP)];
    // SAFETY: two keyboard inputs of the size given.
    unsafe { SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}

/// Restores and activates the main window.
fn raise(window: MainWindow) {
    window.window().with_winit_window(|window| {
        window.set_minimized(false);
        window.focus_window();
    });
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
    global.set_recording(false);
    hook_keyboard(false);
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
