//! Global shortcut chords (#120, #182): named as the ☰ menu shows them and the settings file
//! keeps them ("Win+Esc"), parsed from settings or Slint key events, and converted to Qt key codes
//! for KDE `KGlobalAccel` or Win32 `(MOD_*, VK_*)` for `RegisterHotKey`.

use slint::platform::Key;

/// Modifier keys held in a shortcut chord.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub meta: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Modifiers {
    pub const fn new(meta: bool, ctrl: bool, alt: bool, shift: bool) -> Self {
        Self {
            meta,
            ctrl,
            alt,
            shift,
        }
    }

    /// Global shortcuts require at least one of Win/Meta, Ctrl, or Alt so plain typing and
    /// Shift-typing are never hijacked from other apps.
    pub const fn has_primary(self) -> bool {
        self.meta || self.ctrl || self.alt
    }
}

/// A non-modifier key that can finish a global shortcut chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    /// `'A'..='Z'`
    Letter(u8),
    /// `'0'..='9'`
    Digit(u8),
    /// `1..=24` (`F1`..=`F24`)
    Function(u8),
    Escape,
    Tab,
    Space,
    Backspace,
    Return,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    /// Unshifted ASCII punctuation: `-`, `=`, `[`, `]`, `\`, `;`, `'`, `,`, `.`, `/`, `` ` ``.
    Punct(char),
}

/// A valid global shortcut chord: modifiers (with at least Win/Meta, Ctrl, or Alt) plus a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    pub modifiers: Modifiers,
    pub key: KeyCode,
}

/// The approved default (#111), and the fallback when another app already owns Win+Esc.
pub const DEFAULT: Keys = Keys {
    modifiers: Modifiers::new(true, false, false, false),
    key: KeyCode::Escape,
};
pub const FALLBACK: Keys = Keys {
    modifiers: Modifiers::new(false, true, true, false),
    key: KeyCode::Escape,
};

/// Qt modifier bitflags used by `QKeyCombination::toCombined()` / `KGlobalAccel`.
#[cfg(any(target_os = "linux", test))]
pub const QT_SHIFT: i32 = 0x0200_0000;
#[cfg(any(target_os = "linux", test))]
pub const QT_CTRL: i32 = 0x0400_0000;
#[cfg(any(target_os = "linux", test))]
pub const QT_ALT: i32 = 0x0800_0000;
#[cfg(any(target_os = "linux", test))]
pub const QT_META: i32 = 0x1000_0000;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_MASK: i32 = 0x01FF_FFFF;
#[cfg(any(target_os = "linux", test))]
const QT_KNOWN_MODS: i32 = QT_SHIFT | QT_CTRL | QT_ALT | QT_META;

/// Qt::Key_* constants for special keys.
#[cfg(any(target_os = "linux", test))]
const QT_KEY_ESCAPE: i32 = 0x0100_0000;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_TAB: i32 = 0x0100_0001;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_BACKTAB: i32 = 0x0100_0002;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_BACKSPACE: i32 = 0x0100_0003;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_RETURN: i32 = 0x0100_0004;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_ENTER: i32 = 0x0100_0005;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_INSERT: i32 = 0x0100_0006;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_DELETE: i32 = 0x0100_0007;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_HOME: i32 = 0x0100_0010;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_END: i32 = 0x0100_0011;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_LEFT: i32 = 0x0100_0012;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_UP: i32 = 0x0100_0013;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_RIGHT: i32 = 0x0100_0014;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_DOWN: i32 = 0x0100_0015;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_PAGE_UP: i32 = 0x0100_0016;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_PAGE_DOWN: i32 = 0x0100_0017;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_F1: i32 = 0x0100_0030;
#[cfg(any(target_os = "linux", test))]
const QT_KEY_SPACE: i32 = 0x20;

/// F1's character in Slint's key text; F2 to F24 follow it.
const SLINT_F1: u32 = 0xF704;

