//! Handles, events, shared memory and processes, always let go of.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcess, GetCurrentThreadId, GetProcessIdOfThread, GetProcessTimes,
    OpenEventW, OpenMutexW, OpenProcess, OpenThread, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE,
    TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR, Result};

use soltex_win::{from_wide, wide};

/// Something to close.
#[derive(Debug)]
pub(crate) struct Handle(HANDLE);

// A kernel handle can be used and closed from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }

    /// Has it been set, or has the process ended?
    pub(crate) fn signaled(&self, wait_ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, wait_ms) == WAIT_OBJECT_0 }
    }
}

impl From<HANDLE> for Handle {
    fn from(handle: HANDLE) -> Self {
        Self(handle)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A named event, or one of our own.
pub(crate) struct Event(Handle);

impl Event {
    /// Resets by itself once someone has seen it.
    pub(crate) fn new() -> Result<Self> {
        Ok(Self(unsafe { CreateEventW(None, false, false, None) }?.into()))
    }

    pub(crate) fn named(name: &str, stays_set: bool) -> Result<Self> {
        let name = wide(name);
        Ok(Self(unsafe { CreateEventW(None, stays_set, false, PCWSTR(name.as_ptr())) }?.into()))
    }

    /// One that someone else made. `None` if there isn't one.
    pub(crate) fn open(name: &str) -> Option<Self> {
        let name = wide(name);
        unsafe { OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) }
            .ok()
            .map(|handle| Self(handle.into()))
    }

    pub(crate) fn set(&self) {
        let _ = unsafe { SetEvent(self.0.raw()) };
    }

    pub(crate) fn handle(&self) -> &Handle {
        &self.0
    }
}

/// Holds a name for as long as it lives, so there's only one of something.
pub(crate) struct OnlyOne(#[allow(dead_code)] Handle);

impl OnlyOne {
    /// `None` if someone else has it.
    pub(crate) fn claim(name: &str) -> Option<Self> {
        let name = wide(name);
        // It isn't owned by a thread: that the name exists is what counts, and it goes with the last handle.
        let handle: Handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.ok()?.into();
        let taken = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        (!taken).then_some(Self(handle))
    }

    /// Does anyone have it?
    pub(crate) fn is_taken(name: &str) -> bool {
        let name = wide(name);
        let found = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) };
        found.map(Handle::from).is_ok()
    }
}

/// Memory shared with another process, zeroed when new.
pub(crate) struct Shared {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    _map: Handle,
}

unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    pub(crate) fn create(name: &str, size: usize) -> Result<Self> {
        let name = wide(name);
        let map: Handle =
            unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size as u32, PCWSTR(name.as_ptr())) }?.into();
        Self::view(map, size)
    }

    pub(crate) fn open(name: &str, size: usize) -> Result<Self> {
        let name = wide(name);
        let map: Handle = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())) }?.into();
        Self::view(map, size)
    }

    fn view(map: Handle, size: usize) -> Result<Self> {
        let view = unsafe { MapViewOfFile(map.raw(), FILE_MAP_ALL_ACCESS, 0, 0, size) };
        if view.Value.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(Self { view, _map: map }) }
    }

    pub(crate) fn address(&self) -> *mut c_void {
        self.view.Value
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let _ = unsafe { UnmapViewOfFile(self.view) };
    }
}

/// Another process.
pub(crate) struct Process(Handle);

impl Process {
    pub(crate) fn open(id: u32, access: PROCESS_ACCESS_RIGHTS) -> Option<Self> {
        unsafe { OpenProcess(access, false, id) }.ok().map(|handle| Self(handle.into()))
    }

    pub(crate) fn handle(&self) -> &Handle {
        &self.0
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.0.signaled(0)
    }

    pub(crate) fn end(&self) {
        let _ = unsafe { TerminateProcess(self.0.raw(), 1) };
    }

    pub(crate) fn exe(&self) -> Option<PathBuf> {
        let mut text = [0u16; 1024];
        let mut length = text.len() as u32;
        unsafe { QueryFullProcessImageNameW(self.0.raw(), PROCESS_NAME_WIN32, PWSTR(text.as_mut_ptr()), &mut length) }.ok()?;
        Some(String::from_utf16_lossy(&text[..length as usize]).into())
    }
}

pub(crate) fn this_thread() -> u32 {
    unsafe { GetCurrentThreadId() }
}

