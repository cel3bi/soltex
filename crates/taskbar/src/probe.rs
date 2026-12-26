//! Reads the facts the taskbar states depend on from Windows. Read-only and quick.

use std::sync::OnceLock;

use soltex_win::{from_wide, wide};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MonitorFromWindow};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Owned, PCWSTR, PWSTR};

use crate::states::{self, DesktopSnapshot, ForegroundFacts, TaskbarWindow, WindowFacts};

/// Windows' default blue (0xRRGGBB), used when the accent colour cannot be read.
pub const FALLBACK_ACCENT: u32 = 0x00_78D4;

/// Explorer's main taskbar window, with the process and thread that own it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tray {
    pub window: isize,
    pub process: u32,
    pub thread: u32,
}

/// The main taskbar, or `None` while Explorer isn't running. A window that only borrows the taskbar's class name (other
/// programs do) doesn't count: the taskbar helper must never go into anything but Explorer.
pub fn tray() -> Option<Tray> {
    let explorer = soltex_win::paths::windows().join("explorer.exe");
    windows_of_class("Shell_TrayWnd").find_map(|window| {
        let (process, thread) = owner_of(window);
        let program = process_file(process);
        (thread != 0 && program.eq_ignore_ascii_case(&explorer.to_string_lossy())).then_some(Tray {
            window: window.0 as isize,
            process,
            thread,
        })
    })
}

/// The main taskbar and every secondary one, each with its display.
pub fn taskbars() -> Vec<TaskbarWindow> {
    let Some(tray) = tray() else { return Vec::new() };
    let secondary = windows_of_class("Shell_SecondaryTrayWnd").filter(|window| owner_of(*window).0 == tray.process);
    std::iter::once(hwnd(tray.window))
        .chain(secondary)
        .map(|window| TaskbarWindow { window: window.0 as isize, monitor: nearest_monitor(window) })
        .collect()
}

/// The facts the enabled states need; the others stay empty so an unused state costs nothing.
pub fn capture(events: states::EventKinds, battery: bool) -> DesktopSnapshot {
    DesktopSnapshot {
        taskbars: taskbars(),
        windows: if events.windows { windows() } else { Vec::new() },
        foreground: if events.foreground { foreground() } else { None },
        battery_saver: battery && battery_saver_on(),
    }
}

/// Every visible top-level window, front to back.
pub fn windows() -> Vec<WindowFacts> {
    unsafe extern "system" fn add(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the vector below, which outlives the EnumWindows call.
        let found = unsafe { &mut *(found.0 as *mut Vec<HWND>) };
        if found.len() < found.capacity() || found.try_reserve(256).is_ok() {
            found.push(window);
        }
        true.into()
    }
    let mut handles: Vec<HWND> = Vec::with_capacity(512);
    unsafe {
        let _ = EnumWindows(Some(add), LPARAM(&raw mut handles as isize));
    }
    handles.into_iter().filter(|window| unsafe { IsWindowVisible(*window) }.as_bool()).map(facts).collect()
}

fn facts(window: HWND) -> WindowFacts {
    unsafe {
        let mut rect = RECT::default();
        let sized = GetWindowRect(window, &mut rect).is_ok() && rect.right > rect.left && rect.bottom > rect.top;
        WindowFacts {
            window: window.0 as isize,
            monitor: nearest_monitor(window),
            class: class_name(window),
            visible: true,
            minimized: IsIconic(window).as_bool(),
            maximized: IsZoomed(window).as_bool(),
            cloaked: cloaked(window),
            tool: GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0,
            on_screen: sized && !MonitorFromWindow(window, MONITOR_DEFAULTTONULL).is_invalid(),
            own: owner_of(window).0 == std::process::id() && GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()),
        }
    }
}

