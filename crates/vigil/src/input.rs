//! What a key or a click means to the lock, and which ones it keeps from everything else.

use std::collections::HashSet;
use std::sync::Arc;

use windows::Win32::UI::WindowsAndMessaging::{
    KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED, MSLLHOOKSTRUCT, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::clock::tick_ms;
use crate::remote::Remote;
use crate::typist::Typist;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    Digit(char),
    /// Word passwords: any character that can be typed, digits included.
    Char(char),
    Backspace,
    Enter,
    Escape,
    /// Anything that can't be part of the PIN or password.
    Key,
    /// Shift, Caps Lock, volume and so on: wakes the prompt, means nothing to it.
    Quiet,
    Pointer,
}

impl Input {
    /// For the log. What was typed never goes in there.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Digit(_) => "Digit",
            Self::Char(_) => "Char",
            Self::Backspace => "Backspace",
            Self::Enter => "Enter",
            Self::Escape => "Escape",
            Self::Key => "Key",
            Self::Quiet => "Quiet",
            Self::Pointer => "Pointer",
        }
    }
}

/// Decides about each key and click. While armed, every one is kept, and says what it was.
pub(crate) struct Filter {
    pub(crate) armed: bool,
    /// Windows itself is locked, so every key and click is Windows'. Its lock picture is on the ordinary desktop, where the hooks
    /// come first: keep a key there and the owner can't get to the sign-in behind it.
    standing_aside: bool,
    keys: HashSet<u32>,
    buttons: HashSet<u32>,
    typist: Option<Typist>,
    remote: Arc<Remote>,
    last_pointer: i64,
    at: (i32, i32),
}

/// What happens to one key or click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Verdict {
    /// Nothing else gets it.
    pub(crate) keep: bool,
    pub(crate) input: Option<Input>,
}

const PASS: Verdict = Verdict { keep: false, input: None };

impl Verdict {
    fn keep(input: Input) -> Self {
        Self { keep: true, input: Some(input) }
    }
}

impl Filter {
    pub(crate) fn new(remote: Arc<Remote>, typist: Option<Typist>) -> Self {
        Self {
            armed: false,
            standing_aside: false,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            typist,
            remote,
            last_pointer: 0,
            at: (i32::MIN, i32::MIN),
        }
    }

    pub(crate) fn arm(&mut self, pointer: Option<(i32, i32)>) {
        if let Some(at) = pointer {
            self.at = at;
        }
        self.armed = true;
    }

    /// Is Windows locked? `None`, when it can't tell, changes nothing.
    pub(crate) fn look(&mut self, windows_locked: Option<bool>) {
        if let Some(locked) = windows_locked {
            self.standing_aside = locked;
        }
    }

    /// Caps Lock would change what is typed. Word passwords only.
    pub(crate) fn caps(&self) -> bool {
        self.typist.as_ref().is_some_and(Typist::caps)
    }

    pub(crate) fn key(&mut self, key: &KBDLLHOOKSTRUCT) -> Verdict {
        if !self.armed || self.standing_aside {
            return PASS;
        }
        // The owner, connected with RustDesk: their typing goes to the desktop, not to the PIN prompt.
        if self.remote.allowed() && self.remote.sent(key.flags.0 & LLKHF_INJECTED.0 != 0, key.dwExtraInfo) {
            return PASS;
        }
        let up = key.flags.0 & LLKHF_UP.0 != 0;
        let modifier = self.typist.as_mut().is_some_and(|typist| typist.modifier(key.vkCode, !up));
        if up {
            // A key that was already held when Vigil armed (Ctrl+Alt of the hotkey) finishes its release, so no modifier is left
            // stuck for other apps.
            return Verdict { keep: self.keys.remove(&key.vkCode), input: None };
        }
        self.keys.insert(key.vkCode);
        Verdict::keep(if self.typist.is_some() { self.read(key, modifier) } else { classify(key) })
    }

    fn read(&mut self, key: &KBDLLHOOKSTRUCT, modifier: bool) -> Input {
        if modifier {
            return Input::Quiet;
        }
        let plain = classify(key);
        if matches!(plain, Input::Backspace | Input::Enter | Input::Escape | Input::Quiet) {
            return plain;
        }
        match self.typist.as_mut().and_then(|typist| typist.character(key.vkCode, key.scanCode)) {
            Some(character) => Input::Char(character),
            None if matches!(plain, Input::Digit(_)) => plain,
            None => Input::Quiet, // the numpad with Num Lock off
        }
    }

