//! RustDesk while locked. The owner connects from another computer and uses the desktop while the physical screens stay black and
//! the physical keyboard and mouse stay blocked.
//!
//! RustDesk marks everything it types and clicks, and while someone is connected it runs its connection manager
//! (`RustDesk.exe --cm`) in this session. Vigil uses both. Only software already running on this PC can send injected input, so
//! nobody at the keyboard can fake the mark.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::Duration;

use windows::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
use windows::Win32::Foundation::{HANDLE, UNICODE_STRING};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::clock::tick_ms;
use crate::win::{Handle, Process, exe_of, processes_named, stem};

/// What RustDesk puts in the "extra information" of its input.
const MARK: usize = 100;
/// How long after its last key or mouse move a session still counts as in use.
const HOLD: i64 = 120_000;
/// And how long if someone is still connected.
const HOLD_CONNECTED: i64 = 10 * 60_000;
const LONG_AGO: i64 = i64::MIN / 2;

pub(crate) struct Remote {
    /// The owner allows it. Off: nothing counts as RustDesk.
    enabled: bool,
    last_input: AtomicI64,
    connected: AtomicBool,
    /// Off during the alarm, so whoever is connected can type the PIN at Vigil instead of at the desktop.
    allowed: AtomicBool,
}

impl Remote {
    pub(crate) fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self { enabled, last_input: LONG_AGO.into(), connected: false.into(), allowed: true.into() })
    }

    /// Keeps an eye on RustDesk's connection manager for as long as this `Remote` is around.
    pub(crate) fn watch(self: &Arc<Self>) {
        if !self.enabled {
            return;
        }
        let me: Weak<Self> = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("Vigil remote".into()).spawn(move || {
            while let Some(remote) = me.upgrade() {
                remote.connected.store(connection_manager_running(), Relaxed);
                drop(remote);
                std::thread::sleep(Duration::from_millis(1500));
            }
        });
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn allowed(&self) -> bool {
        self.allowed.load(Relaxed)
    }

    pub(crate) fn allow(&self, yes: bool) {
        self.allowed.store(yes, Relaxed);
    }

    /// Milliseconds since RustDesk last typed or moved the mouse.
    pub(crate) fn since_input(&self) -> i64 {
        tick_ms() - self.last_input.load(Relaxed)
    }

    /// The owner is using the PC over RustDesk. Only real input from it starts this: the connection manager also runs for attempts
    /// that never got past the password, so on its own it proves nothing and only stretches the time.
    pub(crate) fn active(&self) -> bool {
        let since = self.since_input();
        self.enabled && (since < HOLD || self.connected.load(Relaxed) && since < HOLD_CONNECTED)
    }

    /// Did this key or mouse event come from RustDesk? Injected and marked, or injected while a session is in use.
    pub(crate) fn sent(&self, injected: bool, extra: usize) -> bool {
        if !injected || !self.enabled {
            return false;
        }
        if extra != MARK {
            return self.connected.load(Relaxed) && self.active();
        }
        self.last_input.store(tick_ms(), Relaxed);
        true
    }
}

/// Does this process run as admin? Vigil's hooks don't see physical keys while such a window has focus. Can't tell counts as yes.
pub(crate) fn is_elevated(process: u32) -> bool {
    let Some(process) = Process::open(process, PROCESS_QUERY_LIMITED_INFORMATION) else { return true };
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(process.handle().raw(), TOKEN_QUERY, &mut token) }.is_err() {
        return true;
    }
    let token: Handle = token.into();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    let asked = unsafe {
        GetTokenInformation(token.raw(), TokenElevation, Some((&raw mut elevation).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut size)
    };
    asked.is_err() || elevation.TokenIsElevated != 0
}

/// What to call this process: "chrome".
pub(crate) fn name_of(process: u32) -> String {
    exe_of(process).map_or_else(|| "Another window".into(), |exe| stem(&exe))
}

/// Is this process the RustDesk installed in Program Files, a folder only admins can write to?
pub(crate) fn is_rustdesk(process: u32) -> bool {
    exe_of(process).is_some_and(|exe| is_rustdesk_exe(&exe))
}

fn is_rustdesk_exe(exe: &Path) -> bool {
    let installed = soltex_win::paths::program_files().map(|folder| folder.join("RustDesk").join("RustDesk.exe"));
    installed.is_some_and(|installed| installed.as_os_str().eq_ignore_ascii_case(exe))
}

fn connection_manager_running() -> bool {
    processes_named("rustdesk.exe").into_iter().filter_map(|id| Process::open(id, PROCESS_QUERY_LIMITED_INFORMATION)).any(|process| {
        process.exe().is_some_and(|exe| is_rustdesk_exe(&exe)) && command_line(&process).is_some_and(|line| line.contains("--cm"))
    })
}

/// The process's command line. Needs only the right to ask about it.
fn command_line(process: &Process) -> Option<String> {
    const COMMAND_LINE: PROCESSINFOCLASS = PROCESSINFOCLASS(60);
    let handle = process.handle().raw();
    let mut size = 0;
    let _ = unsafe { NtQueryInformationProcess(handle, COMMAND_LINE, std::ptr::null_mut(), 0, &mut size) };
    if !(1..=65_536).contains(&size) {
        return None;
    }
    // A UNICODE_STRING, followed by the text it points to. In u64s, so it's aligned for it.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let asked = unsafe { NtQueryInformationProcess(handle, COMMAND_LINE, buffer.as_mut_ptr().cast(), size, &mut size) };
    if asked.is_err() || (size as usize) < size_of::<UNICODE_STRING>() {
        return None;
    }
    let text = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
    if text.Buffer.is_null() {
        return None;
    }
    Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text.Buffer.0, usize::from(text.Length) / 2) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_marked_input_starts_a_session() {
        let remote = Remote::new(true);
        assert!(!remote.active());
        assert!(!remote.sent(false, MARK)); // a real key can't carry the mark
        assert!(!remote.sent(true, 0));
        remote.connected.store(true, Relaxed);
        assert!(!remote.active() && !remote.sent(true, 0)); // connected proves nothing
        assert!(remote.sent(true, MARK));
        assert!(remote.active() && remote.sent(true, 0));
        remote.last_input.store(tick_ms() - HOLD - 1, Relaxed);
        assert!(remote.active()); // still connected
        remote.connected.store(false, Relaxed);
        assert!(!remote.active());
        remote.connected.store(true, Relaxed);
        remote.last_input.store(tick_ms() - HOLD_CONNECTED - 1, Relaxed);
        assert!(!remote.active());
    }

    #[test]
    fn turned_off_nothing_counts() {
        let remote = Remote::new(false);
        remote.connected.store(true, Relaxed);
        assert!(!remote.sent(true, MARK) && !remote.active());
    }

    #[test]
    fn what_a_process_is() {
        let me = std::process::id();
        assert!(name_of(me).to_lowercase().starts_with("soltex_vigil"));
        assert!(!is_rustdesk(me));
        assert_eq!(name_of(0), "Another window");
        assert!(is_elevated(0)); // can't tell
        let process = Process::open(me, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        assert!(command_line(&process).unwrap().to_lowercase().contains("soltex_vigil"));
    }
}
