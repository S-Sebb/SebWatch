use std::io;

use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

/// True: every start runs on its own for now.
pub fn first_instance() -> bool {
    true
}

pub fn release() {}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "not on Windows yet")
}

pub fn bind_win_esc() -> io::Result<()> {
    Err(unsupported())
}

pub fn unbind_win_esc() -> io::Result<()> {
    Err(unsupported())
}

/// A start that failed: started from Explorer, there is no stderr to read it on.
pub fn fatal(error: &str) {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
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
