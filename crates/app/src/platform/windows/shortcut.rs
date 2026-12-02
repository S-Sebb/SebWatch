//! Windows key-hold polling while the ☰ menu records a new shortcut (#120): another app's
//! `RegisterHotKey` can take a chord before the menu's window ever sees a key event.

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};

pub use crate::platform::shortcut::{DEFAULT, Keys, pick};
use crate::platform::shortcut::{KeyCode, Modifiers};

/// The chord held down now, by whether each virtual key is down: a key with a name and Ctrl, Alt
/// or Win; None for anything less.
pub fn held(down: impl Fn(u16) -> bool) -> Option<Keys> {
    let modifiers = Modifiers::new(
        down(VK_LWIN) || down(VK_RWIN),
        down(VK_CONTROL),
        down(VK_MENU),
        down(VK_SHIFT),
    );
    let key = (1..=0xFE).find_map(|vk| down(vk).then(|| KeyCode::from_win32_vk(vk)).flatten())?;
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

#[cfg(test)]
mod tests {
    use super::{DEFAULT, Keys, TAKEN_AFTER, Watch, held};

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
