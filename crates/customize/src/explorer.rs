//! Restarts File Explorer when the user asks, and remembers that a change waits for it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

use soltex_win::{from_wide, paths};

/// What to say when File Explorer didn't come back.
pub const RESTART_FAILED: &str = "File Explorer did not come back by itself. Press Ctrl+Shift+Esc, choose Run new task, and type explorer.";

const POLL: Duration = Duration::from_millis(100);

/// The shell of the signed-in user.
trait Shell {
    /// File Explorer processes of this session.
    fn running(&self) -> Vec<u32>;
    /// Ends these processes and waits a moment for them to go.
    fn stop(&self, processes: &[u32]);
    fn start(&self) -> bool;
    fn wait(&self, time: Duration);
}

/// Restarts File Explorer for this session only. `false` when it did not come back. Slow (up to 13 seconds): call from a
/// worker thread, and only when the user asks.
pub fn restart_explorer() -> bool {
    restart(&WindowsShell)
}

fn restart(shell: &dyn Shell) -> bool {
    let old = shell.running();
    shell.stop(&old);
    // One that could not be ended is not File Explorer coming back.
    let back = |tries| {
        (0..tries).any(|_| {
            shell.wait(POLL);
            shell.running().iter().any(|id| !old.contains(id))
        })
    };
    // Windows normally starts the shell again by itself.
    back(30) || (shell.start() && back(50))
}

struct WindowsShell;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn session(process: u32) -> Option<u32> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(process, &mut session) }.ok().map(|()| session)
}

impl Shell for WindowsShell {
    fn running(&self) -> Vec<u32> {
        let mut found = Vec::new();
        let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return found };
        let snapshot = Handle(snapshot);
        let ours = session(unsafe { GetCurrentProcessId() });
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        while more.is_ok() {
            if from_wide(&entry.szExeFile).eq_ignore_ascii_case("explorer.exe") && session(entry.th32ProcessID) == ours {
                found.push(entry.th32ProcessID);
            }
            more = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        found
    }

    fn stop(&self, processes: &[u32]) {
        let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
        let open = |id: &u32| unsafe { OpenProcess(access, false, *id) }.ok().map(Handle);
        let handles: Vec<Handle> = processes.iter().filter_map(open).collect();
        for handle in &handles {
            // Windows starts the shell again only when it didn't end with 0 or 1.
            unsafe {
                let _ = TerminateProcess(handle.0, u32::MAX);
            }
        }
        let until = Instant::now() + Duration::from_secs(5);
        for handle in &handles {
            let left = until.saturating_duration_since(Instant::now()).as_millis() as u32;
            if unsafe { WaitForSingleObject(handle.0, left) } != WAIT_OBJECT_0 {
                return;
            }
        }
    }

    fn start(&self) -> bool {
        std::process::Command::new(paths::windows().join("explorer.exe")).spawn().is_ok()
    }

    fn wait(&self, time: Duration) {
        thread::sleep(time);
    }
}

/// Whether a change made in the app waits for File Explorer to restart. One for the whole app, so restarting it from any
/// page clears the reminder on all of them.
#[derive(Default)]
pub struct RestartReminder {
    pending: AtomicBool,
    restarting: AtomicBool,
}

impl RestartReminder {
    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    pub fn restarting(&self) -> bool {
        self.restarting.load(Ordering::Acquire)
    }

    /// Call after a change with [`TakesEffect::ExplorerRestart`](crate::TakesEffect::ExplorerRestart) went through.
    pub fn set(&self, pending: bool) {
        self.pending.store(pending, Ordering::Release);
    }

    /// Restarts File Explorer, one restart at a time, and clears the reminder when it came back. `None` when a restart is
    /// already running; `Some(false)` when File Explorer didn't come back ([`RESTART_FAILED`]). Slow: call from a worker
    /// thread.
    pub fn restart(&self) -> Option<bool> {
        self.restart_with(restart_explorer)
    }

    fn restart_with(&self, restart: impl FnOnce() -> bool) -> Option<bool> {
        if self.restarting.swap(true, Ordering::AcqRel) {
            return None;
        }
        let back = restart();
        if back {
            self.set(false);
        }
        self.restarting.store(false, Ordering::Release);
        Some(back)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A shell that comes back after some polls, by itself or once started.
    struct FakeShell {
        running: RefCell<Vec<u32>>,
        returns_after: Option<u32>,
        needs_start: bool,
        state: RefCell<(u32, bool)>,
    }

    impl FakeShell {
        fn new(returns_after: Option<u32>, needs_start: bool) -> Self {
            Self { running: RefCell::new(vec![7, 8]), returns_after, needs_start, state: RefCell::default() }
        }
    }

    impl Shell for FakeShell {
        fn running(&self) -> Vec<u32> {
            self.running.borrow().clone()
        }
        fn stop(&self, processes: &[u32]) {
            assert_eq!(processes, [7, 8]);
            // Process 8 can't be ended.
            self.running.borrow_mut().retain(|id| *id == 8);
        }
        fn start(&self) -> bool {
            *self.state.borrow_mut() = (0, true);
            self.needs_start
        }
        fn wait(&self, time: Duration) {
            assert_eq!(time, POLL);
            let mut state = self.state.borrow_mut();
            state.0 += 1;
            if state.1 == self.needs_start && Some(state.0) == self.returns_after {
                self.running.borrow_mut().push(9);
            }
        }
    }

    #[test]
    fn starts_the_shell_only_when_windows_does_not() {
        let shell = FakeShell::new(Some(4), false);
        assert!(restart(&shell) && !shell.state.borrow().1);
        let shell = FakeShell::new(Some(4), true);
        assert!(restart(&shell) && shell.state.borrow().1);
        // The process that could not be ended is not the shell coming back.
        assert!(!restart(&FakeShell::new(None, true)));
        assert!(!restart(&FakeShell::new(None, false)));
    }

    #[test]
    fn the_reminder_clears_only_when_explorer_came_back() {
        let reminder = RestartReminder::default();
        assert!(!reminder.pending());
        reminder.set(true);
        assert_eq!(reminder.restart_with(|| false), Some(false));
        assert!(reminder.pending() && !reminder.restarting());
        let busy = reminder.restart_with(|| {
            assert!(reminder.restarting());
            reminder.restart_with(|| panic!("a second restart ran")).is_none()
        });
        assert_eq!(busy, Some(true));
        assert!(!reminder.pending());
    }

    #[test]
    fn finds_only_this_sessions_shell() {
        let ours = session(std::process::id());
        assert!(WindowsShell.running().iter().all(|id| session(*id).is_none_or(|s| Some(s) == ours)));
    }
}
