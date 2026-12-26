//! Looks at other processes. Reading only.

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{PCWSTR, PWSTR};

use soltex_win::{from_wide, wide};

const STILL_ACTIVE: u32 = 259;
/// Version information larger than this isn't a normal program's.
const LARGEST_VERSION_INFO: u32 = 1024 * 1024;

/// An open process. While it is held, Windows can't give its id to another one.
pub(crate) struct ProcessHandle(HANDLE);

impl ProcessHandle {
    pub fn open(id: u32) -> Option<Self> {
        if id == 0 {
            return None;
        }
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) }.ok().map(Self)
    }

    pub fn is_running(&self) -> bool {
        let mut code = 0;
        unsafe { GetExitCodeProcess(self.0, &mut code) }.is_ok() && code == STILL_ACTIVE
    }

    /// Start time in 100 ns steps since 1601.
    pub fn started(&self) -> Option<u64> {
        let [mut created, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(self.0, &mut created, &mut ended, &mut kernel, &mut user) }.ok()?;
        Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
    }

    pub fn path(&self) -> Option<String> {
        let mut buffer = vec![0_u16; 32_768];
        let mut length = buffer.len() as u32;
        unsafe { QueryFullProcessImageNameW(self.0, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length) }.ok()?;
        Some(from_wide(&buffer[..(length as usize).min(buffer.len())]))
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The sign-in session a process belongs to.
pub(crate) fn session_of(id: u32) -> Option<u32> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(id, &mut session) }.ok()?;
    Some(session)
}

/// The product name written in a program file ("Google Chrome").
pub(crate) fn file_description(path: &Path) -> Option<String> {
    let name = wide(path);
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(name.as_ptr()), None) };
    if size == 0 || size > LARGEST_VERSION_INFO {
        return None;
    }
    // Whole words, because the block starts with 32-bit fields.
    let mut block = vec![0_u32; (size as usize).div_ceil(4)];
    unsafe { GetFileVersionInfoW(PCWSTR(name.as_ptr()), None, size, block.as_mut_ptr().cast()) }.ok()?;
    let query = |what: &str| -> Option<&[u16]> {
        let what = wide(what);
        let (mut found, mut length) = (std::ptr::null_mut(), 0);
        let ok = unsafe { VerQueryValueW(block.as_ptr().cast(), PCWSTR(what.as_ptr()), &mut found, &mut length) }.as_bool();
        let start = (found as usize).checked_sub(block.as_ptr() as usize)?;
        let inside = |bytes: usize| start.checked_add(bytes).is_some_and(|end| end <= block.len() * 4);
        // Texts are counted in characters, other values in bytes; twice the length must fit either way.
        (ok && length > 0 && start.is_multiple_of(2) && inside(length as usize * 2))
            .then(|| unsafe { std::slice::from_raw_parts(found.cast::<u16>(), length as usize) })
    };
    let language = query(r"\VarFileInfo\Translation").filter(|language| language.len() >= 2).map(|language| (language[0], language[1]));
    language.into_iter().chain([(0x0409, 0x04B0), (0x0409, 0x04E4)]).find_map(|(language, codepage)| {
        let text = query(&format!(r"\StringFileInfo\{language:04x}{codepage:04x}\FileDescription"))?;
        let text = from_wide(text);
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_who_it_says() {
        let id = std::process::id();
        let process = ProcessHandle::open(id).unwrap();
        assert!(process.is_running());
        assert!(process.started().unwrap() > 0);
        assert_eq!(Path::new(&process.path().unwrap()), std::env::current_exe().unwrap());
        assert!(session_of(id).is_some());
        assert!(ProcessHandle::open(0).is_none());
    }

    #[test]
    fn programs_have_readable_names() {
        let shell = Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        assert!(file_description(&shell).is_some_and(|name| !name.is_empty()));
        assert_eq!(file_description(Path::new(r"C:\does\not\exist.exe")), None);
    }
}
