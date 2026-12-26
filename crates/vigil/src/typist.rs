//! Turns swallowed key presses into the characters they would have typed, for a password.
//!
//! The hook keeps every key from Windows, so Windows no longer knows what Shift, Caps Lock and AltGr are doing; this does.
//! Accents typed as two keys (dead keys) don't work, which is why a password can't contain one ([`can_type`]).

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, GetKeyboardLayoutList, HKL, ToUnicodeEx, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_CAPITAL: u32 = 0x14;
const VK_PACKET: u32 = 0xE7;
const LEFT_SHIFT: u32 = 0xA0;
const RIGHT_SHIFT: u32 = 0xA1;
const LEFT_CONTROL: u32 = 0xA2;
const RIGHT_CONTROL: u32 = 0xA3;
const LEFT_ALT: u32 = 0xA4;
const RIGHT_ALT: u32 = 0xA5;

/// Left and right.
#[derive(Clone, Copy, Default)]
struct Pair(bool, bool);

impl Pair {
    fn any(self) -> bool {
        self.0 || self.1
    }
}

pub(crate) struct Typist {
    layout: Layout,
    shift: Pair,
    control: Pair,
    alt: bool,
    alt_gr: bool,
    caps: bool,
    caps_down: bool,
}

/// A keyboard layout's handle, which is only a number.
#[derive(Clone, Copy, PartialEq)]
struct Layout(isize);

impl Layout {
    fn handle(self) -> HKL {
        HKL(self.0 as *mut _)
    }

    /// The layout of whatever is in front: it's per window, and this thread may have none.
    fn current() -> Self {
        unsafe {
            let front = GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), None));
            Self(if front.is_invalid() { GetKeyboardLayout(0) } else { front }.0 as isize)
        }
    }

    /// The one remembered with the password, if the PC still has it.
    fn find(keyboard: Option<&str>) -> Self {
        let wanted = keyboard.and_then(|text| u64::from_str_radix(text.trim(), 16).ok()).map(|value| value as isize);
        let mut list = [HKL::default(); 64];
        let count = unsafe { GetKeyboardLayoutList(Some(&mut list)) } as usize;
        list.iter().take(count).map(|layout| Self(layout.0 as isize)).find(|layout| Some(layout.0) == wanted).unwrap_or_else(Self::current)
    }
}

impl Typist {
    fn on(layout: Layout) -> Self {
        Self { layout, shift: Pair::default(), control: Pair::default(), alt: false, alt_gr: false, caps: false, caps_down: false }
    }

    /// With the keys as they are now. `keyboard` is the layout the password was chosen with.
    pub(crate) fn start(keyboard: Option<&str>) -> Self {
        let held = |key: u32| unsafe { GetAsyncKeyState(key as i32) } < 0;
        Self {
            shift: Pair(held(LEFT_SHIFT), held(RIGHT_SHIFT)),
            control: Pair(held(LEFT_CONTROL), held(RIGHT_CONTROL)),
            alt: held(LEFT_ALT),
            alt_gr: held(RIGHT_ALT),
            caps: unsafe { GetKeyState(VK_CAPITAL as i32) } & 1 != 0,
            ..Self::on(Layout::find(keyboard))
        }
    }

    /// An ordinary keyboard with nothing held, whatever the real one is doing.
    #[cfg(test)]
    pub(crate) fn plain() -> Self {
        Self::on(tests::us())
    }

    /// Caps Lock, as far as what gets typed here goes.
    pub(crate) fn caps(&self) -> bool {
        self.caps
    }

    /// Follows Shift, Ctrl, Alt, AltGr and Caps Lock. True if this key was one of them.
    pub(crate) fn modifier(&mut self, key: u32, down: bool) -> bool {
        match key {
            VK_SHIFT | LEFT_SHIFT => self.shift.0 = down,
            RIGHT_SHIFT => self.shift.1 = down,
            VK_CONTROL | LEFT_CONTROL => self.control.0 = down,
            RIGHT_CONTROL => self.control.1 = down,
            VK_MENU | LEFT_ALT => self.alt = down,
            RIGHT_ALT => self.alt_gr = down,
            VK_CAPITAL => {
                // Held down, it repeats; only the first press toggles.
                self.caps ^= down && !self.caps_down;
                self.caps_down = down;
            }
            _ => return false,
        }
        true
    }

    /// The character this key types, or none.
    pub(crate) fn character(&self, key: u32, scan: u32) -> Option<char> {
        if key == VK_PACKET {
            // Sent as Unicode, as RustDesk can: the scan code is the character.
            return usable(scan as u16);
        }
        if (self.control.any() || self.alt) && !self.alt_gr {
            return None; // a shortcut
        }
        translate(key, scan, self.shift.any(), self.caps, self.alt_gr, self.layout)
    }
}

fn translate(key: u32, scan: u32, shift: bool, caps: bool, alt_gr: bool, layout: Layout) -> Option<char> {
    const DOWN: u8 = 0x80;
    /// Leave Windows' own keyboard state alone.
    const NO_CHANGE: u32 = 4;
    let mut state = [0u8; 256];
    if shift {
        state[VK_SHIFT as usize] = DOWN;
    }
    if caps {
        state[VK_CAPITAL as usize] = 1;
    }
    if alt_gr {
        state[VK_CONTROL as usize] = DOWN;
        state[VK_MENU as usize] = DOWN;
    }
    let mut text = [0u16; 8];
    let count = unsafe { ToUnicodeEx(key, scan, &state, &mut text, NO_CHANGE, Some(layout.handle())) };
    if count == 1 { usable(text[0]) } else { None }
}

