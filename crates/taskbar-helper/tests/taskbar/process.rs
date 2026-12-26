//! Starts the stand-in for Explorer on a desktop of its own, where nothing it shows can be seen, and talks to it.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use soltex_win::registry::{self, Hive};
use soltex_win::wide;
use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, DESKTOP_CONTROL_FLAGS, SetThreadDesktop};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
    WaitForSingleObject,
};
use windows::core::{Owned, PCWSTR, PWSTR};

/// Tells the copy of this program started for it to be the stand-in.
pub const ROLE: &str = "SOLTEX_TASKBAR_TEST_ROLE";

pub struct Host {
    process: Owned<HANDLE>,
    input: File,
    output: Receiver<String>,
    pub id: u32,
    pub thread: u32,
    pub windows: [isize; 2],
    /// The settings and the files of this test.
    pub key: String,
    pub folder: PathBuf,
    pub name: String,
    /// One at a time: each is a process that draws.
    _turn: MutexGuard<'static, ()>,
}

fn pipe() -> (Owned<HANDLE>, Owned<HANDLE>) {
    let inherit =
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, bInheritHandle: true.into(), ..Default::default() };
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    unsafe {
        CreatePipe(&mut read, &mut write, Some(&inherit), 0).unwrap();
        (Owned::new(read), Owned::new(write))
    }
}

/// This end stays with the test.
fn keep(handle: Owned<HANDLE>) -> File {
    unsafe {
        SetHandleInformation(*handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).unwrap();
        let raw = handle.0;
        std::mem::forget(handle);
        OwnedHandle::from_raw_handle(raw).into()
    }
}

impl Host {
    /// `None` where Windows cannot host XAML, such as Windows Server without its desktop parts.
    pub fn start(name: &str) -> Option<Self> {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let unique = format!("{name}-{}", std::process::id());
        unsafe {
            let desktop = wide(format!("SoltexTests-{unique}"));
            const GENERIC_ALL: u32 = 0x1000_0000;
            let handle =
                CreateDesktopW(PCWSTR(desktop.as_ptr()), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL, None).unwrap();
            // The hook that loads the helper has to be set from the same desktop. It goes away with its last process.
            SetThreadDesktop(handle).unwrap();

            let ((child_input, input), (output, child_output)) = (pipe(), pipe());
            let (input, output) = (keep(input), keep(output));
            let mut desktop = desktop;
            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: *child_input,
                hStdOutput: *child_output,
                hStdError: *child_output,
                ..Default::default()
            };
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let program = std::env::current_exe().unwrap();
            let mut command = wide(format!("\"{}\" --exact stand_in --ignored --nocapture", program.display()));
            let mut started = PROCESS_INFORMATION::default();
            // SAFETY: the tests take turns, and nothing else here reads the environment meanwhile.
            std::env::set_var(ROLE, "explorer");
            let result = CreateProcessW(
                None,
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                PROCESS_CREATION_FLAGS(CREATE_NO_WINDOW),
                None,
                None,
                &startup,
                &mut started,
            );
            std::env::remove_var(ROLE);
            result.unwrap();
            drop(Owned::new(started.hThread));
            let process = Owned::new(started.hProcess);
            drop((child_input, child_output));

            let (sender, lines) = channel();
            std::thread::spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
            let folder = std::env::temp_dir().join(format!("soltex-taskbar-{unique}"));
            let key = format!(r"Software\SoltexTests\{}\taskbar-{name}", std::process::id());
            let mut host = Self {
                process,
                input,
                output: lines,
                id: started.dwProcessId,
                thread: 0,
                windows: [0; 2],
                key,
                folder,
                name: unique,
                _turn: turn,
            };
            loop {
                let line = host.line();
                if let Some(why) = line.strip_prefix("unsupported ") {
                    eprintln!("NOT CHECKED: Windows cannot host XAML here: {why}");
                    return None;
                }
                // The test runner of the copy says a few things of its own first.
                let Some(ready) = line.strip_prefix("ready ") else { continue };
                let numbers: Vec<isize> = ready.split(' ').map(|number| number.parse().unwrap()).collect();
                (host.thread, host.windows) = (numbers[1] as u32, [numbers[2], numbers[3]]);
                break;
            }
            host.wait_for("size 1", "1200x48");
            host.wait_for("size 2", "800x48");
            Some(host)
        }
    }

    fn line(&self) -> String {
        self.output.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| {
            let mut code = 0;
            unsafe { GetExitCodeProcess(*self.process, &mut code) }.unwrap();
            panic!("the stand-in does not answer (exit code 0x{code:08X}, 0x103 = still running)\n{}", self.log())
        })
    }

    pub fn ask(&mut self, command: &str) -> String {
        writeln!(self.input, "{command}").unwrap();
        self.line()
    }

    pub fn wait_for(&mut self, command: &str, expected: &str) {
        let mut seen = String::new();
        for _ in 0..100 {
            seen = self.ask(command);
            if seen == expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{command}: expected {expected}, saw {seen}\n{}", self.log());
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.folder.join("helper.log")).unwrap_or_default()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = writeln!(self.input, "quit");
        unsafe {
            if WaitForSingleObject(*self.process, 5000).0 != 0 {
                let _ = TerminateProcess(*self.process, 1);
                WaitForSingleObject(*self.process, 5000);
            } else if !std::thread::panicking() {
                let mut code = 1;
                let _ = GetExitCodeProcess(*self.process, &mut code);
                assert_eq!(code, 0, "the stand-in did not end cleanly");
            }
        }
        let _ = registry::delete_tree(Hive::CurrentUser, &self.key);
        // The tests take turns, so nothing else of this program is in there.
        if let Some((all, _)) = self.key.rsplit_once('\\')
            && registry::subkeys(Hive::CurrentUser, all).is_ok_and(|keys| keys.is_empty())
        {
            let _ = registry::delete_tree(Hive::CurrentUser, all);
        }
        // Windows may hold on to a DLL for a moment after the last program that had it loaded has ended.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.folder).is_ok() || !self.folder.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
