//! Windows' own lock, and ending the session.

use windows::Win32::Foundation::{ERROR_ACCOUNT_RESTRICTION, GetLastError, HANDLE};
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SESSION, WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows::core::PWSTR;

use soltex_win::from_wide;

use crate::home::Home;

/// What the lock can do to the Windows session, and see of it. Only [`Windows`] really does any of it.
pub(crate) trait Power: Send + Sync {
    /// Hands over to the real Windows lock.
    fn lock_windows(&self, reason: &str);
    /// Forces the PC off. Apps are closed without saving.
    fn shut_down(&self, reason: &str);
    /// Signs out of Windows. Apps are closed without saving.
    fn sign_out(&self, reason: &str);
    /// Is this Windows session locked right now? `None`: can't tell.
    fn session_locked(&self) -> Option<bool>;
    /// The desktop that has the keyboard, if it isn't the ordinary one: Ctrl+Alt+Del, UAC or the Windows lock owns the screen.
    fn secure_desktop(&self) -> Option<String>;
    fn uac_prompt(&self) -> bool;
    /// Stops the mouse pointer from being drawn. Someone connected with RustDesk still sees theirs. Without this a moving pointer
    /// lights up a TV. Windows brings it back by itself if Vigil dies. On the lock's own thread, and again every so often.
    /// False if it couldn't be.
    fn pointer(&self, show: bool) -> bool;
}

/// The real thing. Not in test builds at all.
#[cfg(not(test))]
pub(crate) struct Windows(pub(crate) Home);

/// Says what it would have done. For trying the lock out.
pub(crate) struct Harmless {
    pub(crate) home: Home,
    /// Nobody is at the desktop this runs on, so whatever the real one is doing means nothing.
    pub(crate) hidden: bool,
}

impl Power for Harmless {
    fn lock_windows(&self, reason: &str) {
        self.home.log(format!("Windows lock requested: {reason}"));
        self.home.log("TEST: LockWorkStation skipped.");
    }
    fn shut_down(&self, reason: &str) {
        self.home.log(format!("Shutdown requested: {reason}"));
        self.home.log("TEST: shutdown skipped.");
    }
    fn sign_out(&self, reason: &str) {
        self.home.log(format!("Sign-out requested: {reason}"));
        self.home.log("TEST: sign-out skipped.");
    }
    fn session_locked(&self) -> Option<bool> {
        if self.hidden { Some(false) } else { session_locked() }
    }
    fn secure_desktop(&self) -> Option<String> {
        if self.hidden { None } else { secure_desktop() }
    }
    fn uac_prompt(&self) -> bool {
        !self.hidden && uac_prompt()
    }
    fn pointer(&self, show: bool) -> bool {
        self.hidden || pointer(show)
    }
}

#[cfg(not(test))]
impl Power for Windows {
    fn lock_windows(&self, reason: &str) {
        use windows::Win32::System::RemoteDesktop::WTSDisconnectSession;
        use windows::Win32::System::Shutdown::LockWorkStation;
        self.0.log(format!("Windows lock requested: {reason}"));
        if let Err(error) = unsafe { LockWorkStation() } {
            self.0.log(format!("LockWorkStation failed ({error}); disconnecting the session instead."));
            if let Err(error) = unsafe { WTSDisconnectSession(None, WTS_CURRENT_SESSION, false) } {
                self.0.log(format!("That failed too: {error}"));
            }
        }
    }

    fn shut_down(&self, reason: &str) {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Shutdown::{
            EWX_FORCE, EWX_POWEROFF, ExitWindowsEx, InitiateShutdownW, SHTDN_REASON_MINOR_SECURITY, SHUTDOWN_FORCE_OTHERS,
            SHUTDOWN_FORCE_SELF, SHUTDOWN_POWEROFF,
        };
        use windows::core::PCWSTR;
        self.0.log(format!("Shutdown requested: {reason}"));
        allow_shutdown();
        let message = soltex_win::wide(format!("Vigil: {reason}"));
        let flags = SHUTDOWN_POWEROFF | SHUTDOWN_FORCE_OTHERS | SHUTDOWN_FORCE_SELF;
        let result = unsafe { InitiateShutdownW(PCWSTR::null(), PCWSTR(message.as_ptr()), 0, flags, SHTDN_REASON_MINOR_SECURITY) };
        if result == ERROR_SUCCESS.0 {
            return;
        }
        self.0.log(format!("InitiateShutdown failed: {result}"));
        let Err(error) = (unsafe { ExitWindowsEx(EWX_POWEROFF | EWX_FORCE, SHTDN_REASON_MINOR_SECURITY) }) else { return };
        self.0.log(format!("ExitWindowsEx failed: {error}"));
        if !crate::win::run_quietly("shutdown.exe", &["/s", "/f", "/t", "0"], std::time::Duration::from_secs(5)) {
            self.0.log("shutdown.exe failed.");
        }
    }

