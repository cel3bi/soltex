//! What Windows has on the screens: displays, File Explorer's desktop, and windows that cover it. Reading only, apart
//! from the switch for the desktop icons.

use soltex_win::registry::{self, Hive};
use soltex_win::{from_wide, wide};
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, IsZoomed, MONITORINFOF_PRIMARY, PostMessageW, RegisterWindowMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    WM_COMMAND, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::layout::{Display, Pixels};

impl From<RECT> for Pixels {
    fn from(r: RECT) -> Self {
        Self { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }
}

/// Every display in real pixels, with its scale.
pub(crate) fn displays() -> Vec<Display> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the vector below, which outlives the call. It has room for more displays than there can be.
        let found = unsafe { &mut *(found.0 as *mut Vec<HMONITOR>) };
        if found.len() < found.capacity() {
            found.push(monitor);
        }
        true.into()
    }
    let mut monitors: Vec<HMONITOR> = Vec::with_capacity(64);
    unsafe {
        // Whatever the caller's thread is set to, or the numbers would be Windows' made-up ones.
        let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut monitors as isize));
        let displays = monitors.into_iter().filter_map(display).collect();
        SetThreadDpiAwarenessContext(before);
        displays
    }
}

fn display(monitor: HMONITOR) -> Option<Display> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let (mut dpi, mut dpi_y) = (96, 96);
    unsafe {
        GetMonitorInfoW(monitor, &mut info).ok().ok()?;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    }
    Some(Display {
        bounds: info.rcMonitor.into(),
        work: info.rcWork.into(),
        scale: f64::from(dpi.max(48)) / 96.0,
        primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

pub(crate) fn window_rect(window: HWND) -> Option<Pixels> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(window, &mut rect) }.ok().map(|()| rect.into())
}

fn child(parent: Option<HWND>, after: Option<HWND>, class: PCWSTR) -> Option<HWND> {
    unsafe { FindWindowExW(parent, after, class, None) }.ok().filter(|window| !window.is_invalid())
}

/// File Explorer's desktop window. `None` while Explorer isn't running.
pub(crate) fn desktop_window() -> Option<HWND> {
    child(None, None, w!("Progman"))
}

/// Where a video goes so that it lies under the desktop icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layer {
    pub parent: HWND,
    /// The window right above it, when the parent has more than the wallpaper in it.
    pub below: Option<HWND>,
}

/// Finds the layer between the wallpaper and the icons, asking Explorer to make one where it has to.
pub(crate) fn wallpaper_layer() -> Option<Layer> {
    let desktop = desktop_window()?;
    let icons = child(Some(desktop), None, w!("SHELLDLL_DefView"));
    // Newer builds of Windows 11 draw the wallpaper in the desktop window itself and float the icons above it: there is
    // room right under them.
    let floating = unsafe { GetWindowLongPtrW(desktop, GWL_EXSTYLE) } as u32 & WS_EX_NOREDIRECTIONBITMAP.0 != 0;
    if floating && icons.is_some() {
        return Some(Layer { parent: desktop, below: icons });
    }
    unsafe {
        // The message Explorer itself uses to split the wallpaper from the icons.
        SendMessageTimeoutW(desktop, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_ABORTIFHUNG, 1000, None);
    }
    if let Some(layer) = child(Some(desktop), None, w!("WorkerW")) {
        return Some(Layer { parent: layer, below: None });
    }
    // Before that the icons moved to a window of their own, and the one after it shows the wallpaper.
    let holder = workers().find(|window| child(Some(*window), None, w!("SHELLDLL_DefView")).is_some());
    let holder = holder.or(icons.map(|_| desktop))?;
    child(None, Some(holder), w!("WorkerW")).map(|parent| Layer { parent, below: None })
}

fn workers() -> impl Iterator<Item = HWND> {
    let mut last = None;
    // Bounded: a window destroyed in between would start the search over.
    (0..256).map_while(move |_| {
        last = child(None, last, w!("WorkerW"));
        last
    })
}

/// The message Explorer sends every window when it has started.
pub(crate) fn explorer_started() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";

/// Whether Windows hides the desktop icons ("Show desktop icons" is off).
pub fn desktop_icons_hidden() -> bool {
    registry::read_u32(Hive::CurrentUser, ADVANCED, "HideIcons").is_some_and(|hidden| hidden != 0)
}

/// Shows or hides the desktop icons the way the desktop's View menu does. `false` when the desktop was not found.
pub fn set_desktop_icons_hidden(hidden: bool) -> bool {
    if desktop_icons_hidden() == hidden {
        return true;
    }
    let icons = desktop_window().and_then(|desktop| child(Some(desktop), None, w!("SHELLDLL_DefView")));
    // With a wallpaper slideshow the icons live under another window.
    let Some(icons) = icons.or_else(|| workers().find_map(|window| child(Some(window), None, w!("SHELLDLL_DefView")))) else {
        return false;
    };
    const TOGGLE_ICONS: usize = 0x7402;
    unsafe { PostMessageW(Some(icons), WM_COMMAND, WPARAM(TOGGLE_ICONS), LPARAM(0)) }.is_ok()
}

