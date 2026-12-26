//! Things done to the PC itself while it's locked: something plugged in to USB, or the charger pulled out.

use std::collections::HashSet;
use std::ffi::c_void;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_ALL_DEVICES, CM_GET_DEVICE_INTERFACE_LIST_FLAGS, CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
    CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW, CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL,
    CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_0, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
    CM_Register_Notification, CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::core::{GUID, PCWSTR};

use crate::win::guarded;

const USB_DEVICE: GUID = GUID::from_u128(0xA5DCBF10_6530_11D2_901F_00C04FB951ED);

/// Can this PC tell when its charger goes? Only one with a battery.
pub fn has_battery() -> bool {
    const NO_BATTERY: u8 = 128;
    const UNKNOWN: u8 = 255;
    power_status().is_some_and(|status| status.BatteryFlag != UNKNOWN && status.BatteryFlag & NO_BATTERY == 0)
}

fn power_status() -> Option<SYSTEM_POWER_STATUS> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.ok().map(|()| status)
}

/// Notices when the charger goes. Windows doesn't say, so ask every so often.
pub(crate) struct Charger {
    on: Option<bool>,
}

impl Charger {
    pub(crate) fn new() -> Self {
        Self { on: if has_battery() { plugged_in() } else { None } }
    }

    /// True once, when it has been pulled out since the last look.
    pub(crate) fn pulled_out(&mut self) -> bool {
        self.on.is_some() && self.changed_to(plugged_in())
    }

    fn changed_to(&mut self, now: Option<bool>) -> bool {
        let was = self.on;
        self.on = now.or(was);
        was == Some(true) && now == Some(false)
    }
}

/// `None`: can't tell just now.
fn plugged_in() -> Option<bool> {
    match power_status()?.ACLineStatus {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Watches USB until it's dropped.
pub(crate) struct Usb {
    registration: HCMNOTIFICATION,
    watching: *mut Watching,
}

// Nothing in it belongs to a thread, and the only thing done with it is ending it.
unsafe impl Send for Usb {}

struct Watching {
    /// Plugged in when the lock started.
    there: HashSet<String>,
    /// Ever plugged in to this PC.
    known: HashSet<String>,
    told: Box<dyn Fn(bool) + Send + Sync>,
}

impl Watching {
    /// `None` if it was there all along, else whether this PC has had it before.
    fn arrived(&self, device: &str) -> Option<bool> {
        let device = device.to_uppercase();
        (!self.there.contains(&device)).then(|| self.known.contains(&device))
    }
}

impl Usb {
    /// `told` is called, on a thread of Windows' own, when something that wasn't there is plugged in: with whether this PC has ever
    /// had it before.
    pub(crate) fn watch(told: impl Fn(bool) + Send + Sync + 'static) -> Option<Self> {
        let watching = Box::into_raw(Box::new(Watching {
            there: devices(CM_GET_DEVICE_INTERFACE_LIST_PRESENT),
            known: devices(CM_GET_DEVICE_INTERFACE_LIST_ALL_DEVICES),
            told: Box::new(told),
        }));
        let filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            u: CM_NOTIFY_FILTER_0 { DeviceInterface: CM_NOTIFY_FILTER_0_0 { ClassGuid: USB_DEVICE } },
            ..Default::default()
        };
        let mut registration = HCMNOTIFICATION::default();
        if unsafe { CM_Register_Notification(&filter, Some(watching.cast()), Some(changed), &mut registration) } != CR_SUCCESS {
            drop(unsafe { Box::from_raw(watching) });
            return None;
        }
        Some(Self { registration, watching })
    }
}

impl Drop for Usb {
    fn drop(&mut self) {
        unsafe {
            // Waits for a call that's under way, so nothing uses it after this.
            CM_Unregister_Notification(self.registration);
            drop(Box::from_raw(self.watching));
        }
    }
}

unsafe extern "system" fn changed(
    _: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    data: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    if action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL && !context.is_null() && !data.is_null() {
        guarded((), || {
            let watching = unsafe { &*context.cast::<Watching>() };
            let link = unsafe { PCWSTR((&raw const (*data).u.DeviceInterface.SymbolicLink).cast()).to_string() }.unwrap_or_default();
            if let Some(known) = watching.arrived(&link) {
                (watching.told)(known);
            }
        });
    }
    0
}

fn devices(which: CM_GET_DEVICE_INTERFACE_LIST_FLAGS) -> HashSet<String> {
    let mut size = 0;
    unsafe {
        if CM_Get_Device_Interface_List_SizeW(&mut size, &USB_DEVICE, PCWSTR::null(), which) != CR_SUCCESS {
            return HashSet::new();
        }
        let mut list = vec![0; size as usize];
        if CM_Get_Device_Interface_ListW(&USB_DEVICE, PCWSTR::null(), &mut list, which) != CR_SUCCESS {
            return HashSet::new();
        }
        list.split(|&unit| unit == 0).filter(|name| !name.is_empty()).map(|name| String::from_utf16_lossy(name).to_uppercase()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_something_new_counts() {
        let watching = Watching { there: ["MOUSE".into()].into(), known: ["MOUSE".into(), "STICK".into()].into(), told: Box::new(|_| {}) };
        assert_eq!(watching.arrived("mouse"), None);
        assert_eq!(watching.arrived("Stick"), Some(true));
        assert_eq!(watching.arrived("Stranger"), Some(false));
    }

    #[test]
    fn the_charger_goes_once() {
        let mut charger = Charger { on: Some(true) };
        assert!(!charger.changed_to(Some(true)));
        assert!(!charger.changed_to(None)); // can't tell
        assert!(charger.changed_to(Some(false)));
        assert!(!charger.changed_to(Some(false)));
        assert!(!charger.changed_to(Some(true)));
        assert!(!Charger { on: None }.pulled_out());
    }

    /// Only listens. A build server may have no USB at all.
    #[test]
    fn it_can_watch_and_stop() {
        drop(Usb::watch(|_| {}));
        assert!(devices(CM_GET_DEVICE_INTERFACE_LIST_ALL_DEVICES).is_superset(&devices(CM_GET_DEVICE_INTERFACE_LIST_PRESENT)));
    }
}