    fn sign_out(&self, reason: &str) {
        use windows::Win32::System::Shutdown::{EWX_FORCE, EWX_LOGOFF, ExitWindowsEx, SHTDN_REASON_MINOR_SECURITY};
        self.0.log(format!("Sign-out requested: {reason}"));
        if let Err(error) = unsafe { ExitWindowsEx(EWX_LOGOFF | EWX_FORCE, SHTDN_REASON_MINOR_SECURITY) } {
            self.0.log(format!("Sign-out failed ({error}); locking Windows instead."));
            self.lock_windows(reason);
        }
    }

    fn session_locked(&self) -> Option<bool> {
        session_locked()
    }

    fn secure_desktop(&self) -> Option<String> {
        secure_desktop()
    }

    fn uac_prompt(&self) -> bool {
        uac_prompt()
    }

    fn pointer(&self, show: bool) -> bool {
        pointer(show)
    }
}

/// Shows or hides it. Not in a test: there's one pointer, and it's the owner's.
fn pointer(show: bool) -> bool {
    use windows::Win32::UI::Magnification::{MagInitialize, MagShowSystemCursor, MagUninitialize};
    thread_local! {
        static STARTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if cfg!(test) || (show && !STARTED.get()) {
        return true;
    }
    unsafe {
        if show {
            STARTED.set(false);
            let shown = MagShowSystemCursor(true).as_bool();
            let _ = MagUninitialize();
            return shown;
        }
        if !STARTED.get() {
            STARTED.set(MagInitialize().as_bool());
        }
        STARTED.get() && MagShowSystemCursor(false).as_bool()
    }
}

#[cfg(not(test))]
fn allow_shutdown() {
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = HANDLE::default();
    let mut privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES { Attributes: SE_PRIVILEGE_ENABLED, ..Default::default() }],
    };
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        let token: crate::win::Handle = token.into();
        if LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut privileges.Privileges[0].Luid).is_ok() {
            let _ = AdjustTokenPrivileges(token.raw(), false, Some(&privileges), 0, None, None);
        }
    }
}

fn session_locked() -> Option<bool> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0;
    unsafe { WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes) }.ok()?;
    // WTSINFOEXW: a level, then (aligned to 8) the session's id, its state, and its flags at 16.
    let flags = (bytes >= 20).then(|| unsafe { buffer.0.byte_add(16).cast::<i32>().read_unaligned() });
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    match flags {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

fn secure_desktop() -> Option<String> {
    let Ok(desktop) = (unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) }) else {
        return Some("(secure)".into());
    };
    let mut text = [0u16; 64];
    let named =
        unsafe { GetUserObjectInformationW(HANDLE(desktop.0), UOI_NAME, Some(text.as_mut_ptr().cast()), size_of_val(&text) as u32, None) }
            .is_ok();
    let _ = unsafe { CloseDesktop(desktop) };
    let name = from_wide(&text);
    (named && !name.eq_ignore_ascii_case("Default")).then_some(name)
}

fn uac_prompt() -> bool {
    !crate::win::processes_named("consent.exe").is_empty()
}

/// Keeps the PC awake, and the video outputs on if wanted. For as long as this thread lives, or until [`let_sleep`].
pub(crate) fn keep_awake(displays: bool) -> bool {
    if cfg!(test) {
        return true;
    }
    let flags = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
    unsafe { SetThreadExecutionState(if displays { flags | ES_DISPLAY_REQUIRED } else { flags }) }.0 != 0
}

pub(crate) fn let_sleep() {
    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
}

/// True if this account has no Windows password. Ctrl+Alt+Del always gets to Windows' own sign-in, and without a password that
/// lets anyone in. Asks by signing in with none, which Windows counts as a wrong password: ask once, not over and over.
pub fn no_windows_password() -> bool {
    use windows::Win32::Security::{LOGON32_LOGON_NETWORK, LOGON32_PROVIDER_DEFAULT, LogonUserW};
    use windows::core::{PCWSTR, w};
    if cfg!(test) {
        return false;
    }
    let Some(user) = std::env::var_os("USERNAME") else { return false };
    let user = soltex_win::wide(user);
    let mut token = HANDLE::default();
    match unsafe { LogonUserW(PCWSTR(user.as_ptr()), w!("."), w!(""), LOGON32_LOGON_NETWORK, LOGON32_PROVIDER_DEFAULT, &mut token) } {
        Ok(()) => {
            drop(crate::win::Handle::from(token));
            true
        }
        // "Blank passwords aren't allowed" for this kind of sign-in, so it was right.
        Err(_) => unsafe { GetLastError() == ERROR_ACCOUNT_RESTRICTION },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn trying_it_out_does_nothing_but_say_so() {
        let home = Scratch::new();
        let power = Harmless { home: home.clone(), hidden: true };
        power.lock_windows("a");
        power.shut_down("b");
        power.sign_out("c");
        assert_eq!((power.session_locked(), power.secure_desktop(), power.uac_prompt()), (Some(false), None, false));
        for said in ["Windows lock requested: a", "TEST: LockWorkStation skipped.", "TEST: shutdown skipped.", "TEST: sign-out skipped."] {
            assert!(home.log_text().contains(said));
        }
    }
}
