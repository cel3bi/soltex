//! Functions that not every Windows has.

use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{PCSTR, PCWSTR};

/// The function, or `None` where Windows doesn't have it. Looks in System32 only, so a file put next to the app is never
/// loaded instead. The library stays loaded.
pub(crate) fn system_function(library: PCWSTR, name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let library = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        GetProcAddress(library, name)
    }
}
