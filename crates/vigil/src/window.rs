//! The windows over the monitors: borderless, above everything, and pure black until something is drawn on one. No pointer, no border
//! and no shading, so a TV's backlight can switch off.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CLOAKED, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWINDOWATTRIBUTE, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GWL_EXSTYLE, GetForegroundWindow, GetSystemMetrics,
    GetTopWindow, GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, HTCLIENT, HWND_TOPMOST, IsIconic, IsWindowVisible,
    LWA_ALPHA, RegisterClassExW, SC_CLOSE, SC_KEYMENU, SC_MINIMIZE, SM_SHUTTINGDOWN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOSIZE, SWP_SHOWWINDOW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongW,
    SetWindowPos, SwitchToThisWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_EX_STYLE, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ENDSESSION, WM_PAINT, WM_POINTERDOWN, WM_SETCURSOR, WM_SYSCOMMAND, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Result, w};

use crate::displays::Area;
use crate::win::guarded;

/// What has happened to this thread's windows since it was last asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    /// Monitors came, went or changed.
    pub(crate) monitors: bool,
    /// Windows wants one drawn again.
    pub(crate) paint: bool,
    /// A finger or a pen, which the hooks don't see.
    pub(crate) touched: bool,
}

thread_local! {
    static SEEN: Cell<Seen> = const { Cell::new(Seen { monitors: false, paint: false, touched: false }) };
    static ENDING: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

fn note(change: impl FnOnce(&mut Seen)) {
    let mut seen = SEEN.get();
    change(&mut seen);
    SEEN.set(seen);
}

pub(crate) fn seen() -> Seen {
    SEEN.take()
}

/// What to do when Windows shuts down or signs out with this thread's windows still up. There's little time, and the process may be
/// gone right after.
pub(crate) fn when_windows_ends(act: Option<Box<dyn Fn()>>) {
    ENDING.set(act);
}

pub(crate) struct Window {
    handle: HWND,
    /// For a monitor the owner leaves visible: as good as invisible, but it still takes every touch and pen tap, which the hooks don't.
    see_through: bool,
    lets_through: Cell<bool>,
}

impl Window {
    /// Up at once, black, above everything.
    pub(crate) fn new(area: Area, see_through: bool) -> Result<Self> {
        let layered = if see_through { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
        let handle = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | layered,
                class()?,
                w!("Vigil"),
                WS_POPUP,
                area.x,
                area.y,
                area.width,
                area.height,
                None,
                None,
                Some(module()?),
                None,
            )?
        };
        let window = Self { handle, see_through, lets_through: Cell::new(false) };
        let dwm = |what: DWMWINDOWATTRIBUTE, value: u32| {
            let _ = unsafe { DwmSetWindowAttribute(handle, what, (&raw const value).cast(), 4) };
        };
        dwm(DWMWA_TRANSITIONS_FORCEDISABLED, 1);
        dwm(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0 as u32);
        dwm(DWMWA_BORDER_COLOR, 0xFFFF_FFFE); // none
        if see_through {
            window.set_alpha();
        }
        window.place(area);
        Ok(window)
    }

    pub(crate) fn handle(&self) -> HWND {
        self.handle
    }

    pub(crate) fn is_see_through(&self) -> bool {
        self.see_through
    }

    fn set_alpha(&self) {
        let alpha = if self.see_through { 1 } else { 255 };
        let _ = unsafe { SetLayeredWindowAttributes(self.handle, COLORREF(0), alpha, LWA_ALPHA) };
    }

    /// Exactly there, in pixels, and above everything again.
    pub(crate) fn place(&self, area: Area) {
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER;
        let _ = unsafe { SetWindowPos(self.handle, Some(HWND_TOPMOST), area.x, area.y, area.width, area.height, flags) };
    }

    pub(crate) fn is_at(&self, area: Area) -> bool {
        let mut there = RECT::default();
        unsafe { GetWindowRect(self.handle, &mut there) }.is_ok() && Area::from(there) == area
    }

    pub(crate) fn raise(&self) {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        let _ = unsafe { SetWindowPos(self.handle, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) };
    }

    /// Black on the monitor, but not there at all for screen capture: RustDesk shows the desktop underneath. False if Windows won't.
    pub(crate) fn hide_from_capture(&self, hide: bool) -> bool {
        unsafe { SetWindowDisplayAffinity(self.handle, if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) }.is_ok()
    }

    /// Clicks reach the desktop underneath. Only RustDesk's get this far; physical ones are stopped by the hook. False if Windows won't.
    pub(crate) fn let_through(&self, on: bool) -> bool {
        if self.lets_through.replace(on) == on {
            return true;
        }
        let both = (WS_EX_LAYERED | WS_EX_TRANSPARENT).0;
        unsafe {
            let now = GetWindowLongW(self.handle, GWL_EXSTYLE) as u32;
            // One that's see-through stays layered.
            let off = if self.see_through { WS_EX_TRANSPARENT.0 } else { both };
            SetWindowLongW(self.handle, GWL_EXSTYLE, (if on { now | both } else { now & !off }) as i32);
            if on {
                self.set_alpha(); // for the others that's fully opaque: still black on the monitor
            } else {
                let _ = InvalidateRect(Some(self.handle), None, true);
            }
            !on || GetWindowLongW(self.handle, GWL_EXSTYLE) as u32 & both == both
        }
    }

    /// Brings it to the front, and the keyboard with it.
    pub(crate) fn take_front(&self) {
        unsafe {
            let front = GetForegroundWindow();
            if front == self.handle {
                return;
            }
            let (mine, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(front, None));
            let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, true).as_bool();
            let _ = SetForegroundWindow(self.handle);
            let _ = BringWindowToTop(self.handle);
            if GetForegroundWindow() != self.handle {
                SwitchToThisWindow(self.handle, true);
            }
            if attached {
                let _ = AttachThreadInput(mine, theirs, false);
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.handle) };
    }
}

