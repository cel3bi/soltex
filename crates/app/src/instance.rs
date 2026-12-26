//! One copy per person and profile.
//!
//! The first copy holds a `Local\` mutex and listens on a pipe of the same name that only this account can open. A later
//! launch sends one command byte. For Quit the running copy answers whether it is quitting, and the later launch waits
//! for its process to end. Names, bytes and exit codes are the same in every version, so setup can close any of them.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE,
    GetLastError, HANDLE, HLOCAL, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, INFINITE, OpenProcess, OpenProcessToken, PROCESS_ACCESS_RIGHTS, ResetEvent, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use soltex_win::wide;

pub const SHOW: u8 = 1;
pub const QUIT: u8 = 2;
pub const AUDIO: u8 = 3;
pub const VIGIL: u8 = 4;
const QUITTING: u8 = 1;
const CANCELLED: u8 = 2;

/// How long `--quit` waits in all, including a question the running copy asks.
pub const QUIT_TIMEOUT: Duration = Duration::from_secs(20);
const EXCHANGE: Duration = Duration::from_secs(2);

/// Exit codes of `Soltex.exe --quit`. Setup and the uninstaller rely on them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitResult {
    Exited = 0,
    NotRunning = 1,
    Cancelled = 2,
    TimedOut = 3,
}

fn owned(handle: HANDLE) -> OwnedHandle {
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn sid() -> windows::core::Result<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let token = owned(token);
        let mut buffer = [0_u64; 32];
        let mut length = 0;
        GetTokenInformation(raw(&token), TokenUser, Some(buffer.as_mut_ptr().cast()), size_of_val(&buffer) as u32, &mut length)?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let result = text.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(result)
    }
}

/// The pipe's name for this account and profile; the mutex adds `Local\`.
pub fn name(profile: Option<&Path>) -> windows::core::Result<String> {
    let profile = profile.map_or_else(|| "DEFAULT".to_owned(), |path| path.to_string_lossy().trim_end_matches('\\').to_uppercase());
    let hash = Sha256::digest(profile.as_bytes());
    let suffix: String = hash.iter().take(8).map(|byte| format!("{byte:02X}")).collect();
    Ok(format!("Soltex.Suite.{}.{suffix}", sid()?))
}

struct Mutex {
    _handle: OwnedHandle,
}

impl Mutex {
    /// The mutex, when no other copy holds it.
    fn acquire(name: &str) -> windows::core::Result<Option<Self>> {
        let text = wide(format!("Local\\{name}"));
        unsafe {
            let handle = match CreateMutexW(None, true, PCWSTR(text.as_ptr())) {
                Ok(handle) => handle,
                // Made by a copy running with other rights.
                Err(error) if error.code() == ERROR_ACCESS_DENIED.to_hresult() => return Ok(None),
                Err(error) => return Err(error),
            };
            let existed = GetLastError() == ERROR_ALREADY_EXISTS;
            let mutex = Self { _handle: owned(handle) };
            // Abandoned: its owner ended without releasing it, so it is ours now.
            let ours = !existed || matches!(WaitForSingleObject(handle, 0), WAIT_OBJECT_0 | WAIT_ABANDONED);
            Ok(ours.then_some(mutex))
        }
    }
}

fn held(name: &str) -> bool {
    // A mutex belongs to the thread that took it, so this asks from another thread than the owner's.
    let name = name.to_owned();
    std::thread::spawn(move || !matches!(Mutex::acquire(&name), Ok(Some(_)))).join().unwrap_or(true)
}

/// Held for as long as this copy is the one.
pub struct Instance {
    _mutex: Mutex,
    stop: Arc<OwnedHandle>,
    listener: Option<JoinHandle<()>>,
}