/// Named special keys: canonical key, display name, Slint key.
const NAMED: [(KeyCode, &str, Key); 15] = [
    (KeyCode::Escape, "Esc", Key::Escape),
    (KeyCode::Tab, "Tab", Key::Tab),
    (KeyCode::Space, "Space", Key::Space),
    (KeyCode::Backspace, "Backspace", Key::Backspace),
    (KeyCode::Return, "Return", Key::Return),
    (KeyCode::Insert, "Insert", Key::Insert),
    (KeyCode::Delete, "Delete", Key::Delete),
    (KeyCode::Home, "Home", Key::Home),
    (KeyCode::End, "End", Key::End),
    (KeyCode::PageUp, "PgUp", Key::PageUp),
    (KeyCode::PageDown, "PgDn", Key::PageDown),
    (KeyCode::Up, "Up", Key::UpArrow),
    (KeyCode::Down, "Down", Key::DownArrow),
    (KeyCode::Left, "Left", Key::LeftArrow),
    (KeyCode::Right, "Right", Key::RightArrow),
];

#[cfg(any(target_os = "linux", test))]
const QT_NAMED: [(KeyCode, i32); 15] = [
    (KeyCode::Escape, QT_KEY_ESCAPE),
    (KeyCode::Tab, QT_KEY_TAB),
    (KeyCode::Space, QT_KEY_SPACE),
    (KeyCode::Backspace, QT_KEY_BACKSPACE),
    (KeyCode::Return, QT_KEY_RETURN),
    (KeyCode::Insert, QT_KEY_INSERT),
    (KeyCode::Delete, QT_KEY_DELETE),
    (KeyCode::Home, QT_KEY_HOME),
    (KeyCode::End, QT_KEY_END),
    (KeyCode::PageUp, QT_KEY_PAGE_UP),
    (KeyCode::PageDown, QT_KEY_PAGE_DOWN),
    (KeyCode::Up, QT_KEY_UP),
    (KeyCode::Down, QT_KEY_DOWN),
    (KeyCode::Left, QT_KEY_LEFT),
    (KeyCode::Right, QT_KEY_RIGHT),
];

/// Unshifted ASCII punctuation characters accepted as shortcut keys.
const PUNCT: [char; 11] = ['-', '=', '[', ']', '\\', ';', '\'', ',', '.', '/', '`'];

/// Decodes a `VkKeyScanW` return value: returns the virtual key only when the character maps to an
/// unshifted key (high byte 0) on the active keyboard layout.
#[cfg(any(windows, test))]
fn decode_vk_key_scan(scanned: i16) -> Option<u16> {
    if scanned == -1 {
        return None;
    }
    let shift = ((scanned as u16) >> 8) & 0xFF;
    let vk = (scanned as u16) & 0xFF;
    (shift == 0 && vk != 0 && vk != 0xFF).then_some(vk)
}

/// Decodes a `MapVirtualKeyW(..., MAPVK_VK_TO_CHAR)` return value into a supported unshifted
/// punctuation key on the active keyboard layout, ignoring dead keys (high bit set).
#[cfg(any(windows, test))]
fn decode_map_vk_char(mapped: u32) -> Option<KeyCode> {
    if mapped == 0 || mapped & 0x8000_0000 != 0 {
        return None;
    }
    char::from_u32(mapped & 0xFFFF)
        .filter(|ch| PUNCT.contains(ch))
        .map(KeyCode::Punct)
}

impl KeyCode {
    pub fn name(self) -> String {
        match self {
            KeyCode::Letter(b) | KeyCode::Digit(b) => char::from(b).to_string(),
            KeyCode::Function(n) => format!("F{n}"),
            KeyCode::Punct(c) => c.to_string(),
            other => NAMED
                .iter()
                .find(|(k, ..)| *k == other)
                .map(|(_, name, ..)| (*name).to_string())
                .expect("every named KeyCode is in NAMED"),
        }
    }