/// This thread, to wait for, if it's there and belongs to that process.
pub(crate) fn thread_of(process: u32, thread: u32) -> Option<Handle> {
    let handle: Handle = unsafe { OpenThread(THREAD_SYNCHRONIZE | THREAD_QUERY_LIMITED_INFORMATION, false, thread) }.ok()?.into();
    (unsafe { GetProcessIdOfThread(handle.raw()) } == process).then_some(handle)
}

/// Waits for any of these, up to a time.
pub(crate) fn any_signaled(handles: &[&Handle], wait_ms: u32) -> bool {
    let raw: Vec<HANDLE> = handles.iter().map(|handle| handle.raw()).collect();
    let woken = unsafe { WaitForMultipleObjects(&raw, false, wait_ms) }.0;
    (WAIT_OBJECT_0.0..WAIT_OBJECT_0.0 + raw.len() as u32).contains(&woken)
}

/// Where this process's program is.
pub(crate) fn exe_of(id: u32) -> Option<PathBuf> {
    Process::open(id, PROCESS_QUERY_LIMITED_INFORMATION)?.exe()
}

/// How long ago this process started, in milliseconds.
pub(crate) fn age_ms() -> u64 {
    let mut times = [FILETIME::default(); 4];
    let [started, ended, kernel, user] = &mut times;
    if unsafe { GetProcessTimes(GetCurrentProcess(), started, ended, kernel, user) }.is_err() {
        return 0;
    }
    let number = |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    number(unsafe { GetSystemTimeAsFileTime() }).saturating_sub(number(times[0])) / 10_000
}

/// Ends this process, whatever its threads are stuck in. An ordinary exit stops them where they are and then has every library tidy up,
/// which never ends if one of them was busy in a graphics driver.
pub(crate) fn end_now(code: i32) -> ! {
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
    std::process::abort()
}

/// The processes with this file name, like `rustdesk.exe`.
pub(crate) fn processes_named(name: &str) -> Vec<u32> {
    let mut found = Vec::new();
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return found };
    let snapshot: Handle = snapshot.into();
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut more = unsafe { Process32FirstW(snapshot.raw(), &mut entry) }.is_ok();
    while more {
        if from_wide(&entry.szExeFile).eq_ignore_ascii_case(name) {
            found.push(entry.th32ProcessID);
        }
        more = unsafe { Process32NextW(snapshot.raw(), &mut entry) }.is_ok();
    }
    found
}

/// A program of Windows' own, run without a window. True if it said it went well, within the time.
#[cfg(not(test))]
pub(crate) fn run_quietly(program: &str, arguments: &[&str], limit: std::time::Duration) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const NO_WINDOW: u32 = 0x0800_0000;
    let exe: PathBuf = soltex_win::paths::system32().join(program);
    let child = Command::new(exe)
        .args(arguments)
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < limit => std::thread::sleep(std::time::Duration::from_millis(50)),
            _ => return false,
        }
    }
}

/// Runs a callback Windows makes. A panic stops here: it must not go on into Windows.
pub(crate) fn guarded<T>(otherwise: T, work: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or(otherwise)
}

/// The file's name without its folder and type, for logs: "chrome".
pub(crate) fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_at_a_time() {
        let name = format!("Local\\Vigil-unit-one-{}", std::process::id());
        let first = OnlyOne::claim(&name).unwrap();
        assert!(OnlyOne::claim(&name).is_none() && OnlyOne::is_taken(&name));
        drop(first);
        assert!(!OnlyOne::is_taken(&name));
        assert!(OnlyOne::claim(&name).is_some());
    }

    #[test]
    fn events_by_name() {
        let name = format!("Local\\Vigil-unit-event-{}", std::process::id());
        assert!(Event::open(&name).is_none());
        let event = Event::named(&name, false).unwrap();
        Event::open(&name).unwrap().set();
        assert!(event.handle().signaled(0));
        assert!(!event.handle().signaled(0)); // seen
    }

    #[test]
    fn this_process_is_there() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(exe_of(std::process::id()).unwrap(), exe);
        assert!(processes_named(&exe.file_name().unwrap().to_string_lossy().to_uppercase()).contains(&std::process::id()));
        assert_eq!(guarded(3, || panic!("not into Windows")), 3);
    }
}