impl Instance {
    /// `None` when another copy is running. `on_command` runs on a background thread; for [`QUIT`] it returns whether
    /// quitting goes ahead.
    pub fn acquire(name: &str, on_command: impl Fn(u8) -> bool + Send + 'static) -> windows::core::Result<Option<Self>> {
        let Some(mutex) = Mutex::acquire(name)? else { return Ok(None) };
        let stop = Arc::new(owned(unsafe { CreateEventW(None, true, false, None)? }));
        let (pipe, signal) = (format!(r"\\.\pipe\{name}"), Arc::clone(&stop));
        let listener = std::thread::Builder::new()
            .name("instance".to_owned())
            .spawn(move || listen(&pipe, &signal, &on_command))
            .map_err(|_| windows::core::Error::from_thread())?;
        Ok(Some(Self { _mutex: mutex, stop, listener: Some(listener) }))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(raw(&self.stop));
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

fn listen(pipe: &str, stop: &OwnedHandle, on_command: &impl Fn(u8) -> bool) {
    loop {
        let served = serve(pipe, stop, on_command);
        let pause = if served.is_ok() { 0 } else { 250 };
        if unsafe { WaitForSingleObject(raw(stop), pause) } == WAIT_OBJECT_0 {
            return;
        }
    }
}

fn serve(pipe: &str, stop: &OwnedHandle, on_command: &impl Fn(u8) -> bool) -> windows::core::Result<()> {
    // This account only; other people and the network can't open it.
    let rights = wide(format!("D:P(A;;GA;;;{})", sid()?));
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(rights.as_ptr()), SDDL_REVISION_1, &mut descriptor, None)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateNamedPipeW(
            PCWSTR(wide(pipe).as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            16,
            16,
            0,
            Some(&raw const attributes),
        );
        let error = windows::core::Error::from_thread();
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        if handle.is_invalid() {
            return Err(error);
        }
        let server = owned(handle);
        let ready = owned(CreateEventW(None, true, false, None)?);
        exchange(&server, &ready, stop, None, |overlapped| ConnectNamedPipe(handle, Some(overlapped)))?;
        let mut command = [0_u8];
        let read =
            exchange(&server, &ready, stop, Some(EXCHANGE), |overlapped| ReadFile(handle, Some(&mut command), None, Some(overlapped)))?;
        if read == 1 {
            let accepted = on_command(command[0]);
            if command[0] == QUIT {
                let answer = [if accepted { QUITTING } else { CANCELLED }];
                // An old copy that asked may be gone already; that only ends this connection.
                exchange(&server, &ready, stop, Some(EXCHANGE), |overlapped| WriteFile(handle, Some(&answer), None, Some(overlapped)))?;
                // The answer is lost if the pipe closes before it was read.
                let until = Instant::now() + EXCHANGE;
                while PeekNamedPipe(handle, None, 0, None, None, None).is_ok() && Instant::now() < until {
                    if WaitForSingleObject(raw(stop), 20) == WAIT_OBJECT_0 {
                        break;
                    }
                }
            }
        }
        let _ = DisconnectNamedPipe(handle);
        Ok(())
    }
}

/// Runs one overlapped call to its end, the time limit or `stop`, whichever comes first. Returns the bytes moved.
fn exchange(
    pipe: &OwnedHandle,
    ready: &OwnedHandle,
    stop: &OwnedHandle,
    limit: Option<Duration>,
    call: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> windows::core::Result<u32> {
    unsafe {
        let _ = ResetEvent(raw(ready));
        let mut overlapped = OVERLAPPED { hEvent: raw(ready), ..Default::default() };
        if let Err(error) = call(&raw mut overlapped) {
            if error.code() == ERROR_PIPE_CONNECTED.to_hresult() {
                return Ok(0);
            }
            if error.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(error);
            }
            let wait = limit.map_or(INFINITE, |limit| limit.as_millis() as u32);
            if WaitForMultipleObjects(&[raw(ready), raw(stop)], false, wait) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(raw(pipe), Some(&raw const overlapped));
            }
        }
        let mut moved = 0;
        // Waits for a cancelled call too: Windows writes to `overlapped` until it has really ended.
        GetOverlappedResult(raw(pipe), &raw const overlapped, &mut moved, true)?;
        Ok(moved)
    }
}