    pub fn parse(name: &str) -> Option<KeyCode> {
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return match c {
                '0'..='9' => Some(KeyCode::Digit(c as u8)),
                'A'..='Z' => Some(KeyCode::Letter(c as u8)),
                'a'..='z' => Some(KeyCode::Letter(c.to_ascii_uppercase() as u8)),
                c if PUNCT.contains(&c) => Some(KeyCode::Punct(c)),
                _ => None,
            };
        }
        if let Some(rest) = name.strip_prefix('F').or_else(|| name.strip_prefix('f'))
            && let Ok(n) = rest.parse::<u8>()
            && (1..=24).contains(&n)
            && !rest.starts_with('0')
        {
            return Some(KeyCode::Function(n));
        }
        if let Some((key, ..)) = NAMED.iter().find(|(_, n, ..)| n.eq_ignore_ascii_case(name)) {
            return Some(*key);
        }
        match name.to_ascii_lowercase().as_str() {
            "escape" => Some(KeyCode::Escape),
            "pageup" => Some(KeyCode::PageUp),
            "pagedown" => Some(KeyCode::PageDown),
            "enter" => Some(KeyCode::Return),
            _ => None,
        }
    }

    pub fn from_slint(text: &str) -> Option<KeyCode> {
        let mut chars = text.chars();
        let (c, None) = (chars.next()?, chars.next()) else {
            return None;
        };
        if c == char::from(Key::Backtab) {
            return Some(KeyCode::Tab);
        }
        if let Some((key, ..)) = NAMED.iter().find(|(.., slint)| char::from(*slint) == c) {
            return Some(*key);
        }
        match c.to_ascii_uppercase() {
            c @ '0'..='9' => Some(KeyCode::Digit(c as u8)),
            c @ 'A'..='Z' => Some(KeyCode::Letter(c as u8)),
            c if (SLINT_F1..SLINT_F1 + 24).contains(&(c as u32)) => {
                Some(KeyCode::Function((c as u32 - SLINT_F1 + 1) as u8))
            }
            c if PUNCT.contains(&c) => Some(KeyCode::Punct(c)),
            _ => None,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn to_qt(self) -> i32 {
        match self {
            KeyCode::Letter(b) | KeyCode::Digit(b) => i32::from(b),
            KeyCode::Function(n) => QT_KEY_F1 + i32::from(n - 1),
            KeyCode::Punct(c) => c as i32,
            other => QT_NAMED
                .iter()
                .find(|(k, _)| *k == other)
                .map(|(_, qt)| *qt)
                .expect("every named KeyCode is in QT_NAMED"),
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn from_qt(code: i32) -> Option<KeyCode> {
        match code {
            0x30..=0x39 => Some(KeyCode::Digit(code as u8)),
            0x41..=0x5A => Some(KeyCode::Letter(code as u8)),
            c if (QT_KEY_F1..QT_KEY_F1 + 24).contains(&c) => {
                Some(KeyCode::Function((c - QT_KEY_F1 + 1) as u8))
            }
            QT_KEY_BACKTAB => Some(KeyCode::Tab),
            QT_KEY_ENTER => Some(KeyCode::Return),
            c => QT_NAMED
                .iter()
                .find(|(_, qt)| *qt == c)
                .map(|(key, _)| *key)
                .or_else(|| {
                    u32::try_from(c)
                        .ok()
                        .and_then(char::from_u32)
                        .filter(|ch| PUNCT.contains(ch))
                        .map(KeyCode::Punct)
                }),
        }
    }

    #[cfg(windows)]
    pub fn to_win32_vk(self) -> Option<u16> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LEFT,
            VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP, VkKeyScanW,
        };
        match self {
            KeyCode::Letter(b) | KeyCode::Digit(b) => Some(u16::from(b)),
            KeyCode::Function(n) => Some(VK_F1 + u16::from(n - 1)),
            KeyCode::Escape => Some(VK_ESCAPE),
            KeyCode::Tab => Some(VK_TAB),
            KeyCode::Space => Some(VK_SPACE),
            KeyCode::Backspace => Some(VK_BACK),
            KeyCode::Return => Some(VK_RETURN),
            KeyCode::Insert => Some(VK_INSERT),
            KeyCode::Delete => Some(VK_DELETE),
            KeyCode::Home => Some(VK_HOME),
            KeyCode::End => Some(VK_END),
            KeyCode::PageUp => Some(VK_PRIOR),
            KeyCode::PageDown => Some(VK_NEXT),
            KeyCode::Up => Some(VK_UP),
            KeyCode::Down => Some(VK_DOWN),
            KeyCode::Left => Some(VK_LEFT),
            KeyCode::Right => Some(VK_RIGHT),
            KeyCode::Punct(c) => {
                // SAFETY: `VkKeyScanW` takes any UTF-16 code unit and reads the active layout.
                let scanned = unsafe { VkKeyScanW(c as u16) };
                decode_vk_key_scan(scanned)
            }
        }
    }

    #[cfg(windows)]
    pub fn from_win32_vk(vk: u16) -> Option<KeyCode> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MAPVK_VK_TO_CHAR, MapVirtualKeyW, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
            VK_F1, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE,
            VK_TAB, VK_UP,
        };
        match vk {
            0x30..=0x39 => Some(KeyCode::Digit(vk as u8)),
            0x41..=0x5A => Some(KeyCode::Letter(vk as u8)),
            k if (VK_F1..VK_F1 + 24).contains(&k) => Some(KeyCode::Function((k - VK_F1 + 1) as u8)),
            VK_ESCAPE => Some(KeyCode::Escape),
            VK_TAB => Some(KeyCode::Tab),
            VK_SPACE => Some(KeyCode::Space),
            VK_BACK => Some(KeyCode::Backspace),
            VK_RETURN => Some(KeyCode::Return),
            VK_INSERT => Some(KeyCode::Insert),
            VK_DELETE => Some(KeyCode::Delete),
            VK_HOME => Some(KeyCode::Home),
            VK_END => Some(KeyCode::End),
            VK_PRIOR => Some(KeyCode::PageUp),
            VK_NEXT => Some(KeyCode::PageDown),
            VK_UP => Some(KeyCode::Up),
            VK_DOWN => Some(KeyCode::Down),
            VK_LEFT => Some(KeyCode::Left),
            VK_RIGHT => Some(KeyCode::Right),
            _ => {
                // SAFETY: `MapVirtualKeyW` translates any virtual-key code using the active layout.
                let mapped = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_CHAR) };
                decode_map_vk_char(mapped)
            }
        }
    }
}

