//! Tells running programs that settings changed.

use soltex_win::wide;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};

/// Makes File Explorer, the taskbar and other running apps read their settings again, and the desktop and open folder
/// windows redraw. Slow: call from a worker thread. A window that hangs is given up on after a second.
pub fn notify_windows() {
    for area in ["TraySettings", "Policy", "ImmersiveColorSet"] {
        let area = wide(area);
        unsafe {
            SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(area.as_ptr() as isize), SMTO_ABORTIFHUNG, 1000, None);
        }
    }
    // Without a flush flag this is queued for the shell and returns at once.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}
