//! The frame's part only Windows needs (#121), through a subclass of winit's window:
//! - the Maximise button is Windows' own maximise button to Windows (`HTMAXBUTTON`), so hovering it
//!   or Win+Z opens Snap layouts on Windows 11. Windows then sends the button's pointer messages to
//!   the frame, not to Slint, so this tracks its hover, press and click.
//! - the system's shadow round Windows Light and Dark, which winit drops with the frame; none round
//!   SebChat, whose own hard shadow lies on the window's see-through margin.
//!
//! Moving, resizing, double clicks and the window menu go through winit as on Linux (frame.rs):
//! winit keeps the caption and sizing styles on a window without decorations, so Aero Snap,
//! Win+arrows and the minimum size are the system's.

use std::cell::Cell;
use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, Weak};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HTCLIENT, HTMAXBUTTON, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP,
    WM_NCMOUSELEAVE, WM_NCMOUSEMOVE,
};

use crate::{MainWindow, SetupWindow, Theme, WindowFrame};

thread_local! {
    static WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
    static COMPONENT: std::cell::RefCell<Weak<MainWindow>> = Default::default();
    static HOVER: Cell<bool> = const { Cell::new(false) };
    static PRESSED: Cell<bool> = const { Cell::new(false) };
}

pub fn decorate_setup(window: &SetupWindow) {
    let frame = window.global::<WindowFrame>();
    frame.on_system_shadow(|on| {
        if let Some(hwnd) = WINDOW.get() {
            shadow(hwnd, on);
        }
    });
    let weak = window.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let Ok(window) = component.window().winit_window().await else {
            return;
        };
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = handle.hwnd.get() as HWND;
        WINDOW.set(Some(hwnd));
        shadow(hwnd, !component.global::<Theme>().get_picnic());
    });
}

pub fn decorate(window: &MainWindow) {
    COMPONENT.set(window.as_weak());
    let frame = window.global::<WindowFrame>();
    // Theme changes; the theme at the start is the one there when the window exists.
    frame.on_system_shadow(|on| {
        if let Some(hwnd) = WINDOW.get() {
            shadow(hwnd, on);
        }
    });
    // winit makes the window once the event loop runs.
    let weak = window.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(component) = weak.upgrade() else {
            return;
        };
        let Ok(window) = component.window().winit_window().await else {
            return;
        };
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = handle.hwnd.get() as HWND;
        WINDOW.set(Some(hwnd));
        shadow(hwnd, !component.global::<Theme>().get_picnic());
        unsafe { SetWindowSubclass(hwnd, Some(subclass), 1, 0) };
    });
}

fn shadow(hwnd: HWND, on: bool) {
    // Any frame reaching into the window brings back DWM's shadow, and on Windows 11 its round
    // corners, which would cut SebChat's square shadow.
    let side = i32::from(on);
    let margins = MARGINS {
        cxLeftWidth: side,
        cxRightWidth: side,
        cyTopHeight: side,
        cyBottomHeight: side,
    };
    let corners = if on {
        DWMWCP_DEFAULT
    } else {
        DWMWCP_DONOTROUND
    };
    unsafe {
        DwmExtendFrameIntoClientArea(hwnd, &margins);
        // Fails on Windows 10, which has no round corners.
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const corners).cast(),
            size_of_val(&corners) as u32,
        );
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    let on_button = wparam == HTMAXBUTTON as WPARAM;
    match message {
        WM_NCHITTEST => {
            let hit = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            if hit == HTCLIENT as LRESULT && over_button(hwnd, lparam) {
                return HTMAXBUTTON as LRESULT;
            }
            return hit;
        }
        WM_NCMOUSEMOVE if on_button => {
            if !HOVER.get() {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_NONCLIENT,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&mut track) };
                show(true, PRESSED.get());
            }
            // Windows would draw its classic button.
            return 0;
        }
        WM_NCMOUSEMOVE | WM_NCMOUSELEAVE => show(false, false),
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if on_button => {
            show(true, true);
            return 0;
        }
        WM_NCLBUTTONUP if on_button => {
            if PRESSED.get() {
                show(true, false);
                later(|frame| frame.invoke_maximize());
            }
            return 0;
        }
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Whether the point (screen coordinates in `lparam`) is on the Maximise button.
fn over_button(hwnd: HWND, lparam: LPARAM) -> bool {
    let mut point = POINT {
        x: i32::from(lparam as u16 as i16),
        y: i32::from((lparam >> 16) as u16 as i16),
    };
    unsafe { ScreenToClient(hwnd, &mut point) };
    // Slint's scale factor is the window's DPI over 96.
    let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    let (x, y) = (point.x as f32 / scale, point.y as f32 / scale);
    // Plain values the button sets, so reading them is safe whatever Slint is doing below.
    let Some(component) = COMPONENT.with_borrow(Weak::upgrade) else {
        return false;
    };
    let frame = component.global::<WindowFrame>();
    let (left, top) = (frame.get_maximize_x(), frame.get_maximize_y());
    (left..left + frame.get_maximize_width()).contains(&x)
        && (top..top + frame.get_maximize_height()).contains(&y)
}

fn show(hover: bool, pressed: bool) {
    if (HOVER.get(), PRESSED.get()) == (hover, pressed) {
        return;
    }
    HOVER.set(hover);
    PRESSED.set(pressed);
    later(move |frame| {
        frame.set_maximize_hover(hover);
        frame.set_maximize_pressed(pressed);
    });
}

// Out of the window procedure: Slint may be on the stack below it.
fn later(act: impl FnOnce(&WindowFrame) + 'static) {
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(component) = COMPONENT.with_borrow(Weak::upgrade) {
            act(&component.global::<WindowFrame>());
        }
    });
}
