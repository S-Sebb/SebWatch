//! Windows' light/dark setting for apps: `AppsUseLightTheme` under the user's Personalize key
//! (0 dark, 1 light), as Settings > Personalisation > Colours writes it.

use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, WAIT_OBJECT_0};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RRF_RT_REG_DWORD, RegCloseKey,
    RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// Whether Windows prefers dark apps now; false where the value is missing (before Windows 10 1809).
pub fn dark() -> bool {
    let (key, value) = (wide(KEY), wide("AppsUseLightTheme"));
    let mut light = 1u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the names are NUL-terminated and `light` holds the DWORD asked for.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut light).cast(),
            &mut size,
        )
    };
    status == ERROR_SUCCESS && light == 0
}

/// Calls `changed` on a background thread with the setting, then each time Windows switches
/// between light and dark. The notification is armed before each read, so a switch between
/// `dark()` at startup and the watch, or between two reads, is never missed.
pub fn watch(changed: impl Fn(bool) + Send + 'static) {
    std::thread::spawn(move || {
        let name = wide(KEY);
        let mut key: HKEY = null_mut();
        // SAFETY: `name` is NUL-terminated; the key and event live as long as the thread.
        let event = unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, KEY_NOTIFY, &mut key)
                != ERROR_SUCCESS
            {
                eprintln!("sebwatch: no Windows colour setting to follow");
                return;
            }
            // Auto-reset: each wait takes one notification.
            CreateEventW(null(), 0, 0, null())
        };
        let mut last = None;
        // SAFETY: `key` and `event` are open; asynchronous, so the event signals a write to any
        // value under the key (other Personalize values wake it too).
        while !event.is_null()
            && unsafe { RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, event, 1) }
                == ERROR_SUCCESS
        {
            let now = dark();
            if last != Some(now) {
                last = Some(now);
                changed(now);
            }
            // SAFETY: as above; blocks while nothing changes.
            if unsafe { WaitForSingleObject(event, INFINITE) } != WAIT_OBJECT_0 {
                break;
            }
        }
        // SAFETY: opened above.
        unsafe {
            if !event.is_null() {
                CloseHandle(event);
            }
            RegCloseKey(key);
        }
    });
}
