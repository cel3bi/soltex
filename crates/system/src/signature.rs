//! Whether a program is signed by somebody Windows trusts.

use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use soltex_win::wide;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_DATA_PROVIDER_FLAGS, WINTRUST_FILE_INFO,
    WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_DISABLE_MD2_MD4, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WinVerifyTrust,
};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signature {
    Trusted,
    Missing,
    /// Signed, but changed since, withdrawn, or by somebody this PC doesn't trust.
    Untrusted(&'static str),
    /// Windows' own number for what went wrong.
    Failed(i32),
}

impl Signature {
    pub fn trusted(self) -> bool {
        self == Self::Trusted
    }

    /// For the technical details: "Trusted: the signature and its certificates are valid."
    pub fn text(self) -> String {
        match self {
            Self::Trusted => "Trusted: the signature and its certificates are valid.".into(),
            Self::Missing => "Missing: the file isn't signed.".into(),
            Self::Untrusted(why) => format!("Not trusted: {why}"),
            Self::Failed(code) => format!("Unknown: Windows could not check it (0x{code:08X})."),
        }
    }
}

/// `file` is `path`, held open so that it stays the same file. Slow: Windows reads all of it.
pub(crate) fn verify(path: &Path, file: &File) -> Signature {
    let name = wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(name.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        ..Default::default()
    };
    // Certificates that were withdrawn count as far as this PC knows about them; nothing is fetched from the internet.
    let flags = WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT.0 | WTD_DISABLE_MD2_MD4.0 | WTD_CACHE_ONLY_URL_RETRIEVAL.0;
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WINTRUST_DATA_PROVIDER_FLAGS(flags),
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let nobody = HWND(-1isize as *mut _);
    // SAFETY: everything the structures point to outlives both calls; the second one frees what the first one made.
    let result = unsafe {
        let result = WinVerifyTrust(nobody, &mut action, (&raw mut data).cast());
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(nobody, &mut action, (&raw mut data).cast());
        result
    };
    judge(result)
}

fn judge(result: i32) -> Signature {
    match result as u32 {
        0 => Signature::Trusted,
        0x800B_0100 => Signature::Missing,
        0x8009_6010 => Signature::Untrusted("the file was changed after it was signed."),
        0x800B_0111 => Signature::Untrusted("this PC blocks the signer."),
        0x800B_010C => Signature::Untrusted("the signer's certificate was withdrawn."),
        0x800B_0101 => Signature::Untrusted("the signer's certificate has expired."),
        0x800B_0004 | 0x800B_0109 | 0x800B_010A => Signature::Untrusted("this PC doesn't know the signer."),
        0x8009_2026 => Signature::Untrusted("a policy on this PC refuses it."),
        _ => Signature::Failed(result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folder;

    fn check(path: &Path) -> Signature {
        verify(path, &File::open(path).unwrap())
    }

    #[test]
    fn a_signed_program_that_is_changed_is_not_trusted() {
        // Signed in itself, unlike most of Windows, whose signatures are kept in catalogues.
        let signed = soltex_win::paths::windows().join("explorer.exe");
        assert_eq!(check(&signed), Signature::Trusted);

        let folder = Folder::new();
        let mut content = std::fs::read(&signed).unwrap();
        let middle = content.len() / 2;
        content[middle] ^= 1;
        let changed = folder.write("explorer.exe", &content);
        assert!(matches!(check(&changed), Signature::Untrusted(_)), "{:?}", check(&changed));
    }

    #[test]
    fn unsigned_files_are_not_trusted() {
        let folder = Folder::new();
        for (name, content) in [("a.exe", b"MZ no program at all".as_slice()), ("empty.exe", b""), ("a.txt", b"text")] {
            assert!(!check(&folder.write(name, content)).trusted());
        }
        assert_eq!(check(&std::env::current_exe().unwrap()), Signature::Missing);
    }

    #[test]
    fn results_have_words() {
        assert!(judge(0).trusted() && !judge(0x800B_0109_u32 as i32).trusted());
        assert_eq!(judge(0x800B_010C_u32 as i32).text(), "Not trusted: the signer's certificate was withdrawn.");
        assert_eq!(judge(0x8009_2013_u32 as i32).text(), "Unknown: Windows could not check it (0x80092013).");
    }
}