impl Keys {
    /// Canonical display/settings name, e.g. `"Win+Esc"` or `"Ctrl+Alt+M"`.
    pub fn name(self) -> String {
        let mut parts = Vec::with_capacity(5);
        if self.modifiers.meta {
            parts.push("Win".to_string());
        }
        if self.modifiers.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.alt {
            parts.push("Alt".to_string());
        }
        if self.modifiers.shift {
            parts.push("Shift".to_string());
        }
        parts.push(self.key.name());
        parts.join("+")
    }

    /// Parses a shortcut name such as `"Win+Esc"`, `"Meta+Esc"`, `"Super+Esc"`, or `"Ctrl+Alt+M"`.
    pub fn parse(name: &str) -> Option<Keys> {
        let (mods, key) = name.rsplit_once('+')?;
        let mut modifiers = Modifiers::default();
        for part in mods.split('+') {
            match part.to_ascii_lowercase().as_str() {
                "win" | "meta" | "super" => modifiers.meta = true,
                "ctrl" | "control" => modifiers.ctrl = true,
                "alt" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                _ => return None,
            }
        }
        let key = KeyCode::parse(key)?;
        Self::usable(Keys { modifiers, key })
    }

    /// The keys a key press in the window stands for: Slint's key text and the modifiers held.
    /// None for a key without a name here or without Ctrl, Alt or Win, which would take the key
    /// from every other app.
    pub fn pressed(text: &str, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<Keys> {
        let key = KeyCode::from_slint(text)?;
        #[cfg(windows)]
        key.to_win32_vk()?;
        let modifiers = Modifiers::new(win, ctrl, alt, shift);
        Self::usable(Keys { modifiers, key })
    }

    pub fn usable(self) -> Option<Keys> {
        self.modifiers.has_primary().then_some(self)
    }

    /// Combined Qt key code (`Qt::META | Qt::CTRL | ... | Qt::Key_*`) for `KGlobalAccel`.
    #[cfg(any(target_os = "linux", test))]
    pub fn to_qt(self) -> i32 {
        let mut mods = 0;
        if self.modifiers.shift {
            mods |= QT_SHIFT;
        }
        if self.modifiers.ctrl {
            mods |= QT_CTRL;
        }
        if self.modifiers.alt {
            mods |= QT_ALT;
        }
        if self.modifiers.meta {
            mods |= QT_META;
        }
        let key = if self.modifiers.shift && self.key == KeyCode::Tab {
            QT_KEY_BACKTAB
        } else {
            self.key.to_qt()
        };
        mods | key
    }

    /// Parses a combined Qt key code returned by `KGlobalAccel` back into `Keys`.
    #[cfg(any(target_os = "linux", test))]
    pub fn from_qt(code: i32) -> Option<Keys> {
        let mods = code & !QT_KEY_MASK;
        if mods & !QT_KNOWN_MODS != 0 {
            return None;
        }
        let key = KeyCode::from_qt(code & QT_KEY_MASK)?;
        let modifiers = Modifiers::new(
            mods & QT_META != 0,
            mods & QT_CTRL != 0,
            mods & QT_ALT != 0,
            mods & QT_SHIFT != 0,
        );
        Self::usable(Keys { modifiers, key })
    }

    /// Win32 `(MOD_*, VK_*)` pair for `RegisterHotKey`, or `None` if a punctuation key has no
    /// unshifted virtual key on the active keyboard layout.
    #[cfg(windows)]
    pub fn to_win32(self) -> Option<(u32, u16)> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
        };
        let vk = self.key.to_win32_vk()?;
        let mut mods = 0;
        if self.modifiers.meta {
            mods |= MOD_WIN;
        }
        if self.modifiers.ctrl {
            mods |= MOD_CONTROL;
        }
        if self.modifiers.alt {
            mods |= MOD_ALT;
        }
        if self.modifiers.shift {
            mods |= MOD_SHIFT;
        }
        Some((mods, vk))
    }
}

