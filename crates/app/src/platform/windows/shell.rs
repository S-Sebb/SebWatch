//! One SebWatch at a time and its global shortcut (#120). The running one owns a named mutex and
//! a message-only window; a second start finds that window, lets the first take the foreground and
//! posts it a message to raise its window, then exits. The shortcut is a hotkey of the same window.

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
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW,
    GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE, MB_ICONERROR, MB_OK, MSG, MessageBoxW,
    PostMessageW, RegisterClassW, SendMessageW, WM_APP, WM_HOTKEY, WNDCLASSW,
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
}

/// Whether this is the only SebWatch running. If another one runs, its window is raised and this
/// returns false.
pub fn first_instance() -> bool {
    let name = wide(NAME);
    // SAFETY: the name is NUL-terminated; the handle is kept until `release`.
    let (mutex, existed) = unsafe {
        let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        (mutex, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    if existed {
        raise_running();
        return false;
    }
    if mutex.is_null() {
        eprintln!(
            "sebwatch: cannot check for another SebWatch: {}",
            io::Error::last_os_error()
        );
    }
    MUTEX.set(mutex);
    true
}

/// Gives up being the running SebWatch, so the one an update starts doesn't find this one.
pub fn release() {
    let mutex = MUTEX.replace(std::ptr::null_mut());
    if !mutex.is_null() {
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe { CloseHandle(mutex) };
    }
}

/// Lets the running SebWatch take the foreground and asks it to raise its window. It may have
/// just started, before its listening window exists, so this looks for a few seconds.
fn raise_running() {
    let class = wide(CLASS);
    for _ in 0..50 {
        // SAFETY: plain Win32 calls with a NUL-terminated class name and a local out value.
        unsafe {
            let window = FindWindowExW(
                HWND_MESSAGE,
                std::ptr::null_mut(),
                class.as_ptr(),
                std::ptr::null(),
            );
            if !window.is_null() {
                let mut pid = 0;
                GetWindowThreadProcessId(window, &mut pid);
                AllowSetForegroundWindow(pid);
                PostMessageW(window, RAISE, 0, 0);
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("sebwatch: already running, but cannot raise its window");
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
        // SAFETY: the arguments are the ones Windows passed.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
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

/// The saved keys, or the default; with the shortcut on, registered.
fn setup_shortcut(window: &MainWindow) {
    let global = window.global::<Shortcut>();
    let saved = settings::shortcut();
    let mut keys = saved
        .as_deref()
        .and_then(Keys::parse)
        .unwrap_or(shortcut::DEFAULT);
    let on = settings::shortcut_on();
    if on && !register(Some(keys)) {
        if saved.is_none() && register(Some(shortcut::FALLBACK)) {
            keys = shortcut::FALLBACK;
        } else {
            global.set_error(taken(keys).into());
        }
    }
    global.set_shown(true);
    global.set_on(on);
    global.set_keys(keys.name().into());

    let weak = window.as_weak();
    global.on_pressed(move |text, ctrl, alt, shift, win| {
        let Some(window) = weak.upgrade() else { return };
        let global = window.global::<Shortcut>();
        let Some(new) = Keys::pressed(&text, ctrl, alt, shift, win) else {
            return;
        };
        global.set_recording(false);
        let old = Keys::parse(&global.get_keys());
        if global.get_on() && Some(new) != old && !register(Some(new)) {
            register(old);
            global.set_error(taken(new).into());
            return;
        }
        global.set_error("".into());
        global.set_keys(new.name().into());
        settings::save_shortcut(&new.name());
    });
    let weak = window.as_weak();
    global.on_switched(move |on| {
        let Some(window) = weak.upgrade() else { return };
        let global = window.global::<Shortcut>();
        let keys = Keys::parse(&global.get_keys());
        if on && !register(keys) {
            global.set_error(keys.map(taken).unwrap_or_default().into());
        } else {
            if !on {
                register(None);
            }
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
