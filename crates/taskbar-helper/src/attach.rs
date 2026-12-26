//! Getting in: the app hooks the taskbar's thread for a moment, which loads this DLL there. On that thread the DLL asks
//! the process's own XAML to attach it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use soltex_win::{from_wide, wide};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, ERROR_PROC_NOT_FOUND, HMODULE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Memory::{FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::WindowsAndMessaging::CallNextHookEx;
use windows::core::{Owned, PCWSTR, s, w};
use windows_core::{GUID, HRESULT};

use crate::abi::CLSID_TAP;
use crate::config::{self, Config};
use crate::guard::{guarded, log_panics};
use crate::log::log;
use crate::settings;

/// Milliseconds before another try after one that failed. The hook sees every message of the thread.
const BETWEEN_TRIES: u64 = 250;
/// XAML has a numbered connection for each of its cores in a process.
const MOST_CONNECTIONS: u32 = 16;

static ATTACHED: AtomicBool = AtomicBool::new(false);
static NEXT_TRY: AtomicU64 = AtomicU64::new(0);

type InitializeXamlDiagnosticsEx = unsafe extern "system" fn(PCWSTR, u32, PCWSTR, PCWSTR, GUID, PCWSTR) -> HRESULT;

/// The WH_GETMESSAGE hook the app installs on the taskbar's thread, only until the helper is at work.
///
/// # Safety
/// Called by Windows as a hook procedure.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SoltexTaskbarHook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && !ATTACHED.load(Ordering::Acquire) {
        guarded((), try_to_attach);
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Lets the app's next hook try again, after the helper could not start.
pub fn allow_again() {
    ATTACHED.store(false, Ordering::Release);
}

fn try_to_attach() {
    let now = unsafe { GetTickCount64() };
    if now < NEXT_TRY.load(Ordering::Relaxed) {
        return;
    }
    NEXT_TRY.store(now + BETWEEN_TRIES, Ordering::Relaxed);
    // Without the app's settings this is not ours to start.
    let Some(options) = startup_options() else { return };
    if ATTACHED.swap(true, Ordering::AcqRel) {
        return;
    }
    config::set(Config::parse(&options));
    log_panics();
    if let Err(error) = attach(&options) {
        settings::write_failure(error.0);
        allow_again();
    }
}

/// What the app left for this process in `Local\SoltexTaskbarInit.<process id>`.
fn startup_options() -> Option<String> {
    const MOST: usize = 1023;
    let name = wide(format!(r"Local\SoltexTaskbarInit.{}", std::process::id()));
    unsafe {
        let mapping = Owned::new(OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?);
        let view = MapViewOfFile(*mapping, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            return None;
        }
        // A view covers whole pages, more than what is read.
        let units: Vec<u16> = (0..MOST).map(|at| view.Value.cast::<u16>().add(at).read_volatile()).collect();
        let _ = UnmapViewOfFile(view);
        Some(from_wide(&units)).filter(|options| !options.is_empty())
    }
}

fn attach(options: &str) -> Result<(), HRESULT> {
    let missing = ERROR_PROC_NOT_FOUND.to_hresult();
    stay_loaded();
    let mut path = [0; 1024];
    let length = unsafe { GetModuleFileNameW(Some(module()), &mut path) } as usize;
    let initialize = unsafe {
        LoadLibraryExW(w!("Windows.UI.Xaml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .ok()
            .and_then(|xaml| GetProcAddress(xaml, s!("InitializeXamlDiagnosticsEx")))
    };
    let Some(initialize) = initialize.filter(|_| length > 0 && length < path.len()) else {
        log!("XAML diagnostics are not available here");
        return Err(missing);
    };
    // SAFETY: the documented signature of that export.
    let initialize: InitializeXamlDiagnosticsEx = unsafe { std::mem::transmute(initialize) };
    let options = wide(options);
    let mut result = missing;
    for connection in 1..=MOST_CONNECTIONS {
        let name = wide(format!("VisualDiagConnection{connection}"));
        let text = |units: &[u16]| PCWSTR(units.as_ptr());
        result = unsafe { initialize(text(&name), std::process::id(), w!(""), text(&path), CLSID_TAP, text(&options)) };
        log!("attach VisualDiagConnection{connection} hr=0x{:08X}", result.0);
        if result != ERROR_NOT_FOUND.to_hresult() {
            break;
        }
    }
    if result.0 < 0 { Err(result) } else { Ok(()) }
}

fn module_with(flags: u32) -> HMODULE {
    let mut module = HMODULE::default();
    let inside: *const c_void = (&raw const ATTACHED).cast();
    unsafe {
        let _ = GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | flags, PCWSTR(inside.cast()), &mut module);
    }
    module
}

/// This DLL.
pub fn module() -> HMODULE {
    module_with(GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT)
}

/// Keeps this DLL loaded after the app removes its hook, until the process ends.
fn stay_loaded() {
    module_with(GET_MODULE_HANDLE_EX_FLAG_PIN);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_happens_without_the_apps_options() {
        assert_eq!(startup_options(), None);
        unsafe { SoltexTaskbarHook(0, WPARAM(0), LPARAM(0)) };
        assert!(!ATTACHED.load(Ordering::Relaxed));
        assert!(!module().is_invalid());
    }
}
