//! Secrets that only this Windows account can read back (DPAPI, current user).

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};
use windows::core::{PCWSTR, Result};

/// `purpose` is mixed in, so a blob made for one use can't be read as another.
pub fn protect(data: &[u8], purpose: &[u8]) -> Result<Vec<u8>> {
    run(data, purpose, |input, entropy, output| unsafe {
        CryptProtectData(input, PCWSTR::null(), entropy, None, None, CRYPTPROTECT_UI_FORBIDDEN, output)
    })
}

pub fn unprotect(blob: &[u8], purpose: &[u8]) -> Result<Vec<u8>> {
    run(blob, purpose, |input, entropy, output| unsafe {
        CryptUnprotectData(input, None, entropy, None, None, CRYPTPROTECT_UI_FORBIDDEN, output)
    })
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() }
}

fn run(
    data: &[u8],
    purpose: &[u8],
    call: impl Fn(*const CRYPT_INTEGER_BLOB, Option<*const CRYPT_INTEGER_BLOB>, *mut CRYPT_INTEGER_BLOB) -> Result<()>,
) -> Result<Vec<u8>> {
    let (input, entropy) = (blob(data), blob(purpose));
    let mut output = CRYPT_INTEGER_BLOB::default();
    call(&input, (!purpose.is_empty()).then_some(&raw const entropy), &mut output)?;
    unsafe {
        let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = slice.to_vec();
        // The system's copy may hold the secret in the clear.
        for byte in slice.iter_mut() {
            std::ptr::write_volatile(byte, 0);
        }
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_purpose_opens_it() {
        let sealed = protect(b"secret", b"one").unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        assert_eq!(unprotect(&sealed, b"one").unwrap(), b"secret");
        assert!(unprotect(&sealed, b"two").is_err());
        assert!(unprotect(b"junk", b"one").is_err());
    }
}