/// The window someone was using.
pub(crate) struct Used {
    window: HWND,
    process: u32,
}

impl Used {
    pub(crate) fn now() -> Self {
        let window = unsafe { GetForegroundWindow() };
        Self { window, process: process_of(window) }
    }

    /// Gives it the keyboard back from this process, if it's still there to be seen. Otherwise it's up to Windows what's next.
    pub(crate) fn give_back(&self) {
        let mut hidden = 0u32; // Start, once closed, says it's visible
        unsafe {
            let _ = DwmGetWindowAttribute(self.window, DWMWA_CLOAKED, (&raw mut hidden).cast(), 4);
            if self.process != 0
                && self.process == process_of(self.window)
                && front_process() == std::process::id()
                && IsWindowVisible(self.window).as_bool()
                && !IsIconic(self.window).as_bool()
                && hidden == 0
            {
                let _ = SetForegroundWindow(self.window);
            }
        }
    }
}

/// The process of the window in front, or 0.
pub(crate) fn front_process() -> u32 {
    process_of(unsafe { GetForegroundWindow() })
}

fn process_of(window: HWND) -> u32 {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    process
}

/// Is nothing above these? `cover` is a process whose windows don't count, or 0.
pub(crate) fn on_top(ours: &[HWND], cover: u32) -> bool {
    let mut left = ours.len();
    let mut next = unsafe { GetTopWindow(None) };
    while let Ok(window) = next
        && left > 0
    {
        if unsafe { IsWindowVisible(window) }.as_bool() && (cover == 0 || process_of(window) != cover) {
            if !ours.contains(&window) {
                return false;
            }
            left -= 1;
        }
        next = unsafe { GetWindow(window, GW_HWNDNEXT) };
    }
    left == 0
}

fn module() -> Result<HINSTANCE> {
    Ok(unsafe { GetModuleHandleW(None) }?.into())
}