fn usable(unit: u16) -> Option<char> {
    char::from_u32(u32::from(unit)).filter(|letter| !letter.is_control())
}

/// The layout being typed with now, to remember with a password chosen on it.
pub fn current_keyboard() -> String {
    format!("{:X}", Layout::current().0)
}

/// Can every one of these characters be typed at the lock? Each has to be one key press on the current layout.
pub(crate) fn can_type(text: &str) -> bool {
    can_type_on(text, Layout::current())
}

fn can_type_on(text: &str, layout: Layout) -> bool {
    text.chars().all(|letter| {
        let Ok(unit) = u16::try_from(u32::from(letter)) else { return false };
        let key = unsafe { VkKeyScanExW(unit, layout.handle()) };
        if key == -1 {
            return false;
        }
        let modifiers = key >> 8;
        let (control, alt) = (modifiers & 2 != 0, modifiers & 4 != 0);
        control == alt && modifiers < 8 && translate(key as u32 & 0xFF, 0, modifiers & 1 != 0, false, control, layout) == Some(letter)
    })
}

/// US layout throughout.
#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{KLF_NOTELLSHELL, LoadKeyboardLayoutW};
    use windows::core::w;

    pub(super) fn us() -> Layout {
        let layout = Layout::find(Some("4090409"));
        if layout.0 & 0xFFFF == 0x409 {
            return layout;
        }
        // Not made the current one.
        Layout(unsafe { LoadKeyboardLayoutW(w!("00000409"), KLF_NOTELLSHELL) }.unwrap().0 as isize)
    }

    fn typist() -> Typist {
        Typist::on(us())
    }

    fn press(typist: &Typist, key: char) -> Option<char> {
        typist.character(u32::from(key.to_ascii_uppercase()), 0)
    }

    #[test]
    fn letters_follow_shift_and_caps_lock() {
        let mut t = typist();
        assert_eq!(press(&t, 'a'), Some('a'));
        t.modifier(LEFT_SHIFT, true);
        assert_eq!(press(&t, 'a'), Some('A'));
        t.modifier(VK_CAPITAL, true);
        t.modifier(VK_CAPITAL, false);
        assert!(t.caps());
        assert_eq!(press(&t, 'a'), Some('a')); // both
        t.modifier(LEFT_SHIFT, false);
        assert_eq!(press(&t, 'a'), Some('A'));
        t.modifier(VK_CAPITAL, true);
        t.modifier(VK_CAPITAL, false);
        assert_eq!(press(&t, 'a'), Some('a'));
    }

    #[test]
    fn either_shift_works_and_letting_one_go_keeps_the_other() {
        let mut t = typist();
        t.modifier(LEFT_SHIFT, true);
        t.modifier(RIGHT_SHIFT, true);
        t.modifier(LEFT_SHIFT, false);
        assert_eq!(press(&t, '1'), Some('!'));
        t.modifier(RIGHT_SHIFT, false);
        assert_eq!(press(&t, '1'), Some('1'));
    }

    #[test]
    fn letting_one_ctrl_go_keeps_the_other() {
        let mut t = typist();
        t.modifier(LEFT_CONTROL, true);
        t.modifier(RIGHT_CONTROL, true);
        t.modifier(LEFT_CONTROL, false);
        assert_eq!(press(&t, 'a'), None);
        t.modifier(RIGHT_CONTROL, false);
        assert_eq!(press(&t, 'a'), Some('a'));
    }

    #[test]
    fn holding_caps_lock_toggles_it_once() {
        let mut t = typist();
        for _ in 0..5 {
            t.modifier(VK_CAPITAL, true);
        }
        t.modifier(VK_CAPITAL, false);
        assert!(t.caps());
    }

    #[test]
    fn digits_space_and_symbols() {
        let t = typist();
        for (key, typed) in [(0x37, Some('7')), (0x67, Some('7')), (0x20, Some(' ')), (0xBD, Some('-')), (0x70, None), (0x09, None)] {
            assert_eq!(t.character(key, 0), typed, "{key:X}");
        }
    }

    #[test]
    fn shortcuts_type_nothing() {
        for key in [LEFT_CONTROL, LEFT_ALT] {
            let mut t = typist();
            assert!(t.modifier(key, true));
            assert_eq!(press(&t, 'a'), None);
            t.modifier(key, false);
            assert_eq!(press(&t, 'a'), Some('a'));
        }
        assert!(!typist().modifier(0x41, true));
    }

    #[test]
    fn characters_sent_as_unicode_count() {
        assert_eq!(typist().character(VK_PACKET, u32::from('é')), Some('é'));
        assert_eq!(typist().character(VK_PACKET, 0xD83D), None); // half an emoji
        assert_eq!(typist().character(VK_PACKET, 9), None);
    }

    #[test]
    fn only_what_one_key_press_types_can_be_in_a_password() {
        for (text, can) in [
            ("correct horse battery 42!", true),
            (r#"~`@#$%^&*()_+{}|:"<>?[]\;',./"#, true),
            ("naïve", false),
            ("пароль", false),
            ("😀", false),
        ] {
            assert_eq!(can_type_on(text, us()), can, "{text}");
        }
    }

    /// What the settings allow, the lock must be able to read back.
    #[test]
    fn every_password_that_can_be_set_can_be_typed() {
        for letter in ' '..='~' {
            assert!(can_type_on(&letter.to_string(), us()), "{letter}");
            let key = unsafe { VkKeyScanExW(letter as u16, us().handle()) };
            let mut t = typist();
            t.modifier(LEFT_SHIFT, key & 0x100 != 0);
            assert_eq!(t.character(key as u32 & 0xFF, 0), Some(letter));
        }
    }
}