    pub(crate) fn mouse(&mut self, message: u32, mouse: &MSLLHOOKSTRUCT) -> Verdict {
        if !self.armed || self.standing_aside {
            return PASS;
        }
        let injected = mouse.flags & LLMHF_INJECTED != 0;
        let at = (mouse.pt.x, mouse.pt.y);
        if self.remote.allowed()
            && (self.remote.sent(injected, mouse.dwExtraInfo) || injected && message == WM_MOUSEMOVE && self.remote.active())
        {
            self.at = at; // so Windows' own repeat of this position isn't taken for a real move
            return PASS;
        }
        match message {
            // The hidden pointer may move, but it wakes the prompt.
            WM_MOUSEMOVE => {
                // Windows sends a move to where it already is when windows appear under the pointer. Not input.
                if at == self.at {
                    return PASS;
                }
                self.at = at;
                let now = tick_ms();
                let input = (now - self.last_pointer > 120).then(|| {
                    self.last_pointer = now;
                    Input::Pointer
                });
                // Don't move the pointer under someone using it over RustDesk.
                Verdict { keep: self.remote.active(), input }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                self.buttons.insert(message);
                Verdict::keep(Input::Pointer)
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => Verdict { keep: self.buttons.remove(&(message - 1)), input: None },
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Verdict::keep(Input::Pointer),
            _ => Verdict { keep: true, input: None },
        }
    }
}

/// What a key is to a PIN.
fn classify(key: &KBDLLHOOKSTRUCT) -> Input {
    let (vk, scan) = (key.vkCode, key.scanCode);
    let digit = |offset: u32| Input::Digit(char::from(b'0' + offset as u8));
    match vk {
        // A character sent as Unicode, which RustDesk can: the scan code is the character itself.
        0xE7 => return if (0x30..=0x39).contains(&scan) { digit(scan - 0x30) } else { Input::Key },
        0x30..=0x39 => return digit(vk - 0x30),
        0x60..=0x69 => return digit(vk - 0x60),
        _ => {}
    }
    if key.flags.0 & LLKHF_EXTENDED.0 == 0 {
        // The numpad with Num Lock off still means digits here.
        const NUMPAD: [u32; 10] = [0x52, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49];
        if let Some(number) = NUMPAD.iter().position(|&code| code == scan) {
            return digit(number as u32);
        }
    }
    match vk {
        0x08 => Input::Backspace,
        0x0D => Input::Enter,
        0x1B | 0x2E => Input::Escape, // Delete too
        // RustDesk clicks Caps Lock around every character when it is set differently on the two computers, so it must not count.
        0x10..=0x1A | 0x5B | 0x5C | 0x5F | 0x90 | 0x91 | 0xA0..=0xB7 | 0xFF => Input::Quiet,
        _ => Input::Key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::KBDLLHOOKSTRUCT_FLAGS;

    fn key(vk: u32, scan: u32, flags: u32) -> KBDLLHOOKSTRUCT {
        KBDLLHOOKSTRUCT { vkCode: vk, scanCode: scan, flags: KBDLLHOOKSTRUCT_FLAGS(flags), ..Default::default() }
    }

    fn mouse(x: i32, y: i32) -> MSLLHOOKSTRUCT {
        MSLLHOOKSTRUCT { pt: POINT { x, y }, ..Default::default() }
    }

    fn filter(remote: bool) -> Filter {
        let mut filter = Filter::new(Remote::new(remote), None);
        filter.arm(Some((5, 5)));
        filter
    }

    /// Windows' own lock has to get every key, or nobody gets back in.
    #[test]
    fn windows_own_lock_gets_the_keyboard_and_mouse() {
        let mut filter = filter(false);
        let mut keeps = |looked: Option<Option<bool>>| {
            if let Some(locked) = looked {
                filter.look(locked);
            }
            (filter.key(&key(0x0D, 0, 0)).keep, filter.mouse(WM_LBUTTONDOWN, &mouse(0, 0)).keep)
        };
        assert_eq!(keeps(None), (true, true));
        assert_eq!(keeps(Some(None)), (true, true)); // can't tell
        assert_eq!(keeps(Some(Some(true))), (false, false));
        assert_eq!(keeps(Some(None)), (false, false));
        assert_eq!(keeps(Some(Some(false))), (true, true));
    }

    #[test]
    fn nothing_is_kept_before_it_is_armed() {
        let mut filter = Filter::new(Remote::new(false), None);
        assert_eq!(filter.key(&key(0x41, 0, 0)), PASS);
        assert_eq!(filter.mouse(WM_RBUTTONDOWN, &mouse(1, 1)), PASS);
    }

    #[test]
    fn digits_from_both_rows_whatever_num_lock_says() {
        assert_eq!(classify(&key(0x37, 0x08, 0)), Input::Digit('7'));
        assert_eq!(classify(&key(0x64, 0x4B, 0)), Input::Digit('4'));
        assert_eq!(classify(&key(0x25, 0x4B, 0)), Input::Digit('4')); // Num Lock off
        assert_eq!(classify(&key(0x25, 0x4B, LLKHF_EXTENDED.0)), Input::Key); // the arrow
        assert_eq!(classify(&key(0x2E, 0x53, LLKHF_EXTENDED.0)), Input::Escape);
        assert_eq!(classify(&key(0xE7, u32::from('3'), 0)), Input::Digit('3'));
        assert_eq!(classify(&key(0xE7, u32::from('a'), 0)), Input::Key);
        assert_eq!(classify(&key(0x41, 0x1E, 0)), Input::Key);
        for quiet in [0x10, 0x14, 0x5B, 0xA0, 0xAE, 0xFF] {
            assert_eq!(classify(&key(quiet, 0, LLKHF_EXTENDED.0)), Input::Quiet);
        }
    }

    #[test]
    fn a_key_held_before_it_armed_gets_its_release() {
        let mut filter = filter(false);
        assert_eq!(filter.key(&key(0xA2, 0, LLKHF_UP.0)), PASS); // Ctrl of the hotkey
        assert!(filter.key(&key(0x41, 0, 0)).keep);
        assert_eq!(filter.key(&key(0x41, 0, LLKHF_UP.0)), Verdict { keep: true, input: None });
        assert_eq!(filter.mouse(WM_LBUTTONUP, &mouse(0, 0)), PASS);
        assert!(filter.mouse(WM_LBUTTONDOWN, &mouse(0, 0)).keep);
        assert_eq!(filter.mouse(WM_LBUTTONUP, &mouse(0, 0)), Verdict { keep: true, input: None });
    }

    #[test]
    fn moving_the_mouse_wakes_it_but_a_repeat_does_not() {
        let mut filter = filter(false);
        assert_eq!(filter.mouse(WM_MOUSEMOVE, &mouse(5, 5)), PASS);
        assert_eq!(filter.mouse(WM_MOUSEMOVE, &mouse(6, 5)), Verdict { keep: false, input: Some(Input::Pointer) });
        assert_eq!(filter.mouse(WM_MOUSEMOVE, &mouse(7, 5)), PASS); // one at a time
    }

    #[test]
    fn rustdesk_input_goes_to_the_desktop_until_the_alarm() {
        let mut filter = filter(true);
        let typed = KBDLLHOOKSTRUCT { dwExtraInfo: 100, ..key(0x31, 0, LLKHF_INJECTED.0) };
        assert_eq!(filter.key(&typed), PASS);
        assert!(filter.key(&key(0x31, 0, 0)).keep); // someone at the desk
        assert!(filter.mouse(WM_MOUSEMOVE, &mouse(9, 9)).keep); // doesn't move the pointer under the owner
        filter.remote.allow(false);
        assert_eq!(filter.key(&typed), Verdict::keep(Input::Digit('1')));
    }

    #[test]
    fn words_are_read_as_characters() {
        let mut filter = Filter::new(Remote::new(false), Some(Typist::plain()));
        filter.arm(None);
        assert_eq!(filter.key(&key(0xA0, 0x2A, 0)), Verdict::keep(Input::Quiet)); // Shift
        assert_eq!(filter.key(&key(0x41, 0x1E, 0)), Verdict::keep(Input::Char('A')));
        filter.key(&key(0xA0, 0x2A, LLKHF_UP.0));
        assert_eq!(filter.key(&key(0x41, 0x1E, 0)), Verdict::keep(Input::Char('a')));
        assert_eq!(filter.key(&key(0x0D, 0x1C, 0)), Verdict::keep(Input::Enter));
    }
}
