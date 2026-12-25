//! UTF-16 in and out.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

/// `text` as UTF-16 with a terminating zero, ready for a `PCWSTR`.
pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// The text up to the first zero.
pub fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let text = "Räum 部屋 🎧";
        assert_eq!(from_wide(&wide(text)), text);
        assert_eq!(from_wide(&[]), "");
    }
}
