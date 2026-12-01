//! The keys of SebWatch's global shortcut (#120): named as the ☰ menu shows them and the settings
//! file keeps them ("Win+Esc"), and turned into what `RegisterHotKey` takes; and the recorder the
//! keyboard hook runs while the menu records new keys.

use slint::platform::Key;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
    VK_F1, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
    VK_UP,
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

    /// The keys a key press seen by the keyboard hook stands for: a virtual key and the `MOD_*`
    /// flags held. None as for `pressed`, and for Ctrl, Alt, Shift and Win themselves.
    pub fn from_virtual(key: u16, modifiers: u32) -> Option<Keys> {
        key_name(key)?;
        Self::usable(Keys { modifiers, key })
    }

    fn usable(self) -> Option<Keys> {
        (self.modifiers & (MOD_CONTROL | MOD_ALT | MOD_WIN) != 0).then_some(self)
    }
}

/// The modifier keys, left, right and either, and their `MOD_*` flags.
const MODIFIER_KEYS: [(u16, u32); 11] = [
    (VK_CONTROL, MOD_CONTROL),
    (VK_LCONTROL, MOD_CONTROL),
    (VK_RCONTROL, MOD_CONTROL),
    (VK_MENU, MOD_ALT),
    (VK_LMENU, MOD_ALT),
    (VK_RMENU, MOD_ALT),
    (VK_SHIFT, MOD_SHIFT),
    (VK_LSHIFT, MOD_SHIFT),
    (VK_RSHIFT, MOD_SHIFT),
    (VK_LWIN, MOD_WIN),
    (VK_RWIN, MOD_WIN),
];

/// What a key the recorder takes means for the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// The modifiers held so far, as `MOD_*` flags.
    Held(u32),
    /// Escape alone.
    Cancelled,
    Keys(Keys),
}

/// The modifiers held, as the menu shows them while recording: "Ctrl+Alt+…"; empty for none.
pub fn held_name(modifiers: u32) -> String {
    if modifiers == 0 {
        return String::new();
    }
    format!("{}+…", Keys { modifiers, key: 0 }.name())
}

/// The keyboard hook's state. While `armed` (recording) every key pressed with SebWatch in front
/// is taken from Windows, modifiers too, and so is everything after it until it is let go: its
/// repeats and its release. No app sees the chord, and Windows never sees Win go down, so it
/// opens no Start menu.
#[derive(Debug, Default)]
pub struct Recorder {
    pub armed: bool,
    taken: Vec<u32>,
}

impl Recorder {
    /// One key event, by virtual key: whether it is taken from Windows, and what it records.
    pub fn key(&mut self, key: u32, down: bool, in_front: bool) -> (bool, Option<Recorded>) {
        let owed = self.taken.contains(&key);
        if !down {
            self.taken.retain(|&k| k != key);
            return (owed, None);
        }
        if owed || !self.armed || !in_front {
            // A repeat of a taken key, or a key that goes to Windows as usual.
            return (owed, None);
        }
        self.taken.push(key);
        let modifiers = MODIFIER_KEYS
            .iter()
            .filter(|(k, _)| self.taken.contains(&u32::from(*k)))
            .fold(0, |all, (_, flag)| all | flag);
        let recorded = if MODIFIER_KEYS.iter().any(|(k, _)| u32::from(*k) == key) {
            Recorded::Held(modifiers)
        } else if key == u32::from(VK_ESCAPE) && modifiers & !MOD_SHIFT == 0 {
            self.armed = false;
            Recorded::Cancelled
        } else if let Some(keys) = Keys::from_virtual(key as u16, modifiers) {
            self.armed = false;
            Recorded::Keys(keys)
        } else {
            return (true, None);
        };
        (true, Some(recorded))
    }

    /// Whether the hook is still needed: recording, or a key it took not let go yet.
    pub fn busy(&self) -> bool {
        self.armed || !self.taken.is_empty()
    }
}

/// The keys to show and whether they are registered: the saved ones if the user chose any, else
/// the default, or the fallback where another app has the default. At start and when the shortcut
/// is turned on.
pub fn pick(saved: Option<Keys>, mut register: impl FnMut(Keys) -> bool) -> (Keys, bool) {
    match saved {
        Some(keys) => (keys, register(keys)),
        None if register(DEFAULT) => (DEFAULT, true),
        None => (FALLBACK, register(FALLBACK)),
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT, FALLBACK, Keys, Recorded, Recorder, held_name, pick};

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
        // A modifier alone, as the keyboard hook sees it, is no shortcut.
        assert_eq!(Keys::from_virtual(0xA2, super::MOD_CONTROL), None);
        assert_eq!(
            Keys::from_virtual(0x78, super::MOD_CONTROL | super::MOD_ALT),
            ctrl_alt_f9
        );
    }

    #[test]
    fn the_recorder_takes_a_chord_through_its_release() {
        let (ctrl, alt, win, esc, f8, a) = (0xA2, 0xA4, 0x5B, 0x1B, 0x77, 0x41);
        let mut r = Recorder {
            armed: true,
            ..Default::default()
        };
        // Not in front: Windows has the keys.
        assert_eq!(r.key(ctrl, true, false), (false, None));
        assert_eq!(r.key(ctrl, false, false), (false, None));
        assert_eq!(
            r.key(ctrl, true, true),
            (true, Some(Recorded::Held(super::MOD_CONTROL)))
        );
        let held = r.key(alt, true, true);
        assert_eq!(held_name(super::MOD_CONTROL | super::MOD_ALT), "Ctrl+Alt+…");
        assert_eq!(
            held,
            (
                true,
                Some(Recorded::Held(super::MOD_CONTROL | super::MOD_ALT))
            )
        );
        assert_eq!(
            r.key(f8, true, true),
            (
                true,
                Some(Recorded::Keys(Keys::parse("Ctrl+Alt+F8").unwrap()))
            )
        );
        // Recorded: F8's repeat and every release are still taken, a new key isn't.
        assert_eq!(r.key(f8, true, true), (true, None));
        assert_eq!(r.key(a, true, true), (false, None));
        assert!(r.busy());
        for key in [f8, alt, ctrl] {
            assert_eq!(r.key(key, false, true), (true, None));
        }
        assert!(!r.busy());
        assert_eq!(r.key(a, false, true), (false, None));

        // Escape alone stops recording; with Win it is a chord, and Win never reaches Windows.
        r.armed = true;
        assert_eq!(r.key(esc, true, true), (true, Some(Recorded::Cancelled)));
        assert_eq!(r.key(esc, false, true), (true, None));
        r.armed = true;
        assert_eq!(
            r.key(win, true, true),
            (true, Some(Recorded::Held(super::MOD_WIN)))
        );
        assert_eq!(
            r.key(esc, true, true),
            (true, Some(Recorded::Keys(DEFAULT)))
        );
        assert_eq!(r.key(win, false, true), (true, None));
    }
}