/// What decides whether a window hides the wallpaper.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowFacts {
    pub class: String,
    pub visible: bool,
    pub minimized: bool,
    pub maximized: bool,
    /// On another virtual desktop, or a suspended app.
    pub cloaked: bool,
    /// A helper window, or one the pointer goes through, such as an overlay.
    pub helper: bool,
    pub own: bool,
    pub rect: Pixels,
    /// The display it is on.
    pub display: Option<Pixels>,
}

impl WindowFacts {
    /// A maximized window, or one that fills its display.
    pub fn covers(&self) -> bool {
        const SHELL: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];
        let Some(display) = self.display else { return false };
        let (r, d) = (&self.rect, &display);
        let full = r.left <= d.left && r.top <= d.top && r.right >= d.right && r.bottom >= d.bottom;
        self.visible
            && !self.minimized
            && !self.cloaked
            && !self.helper
            && !SHELL.contains(&self.class.as_str())
            && (self.maximized || full && !self.own)
    }
}

/// Whether a window is maximized or an app fills a display.
pub(crate) fn covered() -> bool {
    unsafe extern "system" fn add(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the vector below, which outlives the call.
        let found = unsafe { &mut *(found.0 as *mut Vec<HWND>) };
        if found.len() < found.capacity() || found.try_reserve(256).is_ok() {
            found.push(window);
        }
        true.into()
    }
    let mut windows: Vec<HWND> = Vec::with_capacity(512);
    unsafe {
        let _ = EnumWindows(Some(add), LPARAM(&raw mut windows as isize));
    }
    windows.into_iter().filter(|window| unsafe { IsWindowVisible(*window) }.as_bool()).any(|window| facts(window).covers())
}

fn facts(window: HWND) -> WindowFacts {
    unsafe {
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        let mut cloaked = 0_u32;
        let read = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32);
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        WindowFacts {
            class: class_name(window),
            visible: true,
            minimized: IsIconic(window).as_bool(),
            maximized: IsZoomed(window).as_bool(),
            cloaked: read.is_ok() && cloaked != 0,
            helper: style & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0) != 0,
            own: process == std::process::id(),
            rect: window_rect(window).unwrap_or_default(),
            display: (!monitor.is_invalid()).then(|| display(monitor)).flatten().map(|display| display.bounds),
        }
    }
}

pub(crate) fn class_name(window: HWND) -> String {
    let mut buffer = [0_u16; 256];
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    from_wide(&buffer[..length.clamp(0, 256) as usize])
}

/// Text for a window procedure or a menu, kept alive by the caller.
pub(crate) fn text(value: &str) -> Vec<u16> {
    // A zero inside would end it early.
    wide(value.replace('\0', " "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_covered_desktop_is_told_from_an_open_one() {
        let display = Pixels::new(0, 0, 1920, 1080);
        let window = WindowFacts {
            class: "App".into(),
            visible: true,
            rect: Pixels::new(100, 100, 800, 600),
            display: Some(display),
            ..Default::default()
        };
        let maximized = WindowFacts { maximized: true, rect: Pixels::new(-8, -8, 1936, 1056), ..window.clone() };
        let full = WindowFacts { rect: display, ..window.clone() };
        assert!(!window.covers() && maximized.covers() && full.covers());
        // A borderless window that leaves the taskbar free doesn't fill the display.
        assert!(!WindowFacts { rect: Pixels::new(0, 0, 1920, 1040), ..window }.covers());
        for hidden in [
            WindowFacts { cloaked: true, ..full.clone() },
            WindowFacts { minimized: true, ..maximized.clone() },
            WindowFacts { visible: false, ..full.clone() },
            WindowFacts { helper: true, ..full.clone() },
            WindowFacts { class: "Progman".into(), ..full.clone() },
            WindowFacts { class: "WorkerW".into(), ..full.clone() },
            WindowFacts { own: true, ..full.clone() },
            WindowFacts { display: None, ..maximized.clone() },
        ] {
            assert!(!hidden.covers(), "{hidden:?}");
        }
        assert!(WindowFacts { own: true, ..maximized }.covers(), "the app's own window can be maximized like any other");
    }

    #[test]
    fn displays_make_sense() {
        // At least one, even on a build server.
        let displays = displays();
        assert!(!displays.is_empty());
        assert_eq!(displays.iter().filter(|display| display.primary).count(), 1);
        for display in displays {
            assert!(display.bounds.width() > 0 && display.work.height() > 0 && display.scale >= 0.5);
        }
        let _ = (covered(), desktop_icons_hidden(), desktop_window());
        assert_eq!(text("a\0b"), [97, 32, 98, 0]);
    }
}
