//! Windows' light/dark setting for apps: `AppsUseLightTheme` under the user's Personalize key
//! (0 dark, 1 light), as Settings > Personalisation > Colours writes it.

use std::ptr::null_mut;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RRF_RT_REG_DWORD, RegCloseKey,
    RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
};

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

/// Calls `changed` on a background thread each time Windows switches between light and dark.
pub fn watch(changed: impl Fn(bool) + Send + 'static) {
    std::thread::spawn(move || {
        let name = wide(KEY);
        let mut key: HKEY = null_mut();
        // SAFETY: `name` is NUL-terminated; the key is only read and lives as long as the thread.
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, KEY_NOTIFY, &mut key) }
            != ERROR_SUCCESS
        {
            eprintln!("sebwatch: no Windows colour setting to follow");
            return;
        }
        let mut last = dark();
        // Blocks until any value under the key is written; other Personalize values wake it too.
        // SAFETY: `key` is open; synchronous, so no event handle.
        while unsafe { RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, null_mut(), 0) }
            == ERROR_SUCCESS
        {
            let now = dark();
            if now != last {
                last = now;
                changed(now);
            }
        }
        // SAFETY: opened above.
        unsafe { RegCloseKey(key) };
    });
}
