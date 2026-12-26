//! What Windows is set to: theme, contrast, animation, version, time.

use std::path::Path;

use windows::Win32::Foundation::{COLORREF, FILETIME, HWND, SYSTEMTIME};
use windows::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_VOLUME_DOWN, VK_VOLUME_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR, w};

use soltex_ui::{Accent, Look, Mode, Palette};
use soltex_win::registry::{self, Hive};
use soltex_win::wide;

use crate::settings::{ACCENT, MOTION, MotionPreference, SCALE, Store, THEME, ThemePreference};

/// Turns the volume as the keys on a keyboard do, with the display Windows shows for them.
pub fn press_volume_keys(notches: i32) {
    let key = if notches > 0 { VK_VOLUME_UP } else { VK_VOLUME_DOWN };
    let press = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, dwFlags: flags, ..Default::default() } },
    };
    for _ in 0..notches.unsigned_abs().min(10) {
        unsafe { SendInput(&[press(KEYBD_EVENT_FLAGS(0)), press(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32) };
    }
}

fn high_contrast() -> bool {
    let mut state = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, state.cbSize, Some((&raw mut state).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
            .is_ok()
            && state.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}

fn animates() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

fn apps_light() -> bool {
    registry::read_u32(Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme") == Some(1)
}

pub fn accent(text: &str) -> Accent {
    if let Some(preset) = Accent::PRESETS.into_iter().find(|preset| preset.name().eq_ignore_ascii_case(text)) {
        return preset;
    }
    let hex = text.strip_prefix('#').filter(|hex| hex.len() == 6).and_then(|hex| u32::from_str_radix(hex, 16).ok());
    hex.map_or_else(Accent::default, |value| Accent::Custom(egui::Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)))
}

/// How the window should look now: the person's choices on top of what Windows is set to.
pub fn look(settings: &Store) -> Look {
    let mode = if high_contrast() {
        Mode::HighContrast
    } else {
        match settings.get(&THEME) {
            ThemePreference::Light => Mode::Light,
            ThemePreference::Dark => Mode::Dark,
            ThemePreference::System => {
                if apps_light() {
                    Mode::Light
                } else {
                    Mode::Dark
                }
            }
        }
    };
    Look {
        mode,
        accent: accent(&settings.get(&ACCENT)),
        zoom: settings.get(&SCALE) as f32 / 100.0,
        motion: animates() && settings.get(&MOTION) != MotionPreference::Reduced,
    }
}

/// Gives the window's own title bar the colour of the navigation. Windows 10 only knows light and dark.
pub fn paint_title_bar(window: isize, palette: &Palette) {
    let color = |c: egui::Color32| COLORREF(u32::from(c.r()) | u32::from(c.g()) << 8 | u32::from(c.b()) << 16);
    let window = HWND(window as *mut _);
    let dark = BOOL::from(palette.mode != Mode::Light);
    unsafe {
        let _ = DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), size_of::<BOOL>() as u32);
        for (attribute, value) in [
            (DWMWA_CAPTION_COLOR, color(palette.rail)),
            (DWMWA_TEXT_COLOR, color(palette.muted)),
            (DWMWA_BORDER_COLOR, color(palette.line)),
        ] {
            let _ = DwmSetWindowAttribute(window, attribute, (&raw const value).cast(), size_of::<COLORREF>() as u32);
        }
    }
}

/// "14:05", in local time.
pub fn time_now() -> String {
    let now = unsafe { GetLocalTime() };
    format!("{:02}:{:02}", now.wHour, now.wMinute)
}

/// "Today 14:05", "Yesterday 09:30", or the date the way Windows writes it.
pub fn when(at: std::time::SystemTime) -> String {
    let Some(local) = local_time(at) else { return String::new() };
    let time = format!("{:02}:{:02}", local.wHour, local.wMinute);
    let same_day = |other: SYSTEMTIME| (other.wYear, other.wMonth, other.wDay) == (local.wYear, local.wMonth, local.wDay);
    let now = std::time::SystemTime::now();
    if local_time(now).is_some_and(same_day) {
        return format!("Today {time}");
    }
    if local_time(now - std::time::Duration::from_secs(24 * 3600)).is_some_and(same_day) {
        return format!("Yesterday {time}");
    }
    let mut date = [0; 80];
    let length =
        unsafe { GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&raw const local), PCWSTR::null(), Some(&mut date), PCWSTR::null()) };
    format!("{} {time}", String::from_utf16_lossy(&date[..(length as usize).saturating_sub(1)]))
}

fn local_time(at: std::time::SystemTime) -> Option<SYSTEMTIME> {
    // 100-nanosecond steps since 1601.
    let since = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() / 100 + 116_444_736_000_000_000;
    let since = u64::try_from(since).ok()?;
    let file = FILETIME { dwLowDateTime: since as u32, dwHighDateTime: (since >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&file, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

/// "Windows 11 Home 24H2 (26100.1234)"
pub fn windows_name() -> String {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let text = |name| registry::read_text(Hive::LocalMachine, KEY, name).unwrap_or_default();
    let build = text("CurrentBuildNumber");
    let mut product = text("ProductName");
    // Windows 11 still calls itself 10 here.
    if build.parse::<u32>().is_ok_and(|build| build >= 22_000) {
        product = product.replace("Windows 10", "Windows 11");
    }
    let revision = registry::read_u32(Hive::LocalMachine, KEY, "UBR").unwrap_or(0);
    format!("{product} {} ({build}.{revision})", text("DisplayVersion"))
}

/// Opens a file, folder, `ms-settings:` page or web address the way a double-click would.
pub fn open(target: &str) -> bool {
    unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide(target).as_ptr()), None, None, SW_SHOWNORMAL).0 as isize > 32 }
}

/// Opens File Explorer with the file selected.
pub fn show_file(path: &Path) -> bool {
    let argument = wide(format!("/select,\"{}\"", path.display()));
    unsafe { ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(argument.as_ptr()), None, SW_SHOWNORMAL).0 as isize > 32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_load_by_name_or_colour() {
        assert_eq!(accent("teal"), Accent::Teal);
        assert_eq!(accent("#102030"), Accent::Custom(egui::Color32::from_rgb(0x10, 0x20, 0x30)));
        for bad in ["", "#12", "#zzzzzz", "plaid"] {
            assert_eq!(accent(bad), Accent::Coral);
        }
    }

    #[test]
    fn dates_read_naturally() {
        let now = std::time::SystemTime::now();
        assert!(when(now).starts_with("Today "));
        let year = when(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000));
        assert!(year.contains("23") && year.contains(':') && !year.starts_with("Today"), "{year}");
    }

    #[test]
    fn names_this_windows() {
        let name = windows_name();
        assert!(name.starts_with("Windows ") && name.ends_with(')'), "{name}");
    }
}
