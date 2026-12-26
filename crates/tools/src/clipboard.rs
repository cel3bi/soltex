//! Puts text on the clipboard.

use std::time::Duration;

use soltex_win::wide;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};
use windows::core::{PCWSTR, w};

/// Other programs hold the clipboard for moments, so it is asked a few times.
const TRIES: usize = 10;
const PAUSE: Duration = Duration::from_millis(30);

/// False when another program kept the clipboard, or memory ran out. May take a third of a second.
pub(crate) fn copy(text: &str) -> bool {
    // Windows wants a window as the clipboard's owner. The text stays when it is gone.
    let window = unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("Static"), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
    };
    let Ok(window) = window else { return false };
    let copied = (0..TRIES).any(|attempt| {
        if attempt > 0 {
            std::thread::sleep(PAUSE);
        }
        put(window, text)
    });
    unsafe {
        let _ = DestroyWindow(window);
    }
    copied
}

fn put(window: HWND, text: &str) -> bool {
    let units = wide(text);
    unsafe {
        if OpenClipboard(Some(window)).is_err() {
            return false;
        }
        let put = || -> Option<()> {
            let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&units[..])).ok()?;
            let place = GlobalLock(memory).cast::<u16>();
            if !place.is_null() {
                place.copy_from_nonoverlapping(units.as_ptr(), units.len());
                let _ = GlobalUnlock(memory); // reports an error when the count reaches zero, as it should here
                // The old contents go only now, when the new ones are ready. Windows owns the memory once it took it.
                if EmptyClipboard().is_ok() && SetClipboardData(CF_UNICODETEXT.0.into(), Some(HANDLE(memory.0))).is_ok() {
                    return Some(());
                }
            }
            let _ = GlobalFree(Some(memory));
            None
        };
        let done = put().is_some();
        let _ = CloseClipboard();
        done
    }
}
