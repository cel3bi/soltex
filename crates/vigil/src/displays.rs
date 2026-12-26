//! The monitors, and what each one does.

use std::collections::HashMap;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY};
use windows::core::{BOOL, PCWSTR};

use soltex_win::from_wide;

use crate::config::{AlarmScreens, MonitorMode, VigilConfig};

/// A place on the desktop, in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl From<RECT> for Area {
    fn from(r: RECT) -> Self {
        Self { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top }
    }
}

impl From<Area> for RECT {
    fn from(a: Area) -> Self {
        Self { left: a.x, top: a.y, right: a.x + a.width, bottom: a.y + a.height }
    }
}

/// One active monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// Windows' device path: what the settings remember a monitor by.
    pub id: String,
    /// The model Windows knows it by, or "Display 2".
    pub name: String,
    pub area: Area,
    /// Windows' main one.
    pub main: bool,
    pub(crate) handle: isize,
}

impl Monitor {
    /// Its model code, for logs.
    pub(crate) fn model(&self) -> &str {
        model(&self.id)
    }

    /// Black, unless the owner chose something else.
    pub fn mode(&self, config: &VigilConfig) -> MonitorMode {
        config.monitor_mode(&self.id)
    }

    /// Does the alarm show here? Not asked about the prompt's, where it always does.
    pub(crate) fn has_alarm(&self, config: &VigilConfig) -> bool {
        match config.alarm_screens {
            AlarmScreens::All => true,
            AlarmScreens::Main => false,
            AlarmScreens::Chosen => config.alarm_monitors.iter().any(|id| id.eq_ignore_ascii_case(&self.id)),
        }
    }
}

/// `\\?\DISPLAY#ABC1234#5&12345678&0&UID4353#{...}` is an ABC1234.
pub(crate) fn model(id: &str) -> &str {
    id.split('#').nth(1).unwrap_or(id)
}

/// The monitor the PIN prompt goes on: the chosen one if it is connected, else Windows' main one.
pub fn prompt_monitor<'a>(config: &VigilConfig, monitors: &'a [Monitor]) -> Option<&'a Monitor> {
    let chosen = config.prompt_monitor.as_deref().and_then(|id| monitors.iter().find(|monitor| monitor.id.eq_ignore_ascii_case(id)));
    chosen.or_else(|| monitors.iter().find(|monitor| monitor.main)).or_else(|| monitors.first())
}

/// The monitors that are on now.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<HMONITOR>) };
        list.push(monitor);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut handles as isize)) };
    let names = model_names();
    handles
        .into_iter()
        .filter_map(|handle| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            unsafe { GetMonitorInfoW(handle, (&raw mut info).cast::<MONITORINFO>()) }.ok().ok()?;
            let device = from_wide(&info.szDevice);
            let mut details = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            let known =
                unsafe { EnumDisplayDevicesW(PCWSTR(info.szDevice.as_ptr()), 0, &mut details, EDD_GET_DEVICE_INTERFACE_NAME) }.as_bool();
            let id = if known { from_wide(&details.DeviceID) } else { device.clone() };
            let number: String = device.chars().filter(char::is_ascii_digit).collect();
            let name =
                names.get(&id.to_uppercase()).filter(|name| !name.is_empty()).cloned().unwrap_or_else(|| format!("Display {number}"));
            let main = info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0;
            Some(Monitor { id, name, area: info.monitorInfo.rcMonitor.into(), main, handle: handle.0 as isize })
        })
        .collect()
}

/// Model names by device path, in capitals.
fn model_names() -> HashMap<String, String> {
    let mut names = HashMap::new();
    let (mut path_count, mut mode_count) = (0, 0);
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) }.is_err() {
        return names;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let asked = unsafe {
        QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), None)
    };
    if asked.is_err() {
        return names;
    }
    for path in paths.iter().take(path_count as usize) {
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } == 0 {
            names.insert(
                from_wide(&target.monitorDevicePath).to_uppercase(),
                from_wide(&target.monitorFriendlyDeviceName).trim().to_owned(),
            );
        }
    }
    names
}

/// Changes when a monitor comes, goes, moves or changes size.
pub(crate) fn layout(monitors: &[Monitor]) -> String {
    let mut keys: Vec<String> =
        monitors.iter().map(|m| format!("{}|{},{},{}x{}", m.id, m.area.x, m.area.y, m.area.width, m.area.height)).collect();
    keys.sort();
    keys.join(";")
}

