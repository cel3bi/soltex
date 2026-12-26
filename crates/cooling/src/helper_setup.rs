//! Installs and removes the cooling helper (the motherboard fan service), each through one Windows permission prompt.

use std::path::PathBuf;

use soltex_win::wide;
use windows::Win32::Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{PCWSTR, w};

use crate::overlapped::{Handle, plain};

pub trait HelperSetup: Send + Sync {
    /// True when this copy of Soltex carries the helper (release builds do).
    fn available(&self) -> bool;

    /// Installs (or updates) and starts the helper. The error is a sentence for the user. Slow, and shows the permission
    /// prompt: call from a worker thread.
    fn install(&self) -> Result<(), String>;

    /// Stops and removes the helper; the BIOS gets the fans back. As slow as [`HelperSetup::install`].
    fn remove(&self) -> Result<(), String>;
}

/// Runs `SoltexCoolingHelper.exe` from Soltex's own folder as administrator. The helper copies itself under Program Files,
/// so the service never runs anything from a folder the user can change.
pub struct WindowsHelperSetup {
    app: PathBuf,
}

impl Default for WindowsHelperSetup {
    fn default() -> Self {
        Self { app: std::env::current_exe().unwrap_or_default() }
    }
}

impl WindowsHelperSetup {
    fn helper(&self) -> Option<PathBuf> {
        Some(self.app.with_file_name("SoltexCoolingHelper.exe")).filter(|path| path.is_absolute() && path.is_file())
    }

    fn run(&self, arguments: &str, done: &str) -> Result<(), String> {
        let path = self.helper().ok_or("This copy of Soltex doesn't include the cooling helper.")?;
        match run_elevated(&path, arguments) {
            Ok(Some(0)) => Ok(()),
            Ok(Some(code)) => Err(format!("The cooling helper wasn't {done} (code {code}).")),
            Ok(None) => Err("The cooling helper didn't finish in time.".into()),
            Err(error) if error.raw_os_error() == Some(ERROR_CANCELLED.0 as i32) => {
                Err("Windows didn't get permission, so nothing changed.".into())
            }
            Err(error) => Err(format!("The cooling helper didn't start: {error}")),
        }
    }
}

impl HelperSetup for WindowsHelperSetup {
    fn available(&self) -> bool {
        self.helper().is_some()
    }

    fn install(&self) -> Result<(), String> {
        self.run(&format!("--install \"{}\"", self.app.display()), "installed")
    }

    fn remove(&self) -> Result<(), String> {
        self.run("--uninstall", "removed")
    }
}

/// The exit code, or `None` after two minutes.
fn run_elevated(path: &std::path::Path, arguments: &str) -> std::io::Result<Option<u32>> {
    let (path, arguments) = (wide(path), wide(arguments));
    // SAFETY: the strings outlive the call, the process handle is owned by the wrapper, and COM is left as it was found.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut start = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(path.as_ptr()),
            lpParameters: PCWSTR(arguments.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        let started = ShellExecuteExW(&mut start).map_err(|error| plain(&error));
        if com.is_ok() {
            CoUninitialize();
        }
        started?;
        if start.hProcess.is_invalid() {
            return Err(std::io::Error::other("Windows didn't say which program it started."));
        }
        let process = Handle::new(start.hProcess);
        if WaitForSingleObject(process.raw(), 120_000) != WAIT_OBJECT_0 {
            return Ok(None);
        }
        let mut code = 0;
        GetExitCodeProcess(process.raw(), &mut code).map_err(|error| plain(&error))?;
        Ok(Some(code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only ever with a folder that has no helper: with one, this would ask for permission and install it.
    #[test]
    fn a_copy_without_the_helper_says_so() {
        for app in [std::env::temp_dir().join("SoltexTests-no-such-folder").join("Soltex.exe"), PathBuf::new()] {
            let setup = WindowsHelperSetup { app };
            assert!(!setup.available());
            assert_eq!(setup.install().unwrap_err(), "This copy of Soltex doesn't include the cooling helper.");
            assert_eq!(setup.remove().unwrap_err(), "This copy of Soltex doesn't include the cooling helper.");
        }
    }

    /// Looks, but starts nothing.
    #[test]
    fn the_helper_is_looked_for_next_to_soltex() {
        let folder = std::env::temp_dir().join(format!("soltex-setup-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let setup = WindowsHelperSetup { app: folder.join("Soltex.exe") };
        assert!(!setup.available());
        std::fs::write(folder.join("SoltexCoolingHelper.exe"), "").unwrap();
        assert!(setup.available());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