fn class() -> Result<windows::core::PCWSTR> {
    static MADE: OnceLock<u16> = OnceLock::new();
    let module = module()?;
    let class = MADE.get_or_init(|| {
        let about = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(message),
            hInstance: module,
            hbrBackground: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
            lpszClassName: w!("VigilLock"),
            ..Default::default()
        };
        unsafe { RegisterClassExW(&about) }
    });
    if *class == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(windows::core::PCWSTR(usize::from(*class) as *const u16))
}

unsafe extern "system" fn message(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    let answer = guarded(None, || match message {
        WM_CLOSE => Some(0),
        WM_SYSCOMMAND if [SC_CLOSE, SC_MINIMIZE, SC_KEYMENU].contains(&(wide.0 as u32 & 0xFFF0)) => Some(0),
        // It's as big as the monitor, whatever Windows thinks is right.
        WM_DPICHANGED => Some(0),
        WM_DISPLAYCHANGE => {
            note(|seen| seen.monitors = true);
            None
        }
        WM_PAINT => {
            // Windows has already made it black if that was needed.
            note(|seen| seen.paint = true);
            None
        }
        WM_POINTERDOWN => {
            note(|seen| seen.touched = true);
            Some(0)
        }
        WM_SETCURSOR if long.0 as u32 & 0xFFFF == HTCLIENT => {
            unsafe { SetCursor(None) };
            Some(1)
        }
        // Only when it's really Windows that says so.
        WM_ENDSESSION if wide.0 != 0 && unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0 => {
            ENDING.with_borrow(|act| {
                if let Some(act) = act {
                    act();
                }
            });
            Some(0)
        }
        _ => None,
    });
    match answer {
        Some(answer) => LRESULT(answer),
        None => unsafe { DefWindowProcW(window, message, wide, long) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::desktop::Hidden;

    #[test]
    fn covers_exactly_what_it_should_and_lets_through_only_when_told() {
        std::thread::spawn(|| {
            let _desktop = Hidden::for_this_thread();
            let area = Area { x: -300, y: 40, width: 640, height: 360 };
            let window = Window::new(area, false).unwrap();
            let style = || WINDOW_EX_STYLE(unsafe { GetWindowLongW(window.handle(), GWL_EXSTYLE) } as u32);
            assert!(window.is_at(area));
            assert!(style().contains(WS_EX_TOPMOST | WS_EX_TOOLWINDOW) && !style().contains(WS_EX_LAYERED));
            assert!(on_top(&[window.handle()], 0));

            let clear = Window::new(Area { x: 340, ..area }, true).unwrap();
            assert!(on_top(&[window.handle(), clear.handle()], 0));
            assert!(!on_top(&[window.handle()], 0), "one it doesn't know");
            assert!(on_top(&[], 0));
            window.raise();
            assert!(on_top(&[window.handle()], 0));
            drop(clear);

            assert!(window.let_through(true));
            assert!(style().contains(WS_EX_LAYERED | WS_EX_TRANSPARENT));
            assert!(window.let_through(false));
            assert!(!style().contains(WS_EX_LAYERED) && !style().contains(WS_EX_TRANSPARENT));

            let moved = Area { x: 10, y: 20, width: 300, height: 200 };
            window.place(moved);
            assert!(window.is_at(moved) && !window.is_at(area));

            // Alt+F4 and the like do nothing.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};
                SendMessageW(window.handle(), WM_CLOSE, None, None);
                SendMessageW(window.handle(), WM_SYSCOMMAND, Some(WPARAM(SC_MINIMIZE as usize)), None);
                assert!(IsWindow(Some(window.handle())).as_bool() && IsWindowVisible(window.handle()).as_bool());
                seen();
                SendMessageW(window.handle(), WM_DISPLAYCHANGE, None, None);
                SendMessageW(window.handle(), WM_POINTERDOWN, None, None);
            }
            assert_eq!(seen(), Seen { monitors: true, paint: false, touched: true });
            assert_eq!(seen(), Seen::default());
        })
        .join()
        .unwrap();
    }
}
