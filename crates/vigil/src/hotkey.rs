//! The keys that lock the PC.

use std::fmt;

/// At least two of Ctrl, Alt and Shift, then a letter, a digit or an F-key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The Windows virtual-key code.
    key: u8,
}

const F1: u8 = 0x70;

impl Hotkey {
    /// `None` if it can't be used.
    pub fn parse(text: &str) -> Option<Self> {
        let (mut ctrl, mut alt, mut shift, mut key) = (false, false, false, None);
        for part in text.split('+').map(str::trim).filter(|part| !part.is_empty()) {
            match part.to_ascii_uppercase().as_str() {
                "CTRL" | "CONTROL" => ctrl = true,
                "ALT" => alt = true,
                "SHIFT" => shift = true,
                _ if key.is_some() => return None,
                name => key = Some(code(name)?),
            }
        }
        Self::new(ctrl, alt, shift, key?).ok()
    }

    /// Keys as they were pressed. What's wrong with them, in words for whoever pressed them.
    pub fn new(ctrl: bool, alt: bool, shift: bool, key: u8) -> Result<Self, &'static str> {
        if u8::from(ctrl) + u8::from(alt) + u8::from(shift) < 2 {
            Err("Use at least two of Ctrl, Alt and Shift.")
        } else if !matches!(key, b'A'..=b'Z' | b'0'..=b'9' | F1..=0x7B) {
            Err("Use a letter, a number or an F-key.")
        } else {
            Ok(Self { ctrl, alt, shift, key })
        }
    }

    /// The Windows virtual-key code, for `RegisterHotKey`.
    pub fn key_code(self) -> u32 {
        u32::from(self.key)
    }

    /// `MOD_ALT`, `MOD_CONTROL` and `MOD_SHIFT`, for `RegisterHotKey`.
    pub fn modifiers(self) -> u32 {
        u32::from(self.alt) | u32::from(self.ctrl) << 1 | u32::from(self.shift) << 2
    }

    /// The way a shortcut file stores it: the key, then `HOTKEYF` flags.
    pub fn shortcut_code(self) -> u16 {
        u16::from(self.key) | (u16::from(self.shift) | u16::from(self.ctrl) << 1 | u16::from(self.alt) << 2) << 8
    }
}

fn code(name: &str) -> Option<u8> {
    match name.as_bytes() {
        [key @ (b'A'..=b'Z' | b'0'..=b'9')] => Some(*key),
        [b'F', number @ ..] if number.len() <= 2 && number.iter().all(u8::is_ascii_digit) => {
            let number: u8 = name[1..].parse().ok()?;
            (1..=12).contains(&number).then(|| F1 + number - 1)
        }
        _ => None,
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if held {
                f.write_str(name)?;
            }
        }
        if self.key >= F1 { write!(f, "F{}", self.key - F1 + 1) } else { write!(f, "{}", char::from(self.key)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_to_lock_with() {
        for (text, wanted) in [("Ctrl+Alt+L", 0x064C), ("ctrl + shift + f9", 0x0378), ("Ctrl+Alt+Shift+5", 0x0735)] {
            assert_eq!(Hotkey::parse(text).unwrap().shortcut_code(), wanted, "{text}");
        }
        for text in ["L", "Ctrl+L", "Ctrl+Alt", "Ctrl+Alt+Del", "Ctrl+Alt+L+K", "Ctrl+Alt+F13", "Ctrl+Alt+F+1", "Ctrl+Alt+é", ""] {
            assert_eq!(Hotkey::parse(text), None, "{text}");
        }
        assert_eq!(Hotkey::parse("alt+control+f12").unwrap().to_string(), "Ctrl+Alt+F12");
        assert_eq!(Hotkey::parse("Ctrl+Alt+L").unwrap().modifiers(), 3);
        assert_eq!(Hotkey::new(true, false, false, b'L'), Err("Use at least two of Ctrl, Alt and Shift."));
        assert_eq!(Hotkey::new(true, true, false, 0x2E), Err("Use a letter, a number or an F-key."));
    }
}
