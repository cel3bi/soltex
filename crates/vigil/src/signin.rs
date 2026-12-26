//! What the Windows sign-in component, its setup and the lock agree on. The component runs inside Windows' sign-in screen as SYSTEM
//! and reads its store from the registry; setup writes that store, as administrator. Nothing here changes anything.

use soltex_win::registry::{self, Hive};

use crate::config::{Credential, VigilConfig};

/// The sign-in component, as Windows knows it.
pub const CLSID: &str = "{F6BDFEE3-0894-46D6-B895-973E9FF02B48}";
/// The same, as a number.
pub const CLSID_VALUE: u128 = 0xF6BDFEE3_0894_46D6_B895_973E9FF02B48;
pub const NAME: &str = "Vigil";
/// The label next to its tile.
pub const LABEL: &str = "Vigil PIN";

/// In `Program Files`, where only administrators can write.
pub const INSTALL_FOLDER: &str = "Vigil";
pub const PROVIDER_FILE: &str = "VigilCredentialProvider.dll";

/// Under `HKEY_LOCAL_MACHINE`. Tells Windows there's another way to sign in.
pub const PROVIDER_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Authentication\Credential Providers\{F6BDFEE3-0894-46D6-B895-973E9FF02B48}";
/// Under `HKEY_LOCAL_MACHINE`. Its `InprocServer32` is the file, with `ThreadingModel` `Apartment`.
pub const COM_KEY: &str = r"SOFTWARE\Classes\CLSID\{F6BDFEE3-0894-46D6-B895-973E9FF02B48}";
/// Under `HKEY_LOCAL_MACHINE`. Full access for SYSTEM and administrators, none for anyone else, nothing inherited.
pub const STORE_KEY: &str = r"SOFTWARE\Vigil\SignIn";

/// The values in [`STORE_KEY`].
pub mod store {
    /// Text: the one user the tile is offered to.
    pub const USER_SID: &str = "UserSid";
    /// Text: this computer's name.
    pub const DOMAIN: &str = "Domain";
    /// Text: the user's name.
    pub const USER: &str = "User";
    /// Text: the TPM key's name. Missing: [`super::FIRST_KEY_NAME`].
    pub const KEY_NAME: &str = "KeyName";
    /// Binary: the Windows password (UTF-16, no terminator), encrypted with that key, RSA-OAEP with SHA-256.
    pub const SECRET: &str = "Secret";
    /// Number: wrong PINs since the last right one.
    pub const FAILURES: &str = "Failures";
    /// 64-bit number: when the last wrong one was, as a UTC `FILETIME`.
    pub const LAST_FAILURE: &str = "LastFailure";
    /// Number: 1 switches the component off by hand.
    pub const DISABLED: &str = "Disabled";
    /// Number: 1 once Windows has turned the stored password down. It stays off until setup is run again.
    pub const STALE: &str = "Stale";
    /// Number: 1 for Vigil's own full-screen sign-in.
    pub const OVERLAY: &str = "Overlay";
    /// Number: 1 while that is up. Found at 1, the last one never closed, so this sign-in is plain Windows.
    pub const OVERLAY_OPEN: &str = "OverlayOpen";
}

/// The longest each value may be, in characters (bytes for the secret). Anything longer isn't ours.
pub const MAX_SID: usize = 192;
pub const MAX_NAME: usize = 257;
pub const MAX_KEY_NAME: usize = 128;
pub const MAX_SECRET: usize = 1024;
pub const MAX_WINDOWS_PASSWORD: usize = 260;

/// An early setup used one key name for everything.
pub const FIRST_KEY_NAME: &str = "Vigil-SignIn-v1";
const KEY_PREFIX: &str = "Vigil-SignIn-";

/// The name for a new TPM key. Every setup makes one, and only then lets go of the old one.
pub fn new_key_name() -> String {
    let now = crate::clock::utc_now();
    format!("{KEY_PREFIX}{:04}{:02}{:02}{:02}{:02}{:02}", now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond)
}

/// After five wrong PINs each next try has to wait: this many milliseconds more. Both times are UTC `FILETIME`s.
pub fn wait_ms(failures: u32, last_failure: u64, now: u64) -> u64 {
    const FREE_TRIES: u32 = 4;
    const STEP_MS: u64 = 30_000;
    let wait = u64::from(failures.saturating_sub(FREE_TRIES)) * STEP_MS;
    // A clock that was set back doesn't make it longer than it ever was.
    let since = now.saturating_sub(last_failure) / 10_000;
    wait.saturating_sub(since)
}

/// Is Windows sign-in with the Vigil PIN set up on this PC?
pub fn is_installed() -> bool {
    registry::key_exists(Hive::LocalMachine, PROVIDER_KEY)
}

/// Does the lock's PIN also sign in to Windows? Then changing one here would leave the other behind.
pub fn shares_pin(config: &VigilConfig) -> bool {
    config.credential == Credential::Pin && is_installed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_id_everywhere() {
        let digits: String = CLSID.chars().filter(char::is_ascii_hexdigit).collect();
        assert_eq!(u128::from_str_radix(&digits, 16).unwrap(), CLSID_VALUE);
        assert!(PROVIDER_KEY.ends_with(CLSID) && COM_KEY.ends_with(CLSID));
    }

    #[test]
    fn each_try_after_the_fifth_waits_longer() {
        let second = 10_000_000;
        assert_eq!(wait_ms(4, 0, 0), 0);
        assert_eq!(wait_ms(5, 0, 0), 30_000);
        assert_eq!(wait_ms(5, 0, 10 * second), 20_000);
        assert_eq!(wait_ms(5, 0, 30 * second), 0);
        assert_eq!(wait_ms(7, 100 * second, 90 * second), 90_000); // the clock went back
    }

    #[test]
    fn keys_have_names_of_their_own() {
        let name = new_key_name();
        assert!(name.len() == KEY_PREFIX.len() + 14 && name.len() < MAX_KEY_NAME, "{name}");
        assert!(name[KEY_PREFIX.len()..].bytes().all(|b| b.is_ascii_digit()));
    }
}
