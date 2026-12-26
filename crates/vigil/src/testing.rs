//! What the tests share. Everything with a window happens on desktops of its own that nobody ever sees.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::displays::pretend::Pretend;
use crate::watch::{News, Post};

/// A file of things to do, one line each, that a test adds to while the lock runs.
#[derive(Clone)]
pub(crate) struct Script {
    pub(crate) file: PathBuf,
    pub(crate) monitors: Arc<Pretend>,
}

impl Script {
    /// Hands them over one at a time, so that what one brings up is there for the next.
    pub(crate) fn follow(&self, post: Post) {
        let file = self.file.clone();
        std::thread::spawn(move || {
            let mut done = 0;
            loop {
                std::thread::sleep(Duration::from_millis(40));
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                // What's after the last line end is still being written.
                let Some((lines, _)) = text.rsplit_once('\n') else { continue };
                if let Some(line) = lines.split('\n').nth(done) {
                    done += 1;
                    post.send(News::Drive(line.to_owned()));
                }
            }
        });
    }
}

/// For this long no new thread gets going, as while a slow driver is being loaded: Windows loads one library at a time, and tells each
/// of them about every thread.
pub(crate) fn hold_the_loader(time: Duration) {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::core::{s, w};
    type Hold = unsafe extern "system" fn(u32, *mut u32, *mut usize) -> i32;
    type LetGo = unsafe extern "system" fn(u32, usize) -> i32;
    let (held, is_held) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).unwrap();
        let hold: Hold = std::mem::transmute(GetProcAddress(ntdll, s!("LdrLockLoaderLock")).unwrap());
        let let_go: LetGo = std::mem::transmute(GetProcAddress(ntdll, s!("LdrUnlockLoaderLock")).unwrap());
        let mut cookie = 0;
        assert_eq!(hold(0, std::ptr::null_mut(), &mut cookie), 0);
        held.send(()).unwrap();
        std::thread::sleep(time);
        let_go(0, cookie);
    });
    is_held.recv().unwrap();
}

pub(crate) mod desktop {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use soltex_win::wide;
    use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, GetThreadDesktop, GetUserObjectInformationW, HDESK, SetThreadDesktop, UOI_NAME,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::core::PCWSTR;

    /// Are this thread's windows and hooks on one of these? Anything that isn't sure says no.
    pub(crate) fn is_hidden() -> bool {
        let mut text = [0u16; 128];
        let (size, room) = (size_of_val(&text) as u32, text.as_mut_ptr().cast());
        let asked = unsafe {
            GetThreadDesktop(GetCurrentThreadId())
                .and_then(|desktop| GetUserObjectInformationW(HANDLE(desktop.0), UOI_NAME, Some(room), size, None))
        };
        asked.is_ok() && soltex_win::from_wide(&text).starts_with(PREFIX)
    }

    const PREFIX: &str = "vigil-test-";

    /// A desktop that isn't on any screen. Gone when this and everything on it are.
    pub(crate) struct Hidden {
        desktop: HDESK,
        pub(crate) name: String,
        before: Option<HDESK>,
    }

    impl Hidden {
        pub(crate) fn new() -> Self {
            static MADE: AtomicU32 = AtomicU32::new(0);
            let name = format!("{PREFIX}{}-{}", std::process::id(), MADE.fetch_add(1, Relaxed));
            let wide = wide(&name);
            let desktop =
                unsafe { CreateDesktopW(PCWSTR(wide.as_ptr()), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None) };
            Self { desktop: desktop.expect("a hidden desktop"), name, before: None }
        }

        /// From here on, until this goes, this thread's windows are there. For a thread without any yet.
        pub(crate) fn for_this_thread() -> Self {
            let mut hidden = Self::new();
            unsafe {
                hidden.before = Some(GetThreadDesktop(GetCurrentThreadId()).expect("this thread's desktop"));
                SetThreadDesktop(hidden.desktop).expect("a thread without windows");
            }
            hidden
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            unsafe {
                if let Some(before) = self.before {
                    let _ = SetThreadDesktop(before);
                }
                let _ = CloseDesktop(self.desktop);
            }
        }
    }
}

/// Programs started on a hidden desktop.
pub(crate) mod hidden_program {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use soltex_win::wide;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess, GetProcessTimes,
        PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess,
    };
    use windows::core::{PCWSTR, PWSTR};

    use crate::win::Handle;

    pub(crate) struct Program {
        process: Handle,
    }

    impl Program {
        /// With these variables on top of this process's own.
        pub(crate) fn start(exe: &Path, arguments: &str, variables: &[(&str, String)], desktop: &str) -> Self {
            let mut line = wide(format!("\"{}\" {arguments}", exe.display()));
            let mut desktop = wide(format!("winsta0\\{desktop}"));
            let mut all: Vec<(OsString, OsString)> =
                std::env::vars_os().filter(|(name, _)| !variables.iter().any(|(ours, _)| name.eq_ignore_ascii_case(ours))).collect();
            all.extend(variables.iter().map(|(name, value)| (name.into(), value.into())));
            all.sort_by_key(|(name, _)| name.to_ascii_uppercase());
            let mut environment: Vec<u16> = Vec::new();
            for (name, value) in all {
                environment.extend(name.encode_wide().chain([u16::from(b'=')]).chain(value.encode_wide()).chain([0]));
            }
            environment.push(0);
            let about = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
            let mut made = PROCESS_INFORMATION::default();
            unsafe {
                CreateProcessW(
                    PCWSTR::null(),
                    Some(PWSTR(line.as_mut_ptr())),
                    None,
                    None,
                    false,
                    CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | ABOVE_NORMAL_PRIORITY_CLASS, // like the real one
                    Some(environment.as_ptr().cast()),
                    PCWSTR::null(),
                    &about,
                    &mut made,
                )
            }
            .expect("a program on the hidden desktop");
            drop(Handle::from(made.hThread));
            Self { process: made.hProcess.into() }
        }

        /// The processor time it has used so far, in milliseconds.
        pub(crate) fn worked_ms(&self) -> f64 {
            let [mut started, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
            unsafe { GetProcessTimes(self.process.raw(), &mut started, &mut ended, &mut kernel, &mut user) }.unwrap();
            let ticks = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)) as f64;
            (ticks(kernel) + ticks(user)) / 10_000.0
        }

        /// `None` if it's still running after this long.
        pub(crate) fn ended(&self, wait_ms: u32) -> Option<u32> {
            let mut code = 0;
            (self.process.signaled(wait_ms) && unsafe { GetExitCodeProcess(self.process.raw(), &mut code) }.is_ok()).then_some(code)
        }

        pub(crate) fn kill(&self) {
            let _ = unsafe { TerminateProcess(self.process.raw(), 99) };
            self.process.signaled(3000);
        }
    }

    impl Drop for Program {
        fn drop(&mut self) {
            if self.ended(0).is_none() {
                self.kill();
            }
        }
    }
}

mod tests {
    use super::desktop::{Hidden, is_hidden};

    #[test]
    fn a_hidden_desktop_is_told_from_the_one_in_use() {
        std::thread::spawn(|| {
            assert!(!is_hidden());
            let hidden = Hidden::for_this_thread();
            assert!(is_hidden());
            drop(hidden);
            assert!(!is_hidden());
        })
        .join()
        .unwrap();
    }
}