/// Finds the monitors. A test makes them up.
pub(crate) trait Monitors: Send + Sync {
    fn now(&self) -> Vec<Monitor>;
}

#[cfg(not(test))]
pub(crate) struct Connected;

#[cfg(not(test))]
impl Monitors for Connected {
    fn now(&self) -> Vec<Monitor> {
        monitors()
    }
}

#[cfg(test)]
pub(crate) mod pretend {
    use super::*;
    use std::sync::Mutex;

    /// Made-up monitors: `ID x y width height` each, split by semicolons, the main one first.
    pub(crate) struct Pretend(Mutex<Vec<Monitor>>);

    impl Pretend {
        pub(crate) fn new(spec: &str) -> Self {
            Self(Mutex::new(parse(spec)))
        }
        pub(crate) fn set(&self, spec: &str) {
            *self.0.lock().unwrap() = parse(spec);
        }
    }

    impl Monitors for Pretend {
        fn now(&self) -> Vec<Monitor> {
            self.0.lock().unwrap().clone()
        }
    }

    fn parse(spec: &str) -> Vec<Monitor> {
        spec.split(';')
            .enumerate()
            .map(|(index, one)| {
                let mut parts = one.split_whitespace();
                let id = parts.next().unwrap().to_owned();
                let n: Vec<i32> = parts.map(|part| part.parse().unwrap()).collect();
                Monitor { name: id.clone(), id, area: Area { x: n[0], y: n[1], width: n[2], height: n[3] }, main: index == 0, handle: 0 }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MonitorSetting;

    fn monitor(model: &str, main: bool) -> Monitor {
        let area = Area { x: 0, y: 0, width: 1920, height: 1080 };
        Monitor { id: format!(r"\\?\DISPLAY#{model}#5&1&0&UID1#{{x}}"), name: model.into(), area, main, handle: 0 }
    }

    #[test]
    fn monitors_are_black_unless_told_otherwise() {
        let (one, other) = (monitor("ABC1234", true), monitor("XYZ9876", false));
        let mut config = VigilConfig::default();
        assert_eq!(one.mode(&config), MonitorMode::Black);
        config.monitors = vec![MonitorSetting { id: one.id.to_uppercase(), name: String::new(), mode: MonitorMode::Leave }];
        assert_eq!((one.mode(&config), other.mode(&config)), (MonitorMode::Leave, MonitorMode::Black));
        assert_eq!(one.model(), "ABC1234");
    }

    #[test]
    fn the_prompt_goes_to_the_chosen_monitor_or_the_main_one() {
        let (a, b) = (monitor("AAA0001", false), monitor("BBB0002", true));
        let both = [a.clone(), b.clone()];
        let mut config = VigilConfig::default();
        assert_eq!(prompt_monitor(&config, &both), Some(&b));
        assert_eq!(prompt_monitor(&config, &both[..1]), Some(&a)); // no main one
        config.prompt_monitor = Some(a.id.to_lowercase());
        assert_eq!(prompt_monitor(&config, &both), Some(&a));
        assert_eq!(prompt_monitor(&config, &both[1..]), Some(&b)); // unplugged
        assert_eq!(prompt_monitor(&config, &[]), None);
    }

    #[test]
    fn the_alarm_shows_where_it_was_chosen_to() {
        let one = monitor("AAA0001", false);
        let mut config = VigilConfig::default();
        assert!(one.has_alarm(&config));
        config.alarm_screens = AlarmScreens::Main;
        assert!(!one.has_alarm(&config));
        config.alarm_screens = AlarmScreens::Chosen;
        assert!(!one.has_alarm(&config));
        config.alarm_monitors = vec![one.id.to_uppercase()];
        assert!(one.has_alarm(&config));
    }

    #[test]
    fn a_layout_changes_with_the_monitors_and_not_with_their_order() {
        let (a, b) = (monitor("AAA0001", false), monitor("BBB0002", true));
        let moved = Monitor { area: Area { x: -1920, ..b.area }, ..b.clone() };
        assert_eq!(layout(&[a.clone(), b.clone()]), layout(&[b.clone(), a.clone()]));
        assert_ne!(layout(&[a.clone(), b]), layout(&[a, moved]));
    }

    /// A build server may have none.
    #[test]
    fn this_pcs_monitors_have_names() {
        for monitor in monitors() {
            assert!(!monitor.name.is_empty() && !monitor.id.is_empty() && monitor.area.width > 0, "{monitor:?}");
        }
    }
}
