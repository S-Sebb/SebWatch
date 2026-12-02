//! One SebWatch at a time and its global shortcut (#120). The running one owns a named mutex and
//! a message-only window, which keeps the main window's handle; a second start finds that window,
//! lets the first take the foreground, posts it a message to raise its window and exits once that
//! main window is in front. The shortcut is
//! a hotkey of the same window. The menu records new keys from its own key events; meanwhile a
//! timer polls the keys held down, and a chord held that never arrived was another app's hotkey.

use std::cell::{Cell, RefCell};
use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Timer, TimerMode, Weak};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW,
    GWLP_USERDATA, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId,
    HWND_MESSAGE, IsIconic, IsWindowVisible, MB_ICONERROR, MB_OK, MSG, MessageBoxW, PostMessageW,
    RegisterClassW, SW_SHOWNORMAL, SendMessageW, SetWindowLongPtrW, WM_APP, WM_HOTKEY, WNDCLASSW,
};

use super::shortcut::{self, Keys, Watch};
use crate::i18n;
use crate::{MainWindow, Shortcut, settings};

/// The mutex, per session as the D-Bus name is on Linux, and the listening window's class.
const NAME: &str = "Local\\io.github.S_Sebb.SebWatch";
const CLASS: &str = "io.github.S_Sebb.SebWatch";
/// Posted by a second start.
const RAISE: u32 = WM_APP;
/// Sent by the window's thread: register the keys in (WPARAM, LPARAM), or none for key 0.
const SET_KEYS: u32 = WM_APP + 1;
const HOTKEY: i32 = 1;
/// How often the keys held are polled while recording.
const POLL: Duration = Duration::from_millis(30);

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
    /// The poll of the keys held while recording, and what it saw, on the UI thread.
    static POLLING: Timer = Timer::default();
    static WATCH: RefCell<Watch> = RefCell::default();
    /// Last Shortcut error, re-translated on live language switch.
    static LAST_ERROR: RefCell<Option<(Keys, RegisterError)>> = const { RefCell::new(None) };
}

/// Re-renders Shortcut section strings after a live language change.
pub fn refresh_language(window: &MainWindow) {
    LAST_ERROR.with_borrow(|err| {
        if let Some((keys, kind)) = err {
            window
                .global::<Shortcut>()
                .set_error(register_error_message(*keys, *kind).into());
        }
    });
}

/// Whether this is the only SebWatch running. If another one runs, its window is raised and this
/// returns false. One that is exiting may hold the mutex with its window gone or hidden: then
/// this lets go of the mutex and tries again, for up to 10 s, so this start isn't lost.
pub fn first_instance() -> bool {
    let name = wide(NAME);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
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
        let raised = raise_running(deadline);
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe { CloseHandle(mutex) };
        if raised {
            return false;
        }
        std::thread::sleep(
            Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
        );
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

/// Lets the running SebWatch take the foreground and asks it to raise its window; true once its
/// main window (the handle its listening window keeps) is in front, shown and restored, within 2 s
/// and before `deadline`. False while it has no listener or main window yet (starting, or a
/// startup error's dialog) or its window doesn't come to the front (hidden while exiting).
fn raise_running(deadline: Instant) -> bool {
    let class = wide(CLASS);
    // SAFETY: plain Win32 calls with a NUL-terminated class name and local out values.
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
        let mut running = 0;
        GetWindowThreadProcessId(window, &mut running);
        AllowSetForegroundWindow(running);
        if PostMessageW(window, RAISE, 0, 0) == 0 {
            return false;
        }
        let until = deadline.min(Instant::now() + Duration::from_secs(2));
        while Instant::now() < until {
            let main = GetWindowLongPtrW(window, GWLP_USERDATA) as HWND;
            if !main.is_null()
                && GetForegroundWindow() == main
                && IsWindowVisible(main) != 0
                && IsIconic(main) == 0
            {
                return true;
            }
            std::thread::sleep(
                Duration::from_millis(50).min(until.saturating_duration_since(Instant::now())),
            );
        }
        false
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
    // The main window exists once the event loop runs: its handle for a second start to check.
    let weak = window.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(window) = weak.upgrade() {
            publish(&window);
        }
    });
    // Recording ends when SebWatch loses the front (Alt+Tab, a click elsewhere), as with Escape:
    // chords pressed for other apps after aren't named as taken. (Closing ends it in main.rs.)
    let weak = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        // The menu is drawn inside the main window, so it losing focus means SebWatch did.
        if matches!(event, WindowEvent::Focused(false))
            && let Some(window) = weak.upgrade()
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

/// Whether each key is down now, anywhere: the poll's view of the keyboard.
fn down(key: u16) -> bool {
    // SAFETY: a plain Win32 call; the high bit is set while the key is down.
    unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}

/// Polls the keys held while the menu records (`Watch`): a chord held that never arrived as a key
/// event is named as taken, unless it is SebWatch's own shortcut, which raised the window instead.
fn poll_keys(window: &MainWindow, on: bool) {
    POLLING.with(|timer| {
        if !on {
            timer.stop();
            return;
        }
        let weak = window.as_weak();
        WATCH.set(Watch::new(down));
        timer.start(TimerMode::Repeated, POLL, move || {
            let Some(window) = weak.upgrade() else { return };
            let global = window.global::<Shortcut>();
            // Recording ended elsewhere (a key event, closing the window).
            if !global.get_recording() {
                POLLING.with(Timer::stop);
                return;
            }
            let Some(chord) = WATCH.with_borrow_mut(|watch| watch.poll(down)) else {
                return;
            };
            if global.get_on() && Keys::parse(&global.get_keys()) == Some(chord) {
                take(&window, chord);
            } else {
                stop_recording(&global);
                LAST_ERROR.set(Some((chord, RegisterError::Taken)));
                global.set_error(taken(chord).into());
            }
        });
    });
}

