//! The list of playback and recording devices, read again only when Windows says that something changed.

use super::com::{Com, enumerator, take_text, unknown};
use crate::error::Result;
use crate::host::models::Endpoint;
use crate::resample::Clock;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATEMASK_ALL, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, eCapture, eRender,
};
use windows::Win32::System::Com::STGM_READ;
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{GUID, PCWSTR, implement};

const SECOND: u64 = 1_000_000_000;
const MOST_DEVICES: u32 = 512;
const DEVICE_PROPERTIES: GUID = GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0);
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: DEVICE_PROPERTIES, pid: 14 };

/// Fields are let go from top to bottom: everything COM before COM itself.
pub(super) struct Endpoints {
    listener: Option<Listening>,
    enumerator: IMMDeviceEnumerator,
    _com: Com,
    schedule: Schedule,
    observing: bool,
    last: Result<Vec<Endpoint>>,
}

impl Endpoints {
    pub fn new(clock: Arc<dyn Clock>) -> Result<Self> {
        let com = Com::start()?;
        let enumerator = enumerator(&com)?;
        let mut endpoints =
            Self { listener: None, enumerator, _com: com, schedule: Schedule::new(clock), observing: false, last: Ok(Vec::new()) };
        endpoints.set_observing(true);
        Ok(endpoints)
    }

    /// Receiving notifications costs a little even when they are ignored, so nobody listens while nobody needs to know.
    pub fn set_observing(&mut self, observing: bool) {
        if observing == self.observing {
            return;
        }
        self.observing = observing;
        self.listener = observing.then(|| Listening::start(&self.enumerator, &self.schedule.changed)).flatten();
        self.schedule.notified = self.listener.is_some();
        // Anything may have happened in the meantime.
        self.schedule.changed.store(true, Ordering::Release);
    }

    pub fn list(&mut self, fresh: bool) -> Result<Vec<Endpoint>> {
        if fresh || (self.observing && self.schedule.is_due()) {
            self.schedule.begin_read();
            self.last = read(&self.enumerator);
            self.schedule.failed = self.last.is_err();
        }
        self.last.clone()
    }
}

/// When to read the list again. Reading it is the most work an idle engine does, so it follows Windows' notifications
/// and not a timer.
struct Schedule {
    clock: Arc<dyn Clock>,
    changed: Arc<AtomicBool>,
    last_read: u64,
    /// Windows reports changes, so a slow check is enough otherwise.
    notified: bool,
    failed: bool,
}

impl Schedule {
    const POLL: u64 = SECOND;
    const SAFETY_CHECK: u64 = 60 * SECOND;

    fn new(clock: Arc<dyn Clock>) -> Self {
        Self { clock, changed: Arc::new(AtomicBool::new(true)), last_read: 0, notified: false, failed: false }
    }

    fn is_due(&self) -> bool {
        let every = if self.notified && !self.failed { Self::SAFETY_CHECK } else { Self::POLL };
        self.changed.load(Ordering::Acquire) || self.clock.now().saturating_sub(self.last_read) >= every
    }

    /// Clears the mark before reading, so a change during the read causes another one.
    fn begin_read(&mut self) {
        self.changed.store(false, Ordering::Release);
        self.last_read = self.clock.now();
    }
}

fn read(enumerator: &IMMDeviceEnumerator) -> Result<Vec<Endpoint>> {
    let failed = |error: windows::core::Error| unknown("Windows couldn't list the audio devices", &error);
    let mut endpoints = Vec::new();
    for flow in [eRender, eCapture] {
        let list = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE(DEVICE_STATEMASK_ALL)) }.map_err(failed)?;
        let count = unsafe { list.GetCount() }.map_err(failed)?;
        // A device that vanishes while the list is read, or can't be read at all, doesn't hide the others.
        endpoints.extend((0..count.min(MOST_DEVICES)).filter_map(|index| describe(&unsafe { list.Item(index) }.ok()?, flow)));
    }
    Ok(endpoints)
}

