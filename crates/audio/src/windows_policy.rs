//! Windows' own per-app output setting ("App volume and device preferences"). It isn't documented.

use std::ffi::c_void;

use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::core::{HRESULT, HSTRING, IUnknown, interface};

use crate::devices::{Direction, Role};
use crate::error::{Error, Result};
use crate::process::{ProcessHandle, session_of};
use crate::routing::{AppPolicies, AppPolicy};
use crate::time::Time;

/// Only the last two methods are used; the others, numbered by their place in the table, keep them where they are. Windows versions with another layout use
/// another id, so asking for this one fails there instead of calling the wrong method.
#[interface("ab3d4648-e242-459f-b02f-541c70306324")]
unsafe trait IAudioPolicyConfigFactory: IUnknown {
    unsafe fn reserved_03(&self) -> HRESULT;
    unsafe fn reserved_04(&self) -> HRESULT;
    unsafe fn reserved_05(&self) -> HRESULT;
    unsafe fn reserved_06(&self) -> HRESULT;
    unsafe fn reserved_07(&self) -> HRESULT;
    unsafe fn reserved_08(&self) -> HRESULT;
    unsafe fn reserved_09(&self) -> HRESULT;
    unsafe fn reserved_10(&self) -> HRESULT;
    unsafe fn reserved_11(&self) -> HRESULT;
    unsafe fn reserved_12(&self) -> HRESULT;
    unsafe fn reserved_13(&self) -> HRESULT;
    unsafe fn reserved_14(&self) -> HRESULT;
    unsafe fn reserved_15(&self) -> HRESULT;
    unsafe fn reserved_16(&self) -> HRESULT;
    unsafe fn reserved_17(&self) -> HRESULT;
    unsafe fn reserved_18(&self) -> HRESULT;
    unsafe fn reserved_19(&self) -> HRESULT;
    unsafe fn reserved_20(&self) -> HRESULT;
    unsafe fn reserved_21(&self) -> HRESULT;
    unsafe fn reserved_22(&self) -> HRESULT;
    unsafe fn reserved_23(&self) -> HRESULT;
    unsafe fn reserved_24(&self) -> HRESULT;
    unsafe fn set_persisted_default(&self, process_id: u32, flow: i32, role: i32, device_id: *mut c_void) -> HRESULT;
    unsafe fn get_persisted_default(&self, process_id: u32, flow: i32, role: i32, device_id: *mut *mut c_void) -> HRESULT;
}

pub(crate) struct WindowsPolicies {
    factory: IAudioPolicyConfigFactory,
}

/// Needs COM on this thread.
pub(crate) fn open() -> Result<WindowsPolicies> {
    let factory = unsafe { RoGetActivationFactory(&HSTRING::from("Windows.Media.Internal.AudioPolicyConfig")) };
    let factory = factory.map_err(|_| Error::new("This version of Windows can't send a single app to its own output."))?;
    Ok(WindowsPolicies { factory })
}

impl AppPolicies for WindowsPolicies {
    fn open(&mut self, process_id: u32, started: Time, executable_path: &str) -> Result<Box<dyn AppPolicy>> {
        let process = ProcessHandle::open(process_id).ok_or_else(changed)?;
        let policy =
            WindowsPolicy { factory: self.factory.clone(), process, process_id, started, executable_path: executable_path.to_lowercase() };
        policy.check()?;
        Ok(Box::new(policy))
    }
}

struct WindowsPolicy {
    factory: IAudioPolicyConfigFactory,
    process: ProcessHandle,
    process_id: u32,
    started: Time,
    /// In lower case.
    executable_path: String,
}

fn changed() -> Error {
    Error::new("The selected application's identity changed or cannot be verified; refresh the application list.")
}

impl WindowsPolicy {
    /// Still the same running program, in this person's own sign-in session.
    fn check(&self) -> Result<()> {
        let same = self.process.is_running()
            && self.process.started() == Some(self.started.0)
            && self.process.path().is_some_and(|path| path.to_lowercase() == self.executable_path)
            && session_of(self.process_id).is_some_and(|session| Some(session) == session_of(std::process::id()));
        if same { Ok(()) } else { Err(changed()) }
    }
}

fn numbers(direction: Direction, role: Role) -> (i32, i32) {
    let flow = match direction {
        Direction::Output => 0,
        Direction::Input => 1,
    };
    let role = match role {
        Role::Console => 0,
        Role::Multimedia => 1,
        Role::Communications => 2,
    };
    (flow, role)
}

impl AppPolicy for WindowsPolicy {
    fn get(&self, direction: Direction, role: Role) -> Result<Option<String>> {
        self.check()?;
        let (flow, role) = numbers(direction, role);
        let mut id = std::ptr::null_mut();
        let answer = unsafe { self.factory.get_persisted_default(self.process_id, flow, role, &mut id) };
        // Takes over the text Windows returned, whatever the answer was. No text means the app follows the default.
        let id = (!id.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, HSTRING>(id) });
        answer.ok().map_err(|error| Error::new(format!("Windows couldn't read the app's output (0x{:08X}).", error.code().0)))?;
        Ok(id.map(|id| id.to_string_lossy()))
    }

    fn set(&self, direction: Direction, role: Role, raw_device_id: Option<&str>) -> Result<()> {
        self.check()?;
        let (flow, role) = numbers(direction, role);
        let id = HSTRING::from(raw_device_id.unwrap_or_default());
        // Lent for the call only; an empty text is a null handle, which clears the setting.
        let handle = unsafe { std::mem::transmute_copy::<HSTRING, *mut c_void>(&id) };
        unsafe { self.factory.set_persisted_default(self.process_id, flow, role, handle) }
            .ok()
            .map_err(|error| Error::new(format!("Windows didn't change the app's output (0x{:08X}).", error.code().0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_audio::Com;

    /// Reads this test's own setting, which Windows has none for. Where the audio service is missing, nothing is read.
    #[test]
    fn a_process_without_a_setting_follows_the_default() {
        let _com = Com::start().unwrap();
        let Ok(mut policies) = open() else { return };
        let id = std::process::id();
        let process = ProcessHandle::open(id).unwrap();
        let (started, path) = (Time(process.started().unwrap()), process.path().unwrap());
        let policy = policies.open(id, started, &path).unwrap();
        if let Ok(output) = policy.get(Direction::Output, Role::Multimedia) {
            assert_eq!(output.filter(|output| !output.is_empty()), None);
        }
        assert!(policies.open(id, Time(started.0 + 1), &path).is_err(), "another start time is another process");
        assert!(policies.open(id, started, r"C:\other.exe").is_err());
    }
}
