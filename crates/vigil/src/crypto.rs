//! Hashes and random bytes from Windows (CNG), and Base64.

use windows::Win32::Foundation::{ERROR_GEN_FAILURE, NTSTATUS};
use windows::Win32::Security::Cryptography::{
    BCRYPT_HMAC_SHA256_ALG_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptDeriveKeyPBKDF2, BCryptGenRandom,
    BCryptHash,
};

/// PBKDF2 with HMAC-SHA256.
pub(crate) fn pbkdf2(secret: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) -> Result<(), windows::core::Error> {
    done(unsafe { BCryptDeriveKeyPBKDF2(BCRYPT_HMAC_SHA256_ALG_HANDLE, Some(secret), Some(salt), u64::from(iterations), out, 0) })
}

pub(crate) fn random(out: &mut [u8]) -> Result<(), windows::core::Error> {
    done(unsafe { BCryptGenRandom(None, out, BCRYPT_USE_SYSTEM_PREFERRED_RNG) })
}

/// All zero if Windows can't hash, which it always can.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    out
}

/// Only for the pretend servers in tests: WebSockets still shake hands with it.
#[cfg(test)]
pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut out = [0; 20];
    let _ = unsafe { BCryptHash(windows::Win32::Security::Cryptography::BCRYPT_SHA1_ALG_HANDLE, None, data, &mut out) };
    out
}

fn done(status: NTSTATUS) -> Result<(), windows::core::Error> {
    if status.is_ok() { Ok(()) } else { Err(ERROR_GEN_FAILURE.into()) }
}

/// Takes the same time whatever differs.
pub(crate) fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |all, (x, y)| std::hint::black_box(all | (x ^ y))) == 0
}

/// Zeroes a secret, in a way that isn't optimized out.
pub(crate) fn wipe(data: &mut [u8]) {
    for byte in data {
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

/// Zeroes a secret text and empties it.
pub(crate) fn wipe_text(text: &mut String) {
    // Zeroes are valid UTF-8.
    wipe(unsafe { text.as_bytes_mut() });
    text.clear();
}

pub(crate) fn hex(data: &[u8]) -> String {
    use std::fmt::Write;
    data.iter().fold(String::with_capacity(data.len() * 2), |mut text, byte| {
        let _ = write!(text, "{byte:02X}");
        text
    })
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn to_base64(data: &[u8]) -> String {
    let mut text = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bits = u32::from(chunk[0]) << 16 | u32::from(*chunk.get(1).unwrap_or(&0)) << 8 | u32::from(*chunk.get(2).unwrap_or(&0));
        for at in 0..4 {
            text.push(if at <= chunk.len() { char::from(ALPHABET[(bits >> (18 - 6 * at)) as usize & 63]) } else { '=' });
        }
    }
    text
}

/// `None` for anything that isn't padded, standard Base64. White space is allowed.
pub(crate) fn from_base64(text: &str) -> Option<Vec<u8>> {
    let text: Vec<u8> = text.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
    if text.len() % 4 != 0 {
        return None;
    }
    let mut data = Vec::with_capacity(text.len() / 4 * 3);
    for (index, chunk) in text.chunks(4).enumerate() {
        let last = (index + 1) * 4 == text.len();
        let padding = chunk.iter().rev().take_while(|byte| **byte == b'=').count();
        if padding > 2 || padding > 0 && !last {
            return None;
        }
        let mut bits = 0u32;
        for byte in &chunk[..4 - padding] {
            bits = bits << 6 | ALPHABET.iter().position(|known| known == byte)? as u32;
        }
        bits <<= 6 * padding;
        data.extend_from_slice(&bits.to_be_bytes()[1..4 - padding]);
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers() {
        assert_eq!(hex(&sha256(b"abc"))[..16], *"BA7816BF8F01CFEA");
        let mut key = [0; 32];
        pbkdf2(b"password", b"salt", 4096, &mut key).unwrap();
        assert_eq!(hex(&key), "C5E478D59288C841AA530DB6845C4C8D962893A001CE4E11A4963873AA98134A");
    }

    #[test]
    fn base64_there_and_back() {
        for (plain, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(to_base64(plain.as_bytes()), text);
            assert_eq!(from_base64(text).unwrap(), plain.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(from_base64(&to_base64(&all)).unwrap(), all);
        for bad in ["Zg=", "Zg", "Z===", "Zg==Zg==", "Z*==", "not base64!"] {
            assert_eq!(from_base64(bad), None, "{bad}");
        }
    }

    #[test]
    fn comparing_and_wiping() {
        assert!(same(b"abc", b"abc") && !same(b"abc", b"abd") && !same(b"abc", b"ab"));
        let mut secret = String::from("246810");
        wipe_text(&mut secret);
        assert_eq!(secret, "");
        let (mut a, mut b) = ([0; 16], [0; 16]);
        random(&mut a).unwrap();
        random(&mut b).unwrap();
        assert_ne!(a, b);
    }
}
