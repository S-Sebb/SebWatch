//! The keys of SebWatch's global shortcut (#120): named as the ☰ menu shows them and the settings
//! file keeps them ("Win+Esc"), and turned into what `RegisterHotKey` takes.

use slint::platform::Key;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1,
    VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SPACE, VK_UP,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    /// `MOD_*` flags.
    pub modifiers: u32,
    /// A virtual-key code.
    pub key: u16,
}

/// The approved default (#111), and the one taken when Windows won't give an app Win+Esc.
pub const DEFAULT: Keys = Keys {
    modifiers: MOD_WIN,
    key: VK_ESCAPE,
};
pub const FALLBACK: Keys = Keys {
    modifiers: MOD_CONTROL | MOD_ALT,
    key: VK_ESCAPE,
};

/// In the order Windows names them.
const MODIFIERS: [(u32, &str); 4] = [
    (MOD_WIN, "Win"),
    (MOD_CONTROL, "Ctrl"),
    (MOD_ALT, "Alt"),
    (MOD_SHIFT, "Shift"),
];

/// The keys besides letters, digits and F1 to F24: virtual key, name, Slint's key.
const NAMED: [(u16, &str, Key); 12] = [
    (VK_ESCAPE, "Esc", Key::Escape),
    (VK_SPACE, "Space", Key::Space),
    (VK_INSERT, "Insert", Key::Insert),
    (VK_DELETE, "Delete", Key::Delete),
    (VK_HOME, "Home", Key::Home),
    (VK_END, "End", Key::End),
    (VK_PRIOR, "PgUp", Key::PageUp),
    (VK_NEXT, "PgDn", Key::PageDown),
    (VK_UP, "Up", Key::UpArrow),
    (VK_DOWN, "Down", Key::DownArrow),
    (VK_LEFT, "Left", Key::LeftArrow),
    (VK_RIGHT, "Right", Key::RightArrow),
];

/// F1's character in Slint's key text; F2 to F24 follow it.
const SLINT_F1: u32 = 0xF704;

fn key_name(key: u16) -> Option<String> {
    match key {
        0x30..=0x39 | 0x41..=0x5A => Some(char::from(key as u8).to_string()),
        k if (VK_F1..VK_F1 + 24).contains(&k) => Some(format!("F{}", k - VK_F1 + 1)),
        k => NAMED
            .iter()
            .find(|(vk, ..)| *vk == k)
            .map(|(_, name, _)| (*name).to_string()),
    }
}

impl Keys {
    pub fn name(self) -> String {
        let mut parts: Vec<String> = MODIFIERS
            .iter()
            .filter(|(flag, _)| self.modifiers & flag != 0)
            .map(|(_, name)| (*name).to_string())
            .collect();
        parts.extend(key_name(self.key));
        parts.join("+")
    }

    /// The keys a name from `name` stands for; None for anything else.
    pub fn parse(name: &str) -> Option<Keys> {
        let (mods, key) = name.rsplit_once('+')?;
        let mut modifiers = 0;
        for part in mods.split('+') {
            modifiers |= MODIFIERS.iter().find(|(_, n)| *n == part)?.0;
        }
        let key = (1..=0xFE).find(|&k| key_name(k).as_deref() == Some(key))?;
        Self::usable(Keys { modifiers, key })
    }

    /// The keys a key press in the window stands for: Slint's key text and the modifiers held.
    /// None for a key without a name here or without Ctrl, Alt or Win, which would take the key
    /// from every other app.
    pub fn pressed(text: &str, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<Keys> {
        let mut chars = text.chars();
        let (c, None) = (chars.next()?, chars.next()) else {
            return None;
        };
        let key = match c.to_ascii_uppercase() {
            c @ ('0'..='9' | 'A'..='Z') => c as u16,
            c if (SLINT_F1..SLINT_F1 + 24).contains(&(c as u32)) => {
                VK_F1 + (c as u32 - SLINT_F1) as u16
            }
            c => NAMED.iter().find(|(.., k)| char::from(*k) == c)?.0,
        };
        let modifiers = [
            (ctrl, MOD_CONTROL),
            (alt, MOD_ALT),
            (shift, MOD_SHIFT),
            (win, MOD_WIN),
        ]
        .iter()
        .filter(|(held, _)| *held)
        .fold(0, |all, (_, flag)| all | flag);
        Self::usable(Keys { modifiers, key })
    }

    fn usable(self) -> Option<Keys> {
        (self.modifiers & (MOD_CONTROL | MOD_ALT | MOD_WIN) != 0).then_some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT, FALLBACK, Keys};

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
        ] {
            assert_eq!(Keys::parse(name).map(Keys::name).as_deref(), Some(name));
        }
        for name in ["", "Esc", "Shift+A", "Ctrl+", "Hyper+A", "Ctrl+Nope"] {
            assert_eq!(Keys::parse(name), None, "{name}");
        }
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
        assert_eq!(name("a", false, false, true, false), None);
        assert_eq!(name("\u{F704}", false, false, false, false), None);
        // Keys named by the layout (here Shift+1) aren't offered.
        assert_eq!(name("!", true, false, true, false), None);
    }
}