fn describe(device: &IMMDevice, flow: EDataFlow) -> Option<Endpoint> {
    let id = take_text(unsafe { device.GetId() }.ok()?);
    let is_active = unsafe { device.GetState() }.ok()? == DEVICE_STATE_ACTIVE;
    let name = friendly_name(device).unwrap_or_else(|| "Unavailable".to_owned());
    let transport_id = transport(&name).map(str::to_owned);
    Some(Endpoint { id, name, is_capture: flow == eCapture, is_active, transport_id })
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
    let value = unsafe { device.OpenPropertyStore(STGM_READ).ok()?.GetValue(&FRIENDLY_NAME) }.ok()?;
    // The value is freed when it goes out of scope, after the copy.
    let name = unsafe {
        let value = &value.Anonymous.Anonymous;
        let text = value.Anonymous.pwszVal;
        (value.vt == VT_LPWSTR && !text.is_null()).then(|| String::from_utf16_lossy(text.as_wide()))
    }?;
    let name: String = name.chars().filter(|character| !character.is_control()).collect();
    Some(name.trim().to_owned()).filter(|name| !name.is_empty())
}

/// The base cable has several playback pins that all come out of one recording device.
fn transport(name: &str) -> Option<&'static str> {
    name.to_lowercase().contains("(vb-audio virtual cable)").then_some("vb-audio-base-cable")
}

struct Listening {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl Listening {
    /// `None` when Windows doesn't report changes; the list is then read every second.
    fn start(enumerator: &IMMDeviceEnumerator, changed: &Arc<AtomicBool>) -> Option<Self> {
        let client: IMMNotificationClient = Listener { changed: changed.clone() }.into();
        unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }.ok()?;
        Some(Self { enumerator: enumerator.clone(), client })
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        let _ = unsafe { self.enumerator.UnregisterEndpointNotificationCallback(&self.client) };
    }
}

#[implement(IMMNotificationClient)]
struct Listener {
    changed: Arc<AtomicBool>,
}

impl Listener {
    fn mark(&self) -> windows::core::Result<()> {
        self.changed.store(true, Ordering::Release);
        Ok(())
    }
}

impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        self.mark()
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.mark()
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.mark()
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, _id: &PCWSTR) -> windows::core::Result<()> {
        // The mixer only uses devices that were chosen by hand.
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
        // Some drivers change their own properties many times a second; only a new name matters here.
        if key.fmtid == FRIENDLY_NAME.fmtid && key.pid == FRIENDLY_NAME.pid { self.mark() } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resample::tests::VirtualClock;

    #[test]
    fn the_list_follows_notifications_and_not_a_timer() {
        let clock = Arc::new(VirtualClock::default());
        clock.set(100.0);
        let mut schedule = Schedule::new(clock.clone());
        assert!(schedule.is_due(), "read once at the start");
        schedule.begin_read();
        schedule.notified = true;
        clock.set(130.0);
        assert!(!schedule.is_due(), "nothing changed");
        schedule.changed.store(true, Ordering::Release);
        assert!(schedule.is_due(), "Windows reported a change");
        schedule.begin_read();
        schedule.changed.store(true, Ordering::Release);
        assert!(schedule.is_due(), "a change during the read is not lost");
        schedule.begin_read();
        clock.set(190.0);
        assert!(schedule.is_due(), "a slow check catches what was not reported");
        schedule.begin_read();
        schedule.failed = true;
        assert!(!schedule.is_due(), "a failed read is not repeated in a tight loop");
        clock.set(191.0);
        assert!(schedule.is_due(), "but soon");
        schedule.failed = false;
        assert!(!schedule.is_due());
        schedule.notified = false;
        assert!(schedule.is_due(), "without notifications it looks every second");
    }

    #[test]
    fn both_ends_of_the_base_cable_are_known() {
        assert_eq!(transport("CABLE Input (VB-Audio Virtual Cable)"), Some("vb-audio-base-cable"));
        assert_eq!(transport("CABLE In 16ch (VB-Audio Virtual Cable)"), transport("CABLE Output (VB-Audio Virtual Cable)"));
        assert_eq!(transport("CABLE-A Input (VB-Audio Cable A)"), None);
    }

    /// Reads the device list of the PC it runs on, which may have no devices. Opens none of them.
    #[test]
    fn lists_this_computers_devices() {
        let Ok(mut endpoints) = Endpoints::new(Arc::new(VirtualClock::default())) else { return };
        let Ok(first) = endpoints.list(false) else { return };
        assert!(first.iter().all(|endpoint| !endpoint.id.is_empty() && !endpoint.name.is_empty()));
        endpoints.set_observing(false);
        assert_eq!(endpoints.list(false).unwrap(), first);
        endpoints.set_observing(true);
        assert!(endpoints.schedule.is_due());
    }
}