/// Keeps the main window's handle in the listening window, where a second start reads it.
fn publish(window: &MainWindow) {
    let main = window.window().with_winit_window(|window| {
        match window.window_handle().map(|handle| handle.as_raw()) {
            Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
            _ => 0,
        }
    });
    // SAFETY: the listening window lives until exit; its user data is only this handle.
    unsafe { SetWindowLongPtrW(LISTENER.get(), GWLP_USERDATA, main.unwrap_or(0)) };
}

/// Restores and activates the main window.
fn raise(window: MainWindow) {
    publish(&window);
    window.window().with_winit_window(|window| {
        window.set_minimized(false);
        window.focus_window();
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegisterError {
    Taken,
    UnsupportedOnLayout,
}

fn register_error_message(keys: Keys, error: RegisterError) -> String {
    match error {
        RegisterError::Taken => taken(keys),
        RegisterError::UnsupportedOnLayout => i18n::shortcut_unavailable_layout(&keys.name()),
    }
}

/// Registers `keys` as the shortcut in place of the one before; None unregisters it.
fn register(keys: Option<Keys>) -> Result<(), RegisterError> {
    let (modifiers, key) = match keys {
        None => (0, 0),
        Some(keys) => keys.to_win32().ok_or(RegisterError::UnsupportedOnLayout)?,
    };
    // SAFETY: the listening window lives until exit; its thread answers the message.
    let ok =
        unsafe { SendMessageW(LISTENER.get(), SET_KEYS, modifiers as WPARAM, key as LPARAM) != 0 };
    ok.then_some(()).ok_or(RegisterError::Taken)
}

fn taken(keys: Keys) -> String {
    i18n::shortcut_taken_windows(&keys.name())
}

/// Ends recording, as Escape, closing the menu and losing the front do.
fn stop_recording(global: &Shortcut) {
    global.set_recording(false);
    POLLING.with(Timer::stop);
}

/// The keys saved in the settings, if any.
fn saved() -> Option<Keys> {
    settings::shortcut().as_deref().and_then(Keys::parse)
}

/// The keys to show and, with the shortcut on, registered: `shortcut::pick`'s.
fn turn_on(global: &Shortcut) {
    let mut last_error = RegisterError::Taken;
    let (keys, registered) = shortcut::pick(saved(), |keys| match register(Some(keys)) {
        Ok(()) => true,
        Err(error) => {
            last_error = error;
            false
        }
    });
    global.set_keys(keys.name().into());
    LAST_ERROR.set((!registered).then_some((keys, last_error)));
    global.set_error(
        if registered {
            String::new()
        } else {
            register_error_message(keys, last_error)
        }
        .into(),
    );
}

/// New keys from the menu: registered in place of the old ones (with the shortcut on) and saved,
/// or named as taken / unavailable on this layout.
fn take(window: &MainWindow, new: Keys) {
    let global = window.global::<Shortcut>();
    if !global.get_recording() {
        return;
    }
    stop_recording(&global);
    let old = Keys::parse(&global.get_keys());
    if global.get_on()
        && Some(new) != old
        && let Err(error) = register(Some(new))
    {
        if error == RegisterError::Taken {
            let _ = register(old);
        }
        LAST_ERROR.set(Some((new, error)));
        global.set_error(register_error_message(new, error).into());
        return;
    }
    LAST_ERROR.set(None);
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

    let weak = window.as_weak();
    global.on_record(move |on| {
        if let Some(window) = weak.upgrade() {
            poll_keys(&window, on);
        }
    });
    let weak = window.as_weak();
    global.on_pressed(move |text, ctrl, alt, shift, win| {
        // Usable or not, the keys held arrived here: no other app took them.
        WATCH.with_borrow_mut(Watch::heard);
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
            let _ = register(None);
            LAST_ERROR.set(None);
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

/// Opens `url` in the user's default browser.
pub fn open_url(url: &str) {
    let open = wide("open");
    let target = wide(url);
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            open.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result as isize) <= 32 {
        eprintln!(
            "sebwatch: can't open {url} (ShellExecuteW returned {})",
            result as isize
        );
    }
}

/// Probes whether `keys` can currently be registered as a Win32 global hotkey without keeping it.
pub fn setup_probe_shortcut(keys: Keys) -> Result<(), String> {
    let (mods, vk) = keys
        .to_win32()
        .ok_or_else(|| i18n::shortcut_unavailable_layout(&keys.name()))?;
    const PROBE_ID: i32 = 0x5EB1;
    // SAFETY: NULL hWnd registers a thread-local hotkey that we immediately unregister on success.
    let ok = unsafe {
        RegisterHotKey(
            std::ptr::null_mut(),
            PROBE_ID,
            mods | MOD_NOREPEAT,
            u32::from(vk),
        )
    };
    if ok != 0 {
        // SAFETY: unregistering the hotkey just registered with the same NULL hWnd and ID.
        unsafe { UnregisterHotKey(std::ptr::null_mut(), PROBE_ID) };
        Ok(())
    } else {
        Err(taken(keys))
    }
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
