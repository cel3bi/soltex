//! Windows' own "Automatically hide the taskbar". Windows keeps it inside a binary value, so it is read and set through
//! the taskbar itself, as Windows Settings does; Windows saves the new state. Only the auto-hide bit changes.

use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::Foundation::LPARAM;
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage};

use crate::probe::{hwnd, tray};

/// Whether the taskbar hides itself, or `None` when there is no taskbar to ask or it does not answer within two seconds.
/// Slow: call from a worker thread.
pub fn is_on() -> Option<bool> {
    bounded(|| Some(state(tray()?.window) & ABS_AUTOHIDE != 0))
}

/// Turns auto-hide on or off and returns the state after it, `None` as for [`is_on`]. A state other than the one asked
/// for means Windows did not change it. Slow: call from a worker thread.
pub fn set(on: bool) -> Option<bool> {
    bounded(move || {
        let window = tray()?.window;
        let mut data = data(window);
        data.lParam = LPARAM(with_auto_hide(state(window), on) as isize);
        unsafe {
            SHAppBarMessage(ABM_SETSTATE, &mut data);
        }
        Some(state(window) & ABS_AUTOHIDE != 0)
    })
}

fn with_auto_hide(state: u32, on: bool) -> u32 {
    if on { state | ABS_AUTOHIDE } else { state & !ABS_AUTOHIDE }
}

fn state(window: isize) -> u32 {
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data(window)) as u32 }
}

fn data(window: isize) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd(window), ..Default::default() }
}

/// Gives up after two seconds, so an Explorer that hangs cannot hold the page.
fn bounded(ask: impl FnOnce() -> Option<bool> + Send + 'static) -> Option<bool> {
    let (send, receive) = mpsc::channel();
    std::thread::Builder::new()
        .name("Taskbar auto-hide".into())
        .spawn(move || {
            let _ = send.send(ask());
        })
        .ok()?;
    receive.recv_timeout(Duration::from_secs(2)).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_auto_hide_bit_changes() {
        for other in [0, 2, 0x10] {
            assert_eq!(with_auto_hide(other, true), other | 1);
            assert_eq!(with_auto_hide(other | 1, false), other);
            assert_eq!(with_auto_hide(other, false), other);
        }
        assert_eq!(bounded(|| Some(true)), Some(true));
        assert_eq!(bounded(|| None), None);
        assert_eq!(size_of::<APPBARDATA>(), 48);
    }
}
