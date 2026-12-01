//! The keys of SebWatch's global shortcut (#120): named as the ☰ menu shows them and the settings
//! file keeps them ("Win+Esc"), and turned into what `RegisterHotKey` takes; and the chord held
//! down while the menu records, which another app's hotkey may take before the menu sees it.

use slint::platform::Key;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
    VK_F1, VK_HOME, VK_INSERT, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_RWIN,
    VK_SHIFT, VK_SPACE, VK_UP,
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

/// The modifier keys, as `GetAsyncKeyState` reads them (either side), and their `MOD_*` flags.
const MODIFIER_KEYS: [(u16, u32); 5] = [
    (VK_CONTROL, MOD_CONTROL),
    (VK_MENU, MOD_ALT),
    (VK_SHIFT, MOD_SHIFT),
    (VK_LWIN, MOD_WIN),
    (VK_RWIN, MOD_WIN),
];

/// The chord held down now, by whether each virtual key is down: a key with a name and Ctrl, Alt
/// or Win; None for anything less.
pub fn held(down: impl Fn(u16) -> bool) -> Option<Keys> {
    let modifiers = MODIFIER_KEYS
        .iter()
        .filter(|(key, _)| down(*key))
        .fold(0, |all, (_, flag)| all | flag);
    let key = (1..=0xFE).find(|&key| key_name(key).is_some() && down(key))?;
    Keys { modifiers, key }.usable()
}

/// Polls of the chord held while the menu records. A free chord reaches the menu as a key event
/// within a poll or two, which ends the recording; one still held after `TAKEN_AFTER` polls, with
/// no key event while it was down, never arrived: another app's hotkey took it. A key event the
/// menu couldn't use (Ctrl+Shift+1 arrives as "!") still means the chord arrived. Keys already
/// down when recording starts are ignored until let go.
#[derive(Debug, Default)]
pub struct Watch {
    ignored: Vec<u16>,
    chord: Option<Keys>,
    polls: u32,
    heard: bool,
}

pub const TAKEN_AFTER: u32 = 3;

impl Watch {
    /// Starts watching, with the keys down now ignored until each is let go.
    pub fn new(down: impl Fn(u16) -> bool) -> Watch {
        Watch {
            ignored: (1..=0xFE).filter(|&key| down(key)).collect(),
            ..Watch::default()
        }
    }

    /// A key event reached the menu: the chord held now isn't another app's.
    pub fn heard(&mut self) {
        self.heard = true;
    }

    /// One poll of the keys down: the chord another app took, once.
    pub fn poll(&mut self, down: impl Fn(u16) -> bool) -> Option<Keys> {
        self.ignored.retain(|&key| down(key));
        let ignored = &self.ignored;
        let held = held(|key| down(key) && !ignored.contains(&key));
        if held.is_none() {
            self.heard = false;
        }
        if held != self.chord {
            (self.chord, self.polls) = (held, 0);
        }
        self.polls += 1;
        self.chord
            .filter(|_| self.polls == TAKEN_AFTER && !self.heard)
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
    use super::{DEFAULT, FALLBACK, Keys, TAKEN_AFTER, Watch, held, pick};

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
    }

    #[test]
    fn a_chord_still_held_after_some_polls_was_taken() {
        let ctrl_alt_f8_keys = Keys::parse("Ctrl+Alt+F8");
        // Either Ctrl and Alt, and F8 (0x77), as GetAsyncKeyState reads them.
        assert_eq!(held(|k| [0x11, 0x12, 0x77].contains(&k)), ctrl_alt_f8_keys);
        assert_eq!(held(|k| [0x5B, 0x1B].contains(&k)), Some(DEFAULT));
        // Modifiers alone, or a key without Ctrl, Alt or Win, are no chord.
        assert_eq!(held(|k| [0x11, 0x12].contains(&k)), None);
        assert_eq!(held(|k| [0x10, 0x41].contains(&k)), None);

        // Keys as a set the test changes between polls.
        let keys = std::cell::RefCell::new(Vec::<u16>::new());
        let set = |down: &[u16]| *keys.borrow_mut() = down.to_vec();
        let down = |key| keys.borrow().contains(&key);
        let polls =
            |watch: &mut Watch, n| (0..n).filter_map(|_| watch.poll(down)).collect::<Vec<_>>();
        let ctrl_alt_f8 = [0x11, 0x12, 0x77];

        let mut watch = Watch::new(down);
        assert_eq!(watch.poll(down), None);
        // Let go before the last poll (the menu had it): nothing.
        set(&ctrl_alt_f8);
        assert_eq!(polls(&mut watch, TAKEN_AFTER - 1), []);
        set(&[]);
        assert_eq!(watch.poll(down), None);
        // Held on with no key event: named once.
        set(&ctrl_alt_f8);
        assert_eq!(
            polls(&mut watch, TAKEN_AFTER + 2),
            [ctrl_alt_f8_keys.unwrap()]
        );

        // A key event while it was down (Ctrl+Shift+1 as "!"): it arrived, so not taken.
        set(&[]);
        watch.poll(down);
        set(&[0x11, 0x10, 0x31]);
        watch.heard();
        assert_eq!(polls(&mut watch, TAKEN_AFTER + 2), []);

        // Held when recording starts (Ctrl+Shift+1 still down): ignored until let go. Ctrl, still
        // held, leaves F8 alone, which is no chord; let go and pressed again, it counts.
        let mut watch = Watch::new(down);
        assert_eq!(polls(&mut watch, TAKEN_AFTER + 2), []);
        set(&[0x11, 0x77]);
        assert_eq!(polls(&mut watch, TAKEN_AFTER + 2), []);
        set(&[]);
        watch.poll(down);
        set(&[0x11, 0x77]);
        assert_eq!(
            polls(&mut watch, TAKEN_AFTER + 2),
            [Keys::parse("Ctrl+F8").unwrap()]
        );
    }
}