fn open(name: &str, access: u32, limit: Duration) -> io::Result<OwnedHandle> {
    let path = wide(format!(r"\\.\pipe\{name}"));
    let until = Instant::now() + limit;
    loop {
        let opened = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        };
        match opened {
            Ok(handle) => return Ok(owned(handle)),
            Err(error) => {
                if Instant::now() >= until {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                if error.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                if error.code() == ERROR_PIPE_BUSY.to_hresult() {
                    unsafe {
                        let _ = WaitNamedPipeW(PCWSTR(path.as_ptr()), 100);
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        }
    }
}

fn send_byte(pipe: &OwnedHandle, command: u8) -> bool {
    let mut written = 0;
    unsafe { WriteFile(raw(pipe), Some(&[command]), Some(&mut written), None) }.is_ok() && written == 1
}

/// Passes a command to the running copy. False when it didn't take it in time.
pub fn send(name: &str, command: u8, limit: Duration) -> bool {
    open(name, GENERIC_WRITE.0, limit).is_ok_and(|pipe| send_byte(&pipe, command))
}

/// Asks the running copy to quit and waits until its process has ended, `limit` in all. Shows nothing.
pub fn quit_running_copy(name: &str, limit: Duration) -> QuitResult {
    quit_with(name, limit, wait_for_process)
}

fn quit_with(name: &str, limit: Duration, wait_for_exit: impl Fn(u32, Duration) -> bool) -> QuitResult {
    let until = Instant::now() + limit;
    let left = || until.saturating_duration_since(Instant::now());
    if !held(name) {
        return QuitResult::NotRunning;
    }
    let gone = || if held(name) { QuitResult::TimedOut } else { QuitResult::Exited };
    // A copy from before 1.1 listens for one byte and never answers, so it accepts only a write-only client.
    let (pipe, answers) = match open(name, GENERIC_READ.0 | GENERIC_WRITE.0, left()) {
        Ok(pipe) => (pipe, true),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => match open(name, GENERIC_WRITE.0, left()) {
            Ok(pipe) => (pipe, false),
            Err(_) => return gone(),
        },
        Err(_) => return gone(),
    };
    let mut process = 0;
    let known = unsafe { GetNamedPipeServerProcessId(raw(&pipe), &mut process) }.is_ok();
    if !send_byte(&pipe, QUIT) {
        return gone();
    }
    if answers && answer(&pipe, until) == Some(CANCELLED) {
        return QuitResult::Cancelled;
    }
    drop(pipe);
    let exited = if known {
        wait_for_exit(process, left())
    } else {
        while held(name) && !left().is_zero() {
            std::thread::sleep(Duration::from_millis(100));
        }
        !held(name)
    };
    if exited { QuitResult::Exited } else { QuitResult::TimedOut }
}

/// The running copy's answer; `None` when it closed the pipe or none came in time.
fn answer(pipe: &OwnedHandle, until: Instant) -> Option<u8> {
    loop {
        let mut waiting = 0;
        unsafe { PeekNamedPipe(raw(pipe), None, 0, None, Some(&mut waiting), None) }.ok()?;
        if waiting > 0 {
            let mut byte = [0_u8];
            let mut read = 0;
            unsafe { ReadFile(raw(pipe), Some(&mut byte), Some(&mut read), None) }.ok()?;
            return (read == 1).then_some(byte[0]);
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_process(id: u32, limit: Duration) -> bool {
    match unsafe { OpenProcess(PROCESS_ACCESS_RIGHTS(SYNCHRONIZE.0), false, id) } {
        Ok(handle) => {
            let process = owned(handle);
            unsafe { WaitForSingleObject(raw(&process), limit.as_millis() as u32) == WAIT_OBJECT_0 }
        }
        // Not being allowed to watch it doesn't mean it ended.
        Err(error) => error.code() != ERROR_ACCESS_DENIED.to_hresult(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn unique(tag: &str) -> String {
        format!("SoltexTests.{}.{tag}", std::process::id())
    }

    #[test]
    fn names_are_stable() {
        let default = name(None).unwrap();
        // SHA-256 of "DEFAULT" starts with these bytes; every version looks for this name.
        let hash = Sha256::digest(b"DEFAULT");
        assert!(default.starts_with("Soltex.Suite.S-1-") && default.ends_with(&format!("{:02X}{:02X}", hash[6], hash[7])));
        assert_eq!(name(Some(Path::new(r"C:\a\"))).unwrap(), name(Some(Path::new(r"c:\A"))).unwrap());
        assert_ne!(name(Some(Path::new(r"C:\a"))).unwrap(), default);
    }

    #[test]
    fn a_second_copy_passes_its_command_on() {
        let name = unique("show");
        let (sender, receiver) = mpsc::channel();
        let first = Instance::acquire(&name, move |command| sender.send(command).is_ok()).unwrap().unwrap();
        let other = name.clone();
        std::thread::spawn(move || {
            assert!(Instance::acquire(&other, |_| true).unwrap().is_none());
            assert!(send(&other, SHOW, EXCHANGE));
            assert!(send(&other, AUDIO, EXCHANGE));
        })
        .join()
        .unwrap();
        assert_eq!(receiver.recv_timeout(EXCHANGE).unwrap(), SHOW);
        assert_eq!(receiver.recv_timeout(EXCHANGE).unwrap(), AUDIO);
        drop(first);
        assert!(!held(&name));
        assert!(!send(&name, SHOW, Duration::from_millis(80)));
    }

    #[test]
    fn quit_reports_what_happened() {
        let name = unique("quit");
        assert_eq!(quit_with(&name, EXCHANGE, |_, _| true), QuitResult::NotRunning);
        for (accept, exits, expected) in
            [(false, true, QuitResult::Cancelled), (true, true, QuitResult::Exited), (true, false, QuitResult::TimedOut)]
        {
            let copy = Instance::acquire(&name, move |command| command == QUIT && accept).unwrap().unwrap();
            let asked = name.clone();
            let result = std::thread::spawn(move || {
                quit_with(&asked, Duration::from_secs(5), |id, _| {
                    assert_eq!(id, std::process::id());
                    exits
                })
            });
            assert_eq!(result.join().unwrap(), expected);
            drop(copy);
        }
    }
}