/// The foreground window, or `None` when there is none (for a moment while windows switch).
pub fn foreground() -> Option<ForegroundFacts> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return None;
    }
    let class = class_name(window);
    let switcher = states::is_switcher_class(&class);
    Some(ForegroundFacts {
        window: window.0 as isize,
        monitor: nearest_monitor(window),
        process: process_file(owner_of(window).0),
        shown: unsafe { IsWindowVisible(window) }.as_bool() && !cloaked(window),
        title: if switcher { title(window) } else { String::new() },
        alt_down: switcher && unsafe { GetAsyncKeyState(i32::from(VK_MENU.0)) } < 0,
        // LANG_ENGLISH
        english_titles: unsafe { GetUserDefaultUILanguage() } & 0x3FF == 0x09,
        class,
    })
}

/// True while Windows' battery saver (energy saver) is on.
pub fn battery_saver_on() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.SystemStatusFlag == 1
}

/// True when a window that counts for its display is maximized (the live wallpaper pauses then).
pub fn any_maximized() -> bool {
    windows().iter().any(|window| window.maximized && states::counts(window))
}

/// Windows' accent colour as 0xRRGGBB.
pub fn accent_color() -> u32 {
    let read = || UISettings::new()?.GetColorValue(UIColorType::Accent);
    read().map_or(FALLBACK_ACCENT, |c| u32::from(c.R) << 16 | u32::from(c.G) << 8 | u32::from(c.B))
}

/// Whether this is Windows 11, whose taskbar is drawn with XAML. Earlier versions are not supported.
pub fn windows_11() -> bool {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut version = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        if unsafe { RtlGetVersion(&mut version) }.is_ok() { version.dwBuildNumber } else { 0 }
    }) >= 22_000
}

pub(crate) fn hwnd(window: isize) -> HWND {
    HWND(window as *mut _)
}

/// (process, thread) of a window; zeros when it is gone.
fn owner_of(window: HWND) -> (u32, u32) {
    let mut process = 0;
    let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    (process, thread)
}

fn windows_of_class(class: &str) -> impl Iterator<Item = HWND> + use<> {
    let class = wide(class);
    let mut last = None;
    // Bounded: a window destroyed in between would otherwise start the search over.
    (0..64).map_while(move |_| {
        last = unsafe { FindWindowExW(None, last, PCWSTR(class.as_ptr()), None) }.ok().filter(|window| !window.is_invalid());
        last
    })
}

fn nearest_monitor(window: HWND) -> isize {
    unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) }.0 as isize
}

fn cloaked(window: HWND) -> bool {
    let mut value = 0_u32;
    unsafe { DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut value).cast(), size_of::<u32>() as u32) }.is_ok() && value != 0
}

pub(crate) fn class_name(window: HWND) -> String {
    let mut buffer = [0_u16; 256];
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    from_wide(&buffer[..length.clamp(0, 256) as usize])
}

fn title(window: HWND) -> String {
    let mut buffer = [0_u16; 256];
    let length = unsafe { GetWindowTextW(window, &mut buffer) };
    from_wide(&buffer[..length.clamp(0, 256) as usize])
}

/// The full path of a process's program, or "" when it cannot be read.
fn process_file(process: u32) -> String {
    let mut buffer = [0_u16; 1024];
    let mut length = buffer.len() as u32;
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process) else { return String::new() };
        let handle = Owned::new(handle);
        if QueryFullProcessImageNameW(*handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length).is_err() {
            return String::new();
        }
    }
    from_wide(&buffer[..(length as usize).min(buffer.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_the_desktop_is_harmless_and_consistent() {
        // Whatever is running (nothing on a build server): the facts must hold together.
        let bars = taskbars();
        assert_eq!(bars.is_empty(), tray().is_none());
        if let Some(tray) = tray() {
            assert_eq!(bars[0].window, tray.window);
            assert!(tray.process != 0 && tray.thread != 0);
        }
        assert!(windows().iter().all(|window| window.visible && window.window != 0));
        let _ = (foreground(), battery_saver_on(), any_maximized());
        assert!(accent_color() <= 0xFF_FFFF);
        assert_eq!(capture(states::EventKinds::NONE, false).windows, []);
    }

    #[test]
    fn this_process_has_a_path() {
        let own = std::env::current_exe().unwrap();
        let read = process_file(std::process::id());
        assert_eq!(std::path::Path::new(&read).file_name(), own.file_name());
        assert_eq!(process_file(0), "");
    }
}
