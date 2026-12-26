//! SHA-256, HMAC and random bytes from Windows (CNG).

use std::fmt::Write;
use std::io::{self, Read};

use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Security::Cryptography::{
    BCRYPT_HASH_HANDLE, BCRYPT_HMAC_SHA256_ALG_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptCreateHash,
    BCryptDestroyHash, BCryptFinishHash, BCryptGenRandom, BCryptHashData,
};

use crate::outcome::Cancel;

pub(crate) type Digest = [u8; 32];

struct Hasher(BCRYPT_HASH_HANDLE);

impl Hasher {
    /// A keyed hash (HMAC) when there is a key.
    fn new(key: Option<&[u8]>) -> io::Result<Self> {
        let algorithm = if key.is_some() { BCRYPT_HMAC_SHA256_ALG_HANDLE } else { BCRYPT_SHA256_ALG_HANDLE };
        let mut handle = BCRYPT_HASH_HANDLE::default();
        done(unsafe { BCryptCreateHash(algorithm, &mut handle, None, key, 0) })?;
        Ok(Self(handle))
    }

    fn add(&mut self, data: &[u8]) -> io::Result<()> {
        done(unsafe { BCryptHashData(self.0, data, 0) })
    }

    fn finish(self) -> io::Result<Digest> {
        let mut digest = [0; 32];
        done(unsafe { BCryptFinishHash(self.0, &mut digest, 0) })?;
        Ok(digest)
    }
}

impl Drop for Hasher {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

fn done(status: NTSTATUS) -> io::Result<()> {
    if status.is_ok() { Ok(()) } else { Err(io::Error::other("Windows could not calculate a checksum.")) }
}

#[cfg(test)]
pub(crate) fn sha256(data: &[u8]) -> io::Result<Digest> {
    let mut hasher = Hasher::new(None)?;
    hasher.add(data)?;
    hasher.finish()
}

/// Of everything left to read.
pub(crate) fn sha256_of(mut source: impl Read, cancel: &Cancel) -> io::Result<Digest> {
    let mut hasher = Hasher::new(None)?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        cancel.check()?;
        match source.read(&mut buffer)? {
            0 => return hasher.finish(),
            count => hasher.add(&buffer[..count])?,
        }
    }
}

/// HMAC-SHA256 of the parts, one after the other.
pub(crate) fn hmac(key: &[u8], parts: &[&[u8]]) -> io::Result<Digest> {
    let mut hasher = Hasher::new(Some(key))?;
    for part in parts {
        hasher.add(part)?;
    }
    hasher.finish()
}

pub(crate) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.is_ok() { Ok(bytes) } else { Err(io::Error::other("Windows has no random numbers to give.")) }
}

/// Takes the same time whatever differs.
pub(crate) fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |all, (x, y)| std::hint::black_box(all | (x ^ y))) == 0
}

/// Capital letters, the way every saved hash is written.
pub(crate) fn hex(data: &[u8]) -> String {
    data.iter().fold(String::with_capacity(data.len() * 2), |mut text, byte| {
        let _ = write!(text, "{byte:02X}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";

    #[test]
    fn known_answers() {
        assert_eq!(hex(&sha256(b"abc").unwrap()), ABC);
        assert_eq!(hex(&sha256_of(&b"abc"[..], &Cancel::new()).unwrap()), ABC);
        let mac = "F7BC83F430538424B13298E6AA6FB143EF4D59A14946175997479DBC2D1A3CD8";
        assert_eq!(hex(&hmac(b"key", &[b"The quick brown fox ", b"jumps over the lazy dog"]).unwrap()), mac);
    }

    #[test]
    fn stops_and_compares() {
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(sha256_of(&b"abc"[..], &cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(same(b"abc", b"abc") && !same(b"abc", b"abd") && !same(b"abc", b"ab"));
        assert_ne!(random::<16>().unwrap(), random::<16>().unwrap());
    }
}
