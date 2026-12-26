//! Always on top for the active window.

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, HWND_NOTOPMOST, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST,
};

/// Pins or unpins a window and says what happened. `None` for the desktop, the taskbar and Windows' own panels.
pub(crate) fn toggle(window: HWND) -> Option<&'static str> {
    if window.is_invalid() || is_shell(&class_of(window)) {
        return None;
    }
    let pinned = is_pinned(window);
    let after = if pinned { HWND_NOTOPMOST } else { HWND_TOPMOST };
    // Without waiting: a program that hangs must not hold up the shortcuts.
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    match unsafe { SetWindowPos(window, Some(after), 0, 0, 0, 0, flags) } {
        Ok(()) if pinned => Some("No longer on top"),
        Ok(()) => Some("Always on top"),
        Err(error) if error.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            Some("That app runs as administrator, so its window can't be pinned.")
        }
        Err(_) => None,
    }
}

fn is_pinned(window: HWND) -> bool {
    unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Start, Search and Task View are always on top already; unpinning them would put them behind other windows.
fn is_shell(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow" | "XamlExplorerHostIslandWindow"
    )
}

fn class_of(window: HWND) -> String {
    let mut buffer = [0_u16; 64];
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    soltex_win::from_wide(&buffer[..length.clamp(0, 64) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn pins_and_unpins_windows_but_not_the_shell() {
        assert_eq!(toggle(HWND::default()), None);
        assert!(["Progman", "Shell_TrayWnd", "XamlExplorerHostIslandWindow"].into_iter().all(is_shell) && !is_shell("Notepad"));
        testing::on_hidden_desktop(|| {
            let window = testing::window(true);
            assert_eq!(toggle(window.0), Some("Always on top"));
            assert!(is_pinned(window.0));
            assert_eq!(toggle(window.0), Some("No longer on top"));
            assert!(!is_pinned(window.0));
        });
    }
}
