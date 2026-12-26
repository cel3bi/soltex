//! The keys that can be remapped.

/// Virtual-key code and name, in the order they are listed.
pub const KEYS: [(u16, &str); 34] = [
    (0x14, "Caps Lock"),
    (0x1B, "Esc"),
    (0xA2, "Left Ctrl"),
    (0xA3, "Right Ctrl"),
    (0xA4, "Left Alt"),
    (0xA5, "Right Alt"),
    (0x5B, "Left Windows"),
    (0x5C, "Right Windows"),
    (0x5D, "Menu"),
    (0x2D, "Insert"),
    (0x91, "Scroll Lock"),
    (0x13, "Pause"),
    (0x90, "Num Lock"),
    (0x09, "Tab"),
    (0x08, "Backspace"),
    (0x2E, "Delete"),
    (0x24, "Home"),
    (0x23, "End"),
    (0x70, "F1"),
    (0x71, "F2"),
    (0x72, "F3"),
    (0x73, "F4"),
    (0x74, "F5"),
    (0x75, "F6"),
    (0x76, "F7"),
    (0x77, "F8"),
    (0x78, "F9"),
    (0x79, "F10"),
    (0x7A, "F11"),
    (0x7B, "F12"),
    (0xB3, "Play/Pause"),
    (0xAD, "Mute"),
    (0xAE, "Volume down"),
    (0xAF, "Volume up"),
];

/// `None` for a key that isn't offered.
pub fn name(key: u16) -> Option<&'static str> {
    KEYS.iter().find(|(code, _)| *code == key).map(|(_, name)| *name)
}

/// Ctrl, Alt and Windows keys: remapping one of these by accident breaks shortcuts everywhere.
pub fn is_modifier(key: u16) -> bool {
    matches!(key, 0xA2 | 0xA3 | 0xA4 | 0xA5 | 0x5B | 0x5C)
}

/// Keys whose scan code carries the extended flag.
pub(crate) fn is_extended(key: u16) -> bool {
    matches!(key, 0xA3 | 0xA5 | 0x5B | 0x5C | 0x5D | 0x2D | 0x2E | 0x24 | 0x23 | 0x90 | 0xB3 | 0xAD | 0xAE | 0xAF)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_listed_once_and_shortcut_keys_are_known() {
        for (index, (key, _)) in KEYS.iter().enumerate() {
            assert!(KEYS[..index].iter().all(|(other, _)| other != key));
        }
        let modifiers: Vec<&str> = KEYS.iter().filter(|(key, _)| is_modifier(*key)).map(|(_, name)| *name).collect();
        assert_eq!(modifiers, ["Left Ctrl", "Right Ctrl", "Left Alt", "Right Alt", "Left Windows", "Right Windows"]);
        assert_eq!((name(0x7B), name(0x41)), (Some("F12"), None));
    }
}
