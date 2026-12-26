//! Who is who: the Windows user, processes, and the secret only the app and its engine know.

use crate::error::{Error, ErrorKind, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use windows::Win32::Foundation::{FILETIME, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, BCryptHash};
use windows::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::core::{HSTRING, PWSTR};

/// From the year 1 to 1601, in the 100 ns steps both calendars count in.
const YEAR_1601: i64 = 504_911_232_000_000_000;

fn failed() -> Error {
    Error::new(ErrorKind::Connection, "Current Windows user identity unavailable.")
}

/// The current user's security identifier, as text.
pub(super) fn user() -> Result<String> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map_err(|_| failed())?;
    // SAFETY: the handle was just made and belongs to nobody else.
    let _token = unsafe { OwnedHandle::from_raw_handle(token.0) };
    // Room for the structure and the longest identifier it points to, aligned for both.
    let mut buffer = [0u64; 32];
    let mut length = 0;
    unsafe { GetTokenInformation(token, TokenUser, Some(buffer.as_mut_ptr().cast()), size_of_val(&buffer) as u32, &mut length) }
        .map_err(|_| failed())?;
    // SAFETY: Windows has just filled the buffer with this structure.
    text(unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() }.User.Sid).ok_or_else(failed)
}

/// The user who owns the other end of a pipe.
pub(super) fn owner_of(pipe: HANDLE) -> Option<String> {
    let (mut owner, mut descriptor) = (PSID::default(), PSECURITY_DESCRIPTOR::default());
    let asked = OWNER_SECURITY_INFORMATION;
    let found = unsafe { GetSecurityInfo(pipe, SE_KERNEL_OBJECT, asked, Some(&mut owner), None, None, None, Some(&mut descriptor)) };
    // The owner is a place inside the descriptor, which lives until the end of this function.
    let _descriptor = Descriptor(descriptor);
    found.is_ok().then(|| text(owner)).flatten()
}

fn text(user: PSID) -> Option<String> {
    let mut text = PWSTR::null();
    unsafe { ConvertSidToStringSidW(user, &mut text) }.ok()?;
    let copy = unsafe { text.to_string() }.ok();
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    copy
}

/// A security descriptor Windows allocated.
pub(super) struct Descriptor(pub PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub fn parse(text: &str) -> Result<Self> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let parsed =
            unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(text), SDDL_REVISION_1, &mut descriptor, None) };
        parsed.map(|()| Self(descriptor)).map_err(|_| failed())
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
        }
    }
}

/// Another process, held so that its number can't pass to a new one.
pub(super) struct Process(OwnedHandle);

impl Process {
    pub fn open(id: u32) -> Option<Self> {
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, id) }.ok()?;
        // SAFETY: the handle was just made and belongs to nobody else.
        Some(Self(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    /// Signalled once the process has ended.
    pub fn handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    /// When it was started, in 100 ns steps since the year 1.
    pub fn started(&self) -> Option<i64> {
        started(self.handle())
    }
}

/// When this process was started.
pub(super) fn own_start() -> Result<i64> {
    started(unsafe { GetCurrentProcess() }).ok_or_else(failed)
}

fn started(process: HANDLE) -> Option<i64> {
    let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [exited, kernel, user] = &mut other;
    unsafe { GetProcessTimes(process, &mut created, exited, kernel, user) }.ok()?;
    Some((i64::from(created.dwHighDateTime) << 32 | i64::from(created.dwLowDateTime)) + YEAR_1601)
}

/// One pipe for each user and profile folder.
pub(super) fn pipe_name(folder: &Path) -> Result<String> {
    // Letters that would become several stay as they are.
    let upper = |letter: char| if letter.to_uppercase().count() == 1 { letter.to_uppercase().next().unwrap_or(letter) } else { letter };
    let folder: String = folder.to_string_lossy().chars().map(upper).collect();
    let mut digest = [0; 32];
    let hashed = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, format!("{}|{folder}", user()?).as_bytes(), &mut digest) };
    hashed.ok().map_err(|_| failed())?;
    Ok(format!("Soltex.Audio.Host.{}", hex(&digest[..16])))
}

/// 32 random bytes, in hexadecimal.
pub(super) fn secret() -> Result<String> {
    let mut bytes = [0; 32];
    let filled = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    filled.ok().map_err(|_| Error::new(ErrorKind::Connection, "Windows couldn't make a secret for the audio engine."))?;
    Ok(hex(&bytes))
}

/// An identifier for one request, in the usual form.
pub(super) fn request_id() -> Result<String> {
    let text = secret()?;
    Ok([&text[..8], &text[8..12], &text[12..16], &text[16..20], &text[20..32]].join("-"))
}

/// Takes the same time wherever the first difference is.
pub(super) fn same_secret(one: &str, other: &str) -> bool {
    one.len() == other.len() && one.bytes().zip(other.bytes()).fold(0, |difference, (one, other)| difference | (one ^ other)) == 0
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipe_belongs_to_one_user_and_folder() {
        let name = pipe_name(Path::new(r"C:\Users\Someone\Audio")).unwrap();
        assert_eq!(name.len(), "Soltex.Audio.Host.".len() + 32);
        assert_eq!(name, pipe_name(Path::new(r"c:\users\someone\AUDIO")).unwrap());
        assert_ne!(name, pipe_name(Path::new(r"C:\Users\Other\Audio")).unwrap());
        assert!(user().unwrap().starts_with("S-1-"));
    }

    #[test]
    fn secrets_are_random_and_compared_whole() {
        let (one, other) = (secret().unwrap(), secret().unwrap());
        assert!(one.len() == 64 && one.bytes().all(|byte| byte.is_ascii_hexdigit()) && one != other);
        assert!(same_secret(&one, &one.clone()) && !same_secret(&one, &other) && !same_secret(&one, &one[..63]));
        assert_eq!(request_id().unwrap().split('-').map(str::len).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
    }

    #[test]
    fn a_process_is_known_by_its_start() {
        let own = Process::open(std::process::id()).unwrap();
        assert_eq!(own.started(), Some(own_start().unwrap()));
        // Some time after 2024.
        assert!(own_start().unwrap() > 638_000_000_000_000_000);
    }
}