/// The keys to show and whether they are registered: the saved ones if the user chose any, else
/// the default, or the fallback where another app has the default. At start and when the shortcut
/// is turned on.
#[cfg(any(windows, test))]
pub fn pick(saved: Option<Keys>, mut register: impl FnMut(Keys) -> bool) -> (Keys, bool) {
    match saved {
        Some(keys) => (keys, register(keys)),
        None if register(DEFAULT) => (DEFAULT, true),
        None => (FALLBACK, register(FALLBACK)),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT, FALLBACK, KeyCode, Keys, Modifiers, QT_ALT, QT_CTRL, QT_META, QT_SHIFT, pick,
    };

    #[test]
    fn names_read_back_as_the_same_keys() {
        assert_eq!(DEFAULT.name(), "Win+Esc");
        assert_eq!(FALLBACK.name(), "Ctrl+Alt+Esc");
        for name in [
            "Win+Esc",
            "Ctrl+Alt+Esc",
            "Win+Ctrl+Shift+F12",
            "Alt+PgDn",
            "Ctrl+7",
            "Ctrl+Alt+Tab",
            "Win+Space",
            "Ctrl+Alt+Backspace",
            "Ctrl+Return",
            "Alt+Insert",
            "Ctrl+Delete",
            "Alt+Home",
            "Alt+End",
            "Ctrl+PgUp",
            "Ctrl+Up",
            "Ctrl+Down",
            "Ctrl+Left",
            "Ctrl+Right",
            "Ctrl+Alt+-",
            "Ctrl+=",
            "Alt+[",
            "Alt+]",
            "Ctrl+\\",
            "Ctrl+;",
            "Ctrl+'",
            "Ctrl+,",
            "Ctrl+.",
            "Ctrl+/",
            "Ctrl+`",
        ] {
            assert_eq!(
                Keys::parse(name).map(Keys::name).as_deref(),
                Some(name),
                "{name}"
            );
        }
        for name in [
            "",
            "Esc",
            "Shift+A",
            "Ctrl+",
            "Hyper+A",
            "Ctrl+Nope",
            "Ctrl+F0",
            "Ctrl+F25",
            "Ctrl+!",
        ] {
            assert_eq!(Keys::parse(name), None, "{name}");
        }
    }

    #[test]
    fn meta_and_super_aliases_parse_to_win() {
        assert_eq!(Keys::parse("Meta+Esc"), Some(DEFAULT));
        assert_eq!(Keys::parse("Super+Esc"), Some(DEFAULT));
        assert_eq!(Keys::parse("meta+escape"), Some(DEFAULT));
        assert_eq!(
            Keys::parse("super+alt+pagedown"),
            Keys::parse("Win+Alt+PgDn")
        );
        assert_eq!(Keys::parse("Ctrl+Enter"), Keys::parse("Ctrl+Return"));
        assert_eq!(
            Keys::parse("Ctrl+Alt+BackSpace"),
            Keys::parse("Ctrl+Alt+Backspace")
        );
    }

    #[test]
    fn key_presses_need_ctrl_alt_or_win() {
        let name = |text: &str, ctrl, alt, shift, win| {
            Keys::pressed(text, ctrl, alt, shift, win).map(Keys::name)
        };
        assert_eq!(
            name("\u{1b}", false, false, false, true).as_deref(),
            Some("Win+Esc")
        );
        assert_eq!(
            name("s", true, false, true, false).as_deref(),
            Some("Ctrl+Shift+S")
        );
        assert_eq!(
            name("\u{F70F}", false, true, false, false).as_deref(),
            Some("Alt+F12")
        );
        assert_eq!(
            name("\u{0008}", true, true, false, false).as_deref(),
            Some("Ctrl+Alt+Backspace")
        );
        assert_eq!(
            name("\u{0019}", true, false, true, false).as_deref(),
            Some("Ctrl+Shift+Tab")
        );
        assert_eq!(
            name("-", true, true, false, false).as_deref(),
            Some("Ctrl+Alt+-")
        );
        // Bare keys and Shift-only chords are ignored so recording waits for a valid chord.
        assert_eq!(name("\u{0008}", false, false, false, false), None);
        assert_eq!(name("a", false, false, true, false), None);
        assert_eq!(name("\u{F704}", false, false, false, false), None);
        // Keys named by the layout (here Shift+1) aren't offered.
        assert_eq!(name("!", true, false, true, false), None);
    }

    #[test]
    fn qt_keycodes_match_kglobalaccel_and_round_trip() {
        // Meta+Esc: Qt::META | Qt::Key_Escape == 285212672
        assert_eq!(DEFAULT.to_qt(), QT_META | 0x0100_0000);
        assert_eq!(DEFAULT.to_qt(), 285_212_672);
        assert_eq!(Keys::from_qt(285_212_672), Some(DEFAULT));

        // Ctrl+Shift+Esc
        let ctrl_shift_esc = Keys::parse("Ctrl+Shift+Esc").unwrap();
        assert_eq!(ctrl_shift_esc.to_qt(), QT_CTRL | QT_SHIFT | 0x0100_0000);
        assert_eq!(Keys::from_qt(ctrl_shift_esc.to_qt()), Some(ctrl_shift_esc));

        // Ctrl+Alt+M
        let ctrl_alt_m = Keys::parse("Ctrl+Alt+M").unwrap();
        assert_eq!(ctrl_alt_m.to_qt(), QT_CTRL | QT_ALT | i32::from(b'M'));
        assert_eq!(Keys::from_qt(ctrl_alt_m.to_qt()), Some(ctrl_alt_m));

        // Alt+F1 and Win+F12
        let alt_f1 = Keys::parse("Alt+F1").unwrap();
        assert_eq!(alt_f1.to_qt(), QT_ALT | 0x0100_0030);
        assert_eq!(Keys::from_qt(alt_f1.to_qt()), Some(alt_f1));

        let win_f12 = Keys::parse("Win+F12").unwrap();
        assert_eq!(win_f12.to_qt(), QT_META | 0x0100_003B);
        assert_eq!(Keys::from_qt(win_f12.to_qt()), Some(win_f12));

        // Special keys, arrows, and punctuation all round-trip.
        for name in [
            "Ctrl+Tab",
            "Alt+Space",
            "Ctrl+Alt+Backspace",
            "Win+Return",
            "Ctrl+Insert",
            "Ctrl+Delete",
            "Alt+Home",
            "Alt+End",
            "Ctrl+PgUp",
            "Ctrl+PgDn",
            "Alt+Left",
            "Alt+Up",
            "Alt+Right",
            "Alt+Down",
            "Ctrl+`",
            "Ctrl+-",
            "Ctrl+=",
            "Ctrl+[",
            "Ctrl+]",
            "Ctrl+\\",
            "Ctrl+;",
            "Ctrl+'",
            "Ctrl+,",
            "Ctrl+.",
            "Ctrl+/",
        ] {
            let keys = Keys::parse(name).unwrap();
            assert_eq!(Keys::from_qt(keys.to_qt()), Some(keys), "{name}");
        }

        // Shift+Tab emits Qt::Key_Backtab (0x0100_0002), while plain Ctrl+Tab emits Qt::Key_Tab.
        let ctrl_shift_tab = Keys::parse("Ctrl+Shift+Tab").unwrap();
        assert_eq!(ctrl_shift_tab.to_qt(), QT_CTRL | QT_SHIFT | 0x0100_0002);
        assert_eq!(Keys::from_qt(ctrl_shift_tab.to_qt()), Some(ctrl_shift_tab));
        assert_eq!(
            Keys::parse("Ctrl+Tab").unwrap().to_qt(),
            QT_CTRL | 0x0100_0001
        );
        assert_eq!(
            Keys::from_qt(QT_CTRL | QT_SHIFT | 0x0100_0001),
            Some(ctrl_shift_tab)
        );
        assert_eq!(
            Keys::from_qt(QT_CTRL | 0x0100_0005),
            Keys::parse("Ctrl+Return")
        );

        // Bare keys, Shift-only, and unknown modifier bits (like Qt::KeypadModifier) return None.
        assert_eq!(Keys::from_qt(0x0100_0000), None);
        assert_eq!(Keys::from_qt(QT_SHIFT | i32::from(b'A')), None);
        assert_eq!(Keys::from_qt(0x2000_0000 | QT_CTRL | i32::from(b'A')), None);

        // Verify direct construction.
        let direct = Keys {
            modifiers: Modifiers::new(false, true, true, false),
            key: KeyCode::Letter(b'M'),
        };
        assert_eq!(direct, ctrl_alt_m);
    }

    #[test]
    fn win32_layout_punctuation_decoders_require_unshifted_non_dead_keys() {
        use super::{decode_map_vk_char, decode_vk_key_scan};

        // Unshifted OEM key on active layout (high byte 0).
        assert_eq!(decode_vk_key_scan(0x00BD), Some(0xBD));
        // Shifted key (e.g. '/' via Shift+7 on German QWERTZ, high byte 1) or AltGr (6): rejected.
        assert_eq!(decode_vk_key_scan(0x0137), None);
        assert_eq!(decode_vk_key_scan(0x0651), None);
        // Unmapped character (-1) or 0xFF low byte: rejected.
        assert_eq!(decode_vk_key_scan(-1), None);
        assert_eq!(decode_vk_key_scan(0x00FF), None);

        // MapVirtualKeyW unshifted punctuation vs dead key vs non-punctuation.
        assert_eq!(
            decode_map_vk_char(u32::from(b'-')),
            Some(KeyCode::Punct('-'))
        );
        assert_eq!(
            decode_map_vk_char(u32::from(b'/')),
            Some(KeyCode::Punct('/'))
        );
        assert_eq!(decode_map_vk_char(0x8000_0000 | u32::from(b'`')), None);
        assert_eq!(decode_map_vk_char(0), None);
        assert_eq!(decode_map_vk_char(u32::from(b'!')), None);
    }

    #[test]
    fn the_default_falls_back_but_saved_keys_stay() {
        let ctrl_alt_f9 = Keys::parse("Ctrl+Alt+F9");
        // Win+Esc another app's: Ctrl+Alt+Esc, whether at start or once turned on.
        assert_eq!(pick(None, |k| k != DEFAULT), (FALLBACK, true));
        assert_eq!(pick(None, |_| true), (DEFAULT, true));
        assert_eq!(pick(None, |_| false), (FALLBACK, false));
        // Keys the user chose are kept, taken or not; nothing else is tried.
        let mut tried = Vec::new();
        let picked = pick(ctrl_alt_f9, |k| {
            tried.push(k);
            false
        });
        assert_eq!(picked, (ctrl_alt_f9.unwrap(), false));
        assert_eq!(tried, [ctrl_alt_f9.unwrap()]);
    }
}
