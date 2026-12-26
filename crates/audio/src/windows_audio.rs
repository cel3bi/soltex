//! Core Audio, the part of Windows that knows its audio devices and app volumes.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

use windows::Win32::Foundation::{ERROR_NOT_FOUND, PROPERTYKEY, S_OK};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl, IAudioMeterInformation,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE, DEVICE_STATEMASK_ALL, EDataFlow,
    ERole, IAudioSessionControl2, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
    ISimpleAudioVolume, MMDeviceEnumerator, eCapture, eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, implement, interface};

use crate::backend::{
    CoreAudio, Events, Found, FoundDevice, Level, Meter, Process, SessionHandle, SessionIdentity, SessionLevel, SessionState,
};
use crate::devices::{DeviceState, Direction, Role};
use crate::error::{Error, Result};
use crate::process::{ProcessHandle, file_description};

const MOST_DEVICES: u32 = 512;
/// Marks changes made here, for other programs that listen.
const OUR_CHANGES: GUID = GUID::from_u128(0xC22CB8D7_954A_4A37_AC6C_78EF23080AD2);

const DEVICE_PROPERTIES: GUID = GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0);
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: DEVICE_PROPERTIES, pid: 14 };
const BUS_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: DEVICE_PROPERTIES, pid: 24 };
const FORM_FACTOR: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 0 };
const DEVICE_FORMAT: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xf19f064d_082c_4e27_bc73_6882a1bb8e4c), pid: 0 };

const POLICY_CONFIG: GUID = GUID::from_u128(0x870AF99C_171D_4F9E_AF0D_E63DF40C2BC9);

/// Windows' own switch for the default device, which its volume flyout uses. It isn't documented; the methods before
/// the needed one are only here to keep its place.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    unsafe fn get_mix_format(&self) -> HRESULT;
    unsafe fn get_device_format(&self) -> HRESULT;
    unsafe fn reset_device_format(&self) -> HRESULT;
    unsafe fn set_device_format(&self) -> HRESULT;
    unsafe fn get_processing_period(&self) -> HRESULT;
    unsafe fn set_processing_period(&self) -> HRESULT;
    unsafe fn get_share_mode(&self) -> HRESULT;
    unsafe fn set_share_mode(&self) -> HRESULT;
    unsafe fn get_property_value(&self) -> HRESULT;
    unsafe fn set_property_value(&self) -> HRESULT;
    unsafe fn set_default_endpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    unsafe fn set_endpoint_visibility(&self) -> HRESULT;
}

/// Keeps COM running on this thread, in the multithreaded apartment.
pub(crate) struct Com(PhantomData<*const ()>);

impl Com {
    pub fn start() -> Result<Self> {
        match unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            Ok(()) => Ok(Self(PhantomData)),
            Err(error) => Err(problem("Windows audio couldn't be started", &error)),
        }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// A sentence with Windows' code at the end, for a support question.
fn problem(what: &str, error: &windows::core::Error) -> Error {
    Error::new(format!("{what} (0x{:08X}).", error.code().0))
}

fn rejected(what: &str, error: &windows::core::Error) -> Error {
    Error::new(format!("Windows audio rejected {what} (0x{:08X}). Refresh devices and try again.", error.code().0))
}

/// A text Windows allocated for us, freed once copied.
fn take_text(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    let copy = String::from_utf16_lossy(unsafe { text.as_wide() });
    unsafe { CoTaskMemFree(Some(text.0.cast())) };
    copy
}

pub(crate) fn open() -> Result<WindowsAudio> {
    let com = Com::start()?;
    let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
    let enumerator = enumerator.map_err(|error| problem("Windows audio is unavailable", &error))?;
    Ok(WindowsAudio { levels: HashMap::new(), listener: None, events: None, enumerator, descriptions: HashMap::new(), _com: com })
}

/// Fields are let go from top to bottom: everything COM before COM itself.
pub(crate) struct WindowsAudio {
    levels: HashMap<String, WatchedLevel>,
    listener: Option<Listening>,
    events: Option<Arc<Events>>,
    enumerator: IMMDeviceEnumerator,
    /// Product names by program file, which don't change while a program runs.
    descriptions: HashMap<String, Option<String>>,
    _com: Com,
}

struct Listening {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl Drop for Listening {
    fn drop(&mut self) {
        let _ = unsafe { self.enumerator.UnregisterEndpointNotificationCallback(&self.client) };
    }
}

/// A device's volume control that reports changes for as long as it is held.
struct WatchedLevel {
    control: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl Drop for WatchedLevel {
    fn drop(&mut self) {
        let _ = unsafe { self.control.UnregisterControlChangeNotify(&self.callback) };
    }
}

fn flow(direction: Direction) -> EDataFlow {
    match direction {
        Direction::Output => eRender,
        Direction::Input => eCapture,
    }
}

fn native_role(role: Role) -> ERole {
    match role {
        Role::Console => eConsole,
        Role::Multimedia => eMultimedia,
        Role::Communications => eCommunications,
    }
}

impl WindowsAudio {
    fn device(&self, id: &str) -> Result<IMMDevice> {
        unsafe { self.enumerator.GetDevice(&HSTRING::from(id)) }
            .map_err(|_| Error::new("The selected endpoint is no longer present. Its saved preference can be retained."))
    }

    fn activate<T: Interface>(&self, id: &str) -> Result<T> {
        let device = self.device(id)?;
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|error| problem("The device didn't open", &error))
    }

    fn volume_control(&mut self, id: &str) -> Result<IAudioEndpointVolume> {
        if let Some(watched) = self.levels.get(id) {
            return Ok(watched.control.clone());
        }
        self.activate(id)
    }

    /// Runs `work` on the device's volume control, once more on a new control when the held one has gone stale.
    fn with_volume<T>(&mut self, id: &str, what: &str, work: impl Fn(&IAudioEndpointVolume) -> windows::core::Result<T>) -> Result<T> {
        let control = self.volume_control(id)?;
        match work(&control) {
            Ok(value) => Ok(value),
            Err(error) if self.levels.remove(id).is_none() => Err(rejected(what, &error)),
            Err(_) => work(&self.activate(id)?).map_err(|error| rejected(what, &error)),
        }
    }
}

impl CoreAudio for WindowsAudio {
    fn listen(&mut self, events: &Arc<Events>) -> Result<()> {
        self.events = Some(events.clone());
        let client: IMMNotificationClient = Listener { events: events.clone() }.into();
        unsafe { self.enumerator.RegisterEndpointNotificationCallback(&client) }
            .map_err(|error| problem("Windows can't report device changes", &error))?;
        self.listener = Some(Listening { enumerator: self.enumerator.clone(), client });
        Ok(())
    }

    fn devices(&mut self, direction: Direction) -> Result<Found> {
        let failed = |error: windows::core::Error| problem("The device list couldn't be read", &error);
        let list = unsafe { self.enumerator.EnumAudioEndpoints(flow(direction), DEVICE_STATE(DEVICE_STATEMASK_ALL)) }.map_err(failed)?;
        let count = unsafe { list.GetCount() }.map_err(failed)?;
        let mut found = Found { cut_short: count > MOST_DEVICES, ..Found::default() };
        for index in 0..count.min(MOST_DEVICES) {
            match unsafe { list.Item(index) }.and_then(|device| describe(&device)) {
                Ok(device) => found.devices.push(device),
                Err(_) => found.unreadable += 1,
            }
        }
        Ok(found)
    }

    fn default_device(&mut self, direction: Direction, role: Role) -> Result<Option<String>> {
        match unsafe { self.enumerator.GetDefaultAudioEndpoint(flow(direction), native_role(role)) } {
            Ok(device) => unsafe { device.GetId() }.map(|id| Some(take_text(id))),
            Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
            Err(error) => Err(error),
        }
        .map_err(|error| problem("The default device couldn't be read", &error))
    }

    fn set_default_device(&mut self, id: &str, role: Role) -> Result<()> {
        let config: IPolicyConfig = unsafe { CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL) }
            .map_err(|error| problem("Windows' device switch is unavailable", &error))?;
        let id = HSTRING::from(id);
        unsafe { config.set_default_endpoint(PCWSTR(id.as_ptr()), native_role(role)) }
            .ok()
            .map_err(|error| problem("Windows did not switch the device", &error))
    }

    fn level(&mut self, id: &str) -> Result<Level> {
        self.with_volume(id, "volume", |control| unsafe {
            Ok(Level { volume: control.GetMasterVolumeLevelScalar()?, muted: control.GetMute()?.as_bool() })
        })
    }

    fn set_volume(&mut self, id: &str, volume: f32) -> Result<()> {
        self.with_volume(id, "volume", |control| unsafe { control.SetMasterVolumeLevelScalar(volume, &OUR_CHANGES) })
    }

    fn set_muted(&mut self, id: &str, muted: bool) -> Result<()> {
        // Windows answers S_FALSE when nothing had to change, which is fine too.
        self.with_volume(id, "mute", |control| unsafe { control.SetMute(muted, &OUR_CHANGES) })
    }

    fn watch_levels(&mut self, ids: &[&str]) {
        self.levels.retain(|id, _| ids.contains(&id.as_str()));
        let Some(events) = self.events.clone() else { return };
        for id in ids {
            if self.levels.contains_key(*id) {
                continue;
            }
            let Ok(control) = self.activate::<IAudioEndpointVolume>(id) else { continue };
            let callback: IAudioEndpointVolumeCallback = LevelListener { id: (*id).to_owned(), events: events.clone() }.into();
            if unsafe { control.RegisterControlChangeNotify(&callback) }.is_ok() {
                self.levels.insert((*id).to_owned(), WatchedLevel { control, callback });
            }
        }
    }

    fn open_meter(&mut self, id: &str) -> Result<Box<dyn Meter>> {
        Ok(Box::new(DeviceMeter(self.activate(id)?)))
    }

    fn sessions(&mut self, device_id: &str, most: usize) -> Result<(Vec<Box<dyn SessionHandle>>, bool)> {
        let manager: IAudioSessionManager2 = self.activate(device_id)?;
        let failed = |error: windows::core::Error| problem("Its apps couldn't be listed", &error);
        let list = unsafe { manager.GetSessionEnumerator() }.map_err(failed)?;
        let count = unsafe { list.GetCount() }.map_err(failed)?;
        let count = usize::try_from(count).unwrap_or(0);
        let mut sessions: Vec<Box<dyn SessionHandle>> = Vec::with_capacity(count.min(most));
        for index in 0..count.min(most) {
            // A session can end while the list is read; the others still count.
            let Ok(control) = (unsafe { list.GetSession(index as i32) }) else { continue };
            if let (Ok(control), Ok(volume)) = (control.cast::<IAudioSessionControl2>(), control.cast::<ISimpleAudioVolume>()) {
                let meter = control.cast::<IAudioMeterInformation>().ok();
                sessions.push(Box::new(WindowsSession { control, volume, meter }));
            }
        }
        Ok((sessions, count > most))
    }

    fn process(&mut self, id: u32) -> Option<Process> {
        let process = ProcessHandle::open(id).filter(ProcessHandle::is_running)?;
        let started = process.started()?;
        let path = process.path();
        let description = path.as_ref().and_then(|path| {
            if self.descriptions.len() > 256 {
                self.descriptions.clear();
            }
            self.descriptions.entry(path.clone()).or_insert_with(|| file_description(Path::new(path))).clone()
        });
        Some(Process { started, path, description })
    }
}

fn describe(device: &IMMDevice) -> windows::core::Result<FoundDevice> {
    let id = take_text(unsafe { device.GetId() }?);
    let state = match unsafe { device.GetState() }?.0 {
        1 => DeviceState::Active,
        2 => DeviceState::Disabled,
        4 => DeviceState::NotPresent,
        8 => DeviceState::Unplugged,
        _ => DeviceState::Unknown,
    };
    // A device without readable properties is still listed, so its volume can be used.
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok();
    let text = |key| store.as_ref().and_then(|store| read_text(store, key));
    let form = store.as_ref().and_then(|store| read_number(store, &FORM_FACTOR));
    Ok(FoundDevice { id, name: text(&FRIENDLY_NAME).unwrap_or_default(), state, bus: text(&BUS_NAME), form })
}

fn read_value(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<PROPVARIANT> {
    unsafe { store.GetValue(key) }.ok()
}

fn read_text(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    let value = read_value(store, key)?;
    // The value is freed when it goes out of scope, after the copy.
    unsafe {
        let value = &value.Anonymous.Anonymous;
        let text = value.Anonymous.pwszVal;
        (value.vt == VT_LPWSTR && !text.is_null()).then(|| String::from_utf16_lossy(text.as_wide()))
    }
}

fn read_number(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<u32> {
    let value = read_value(store, key)?;
    unsafe {
        let value = &value.Anonymous.Anonymous;
        (value.vt == VT_UI4).then(|| value.Anonymous.ulVal)
    }
}

struct DeviceMeter(IAudioMeterInformation);

impl Meter for DeviceMeter {
    fn peak(&mut self) -> Result<f32> {
        unsafe { self.0.GetPeakValue() }.map_err(|error| problem("The peak reading is unavailable", &error))
    }
}

struct WindowsSession {
    control: IAudioSessionControl2,
    volume: ISimpleAudioVolume,
    meter: Option<IAudioMeterInformation>,
}

fn session_problem(error: windows::core::Error) -> Error {
    problem("Windows session control failed", &error)
}

impl SessionHandle for WindowsSession {
    fn identity(&self) -> Result<SessionIdentity> {
        let instance_id = take_text(unsafe { self.control.GetSessionInstanceIdentifier() }.map_err(session_problem)?);
        let mut process_id = 0;
        // Called directly because success has two meanings: S_OK for one process, another code for a shared session.
        let answer = unsafe { (Interface::vtable(&self.control).GetProcessId)(Interface::as_raw(&self.control), &mut process_id) };
        answer.ok().map_err(session_problem)?;
        let is_system_sounds = unsafe { self.control.IsSystemSoundsSession() } == S_OK;
        Ok(SessionIdentity { instance_id, process_id, single_process: answer == S_OK, is_system_sounds })
    }

    fn display_name(&self) -> Option<String> {
        unsafe { self.control.GetDisplayName() }.ok().map(take_text)
    }

    fn icon_path(&self) -> Option<String> {
        unsafe { self.control.GetIconPath() }.ok().map(take_text)
    }

    fn level(&self) -> Result<SessionLevel> {
        let state = match unsafe { self.control.GetState() }.map_err(session_problem)? {
            state if state == AudioSessionStateActive => SessionState::Active,
            state if state == AudioSessionStateExpired => SessionState::Expired,
            _ => SessionState::Inactive,
        };
        let volume = unsafe { self.volume.GetMasterVolume() }.map_err(session_problem)?;
        let muted = unsafe { self.volume.GetMute() }.map_err(session_problem)?.as_bool();
        let peak = self.meter.as_ref().and_then(|meter| unsafe { meter.GetPeakValue() }.ok());
        Ok(SessionLevel { state, volume, muted, peak })
    }

    fn set_volume(&self, volume: f32) -> Result<()> {
        unsafe { self.volume.SetMasterVolume(volume, &OUR_CHANGES) }.map_err(session_problem)
    }

    fn set_muted(&self, muted: bool) -> Result<()> {
        unsafe { self.volume.SetMute(muted, &OUR_CHANGES) }.map_err(session_problem)
    }
}

/// Windows calls this from its own threads. Nothing here waits, and no panic may reach Windows.
#[implement(IMMNotificationClient)]
struct Listener {
    events: Arc<Events>,
}

impl Listener {
    fn report(&self, id: &PCWSTR, report: impl Fn(&Events, &str)) -> windows::core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let id = if id.is_null() { String::new() } else { String::from_utf16_lossy(unsafe { id.as_wide() }) };
            report(&self.events, &id);
        }));
        Ok(())
    }
}

impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        self.report(id, Events::device_reconnected)
    }

    fn OnDeviceAdded(&self, id: &PCWSTR) -> windows::core::Result<()> {
        self.report(id, Events::device_reconnected)
    }

    fn OnDeviceRemoved(&self, id: &PCWSTR) -> windows::core::Result<()> {
        self.report(id, Events::device_reconnected)
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, id: &PCWSTR) -> windows::core::Result<()> {
        self.report(id, |events, _| events.devices_changed())
    }

    fn OnPropertyValueChanged(&self, id: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
        // Vendor software changes its own properties many times a second. Reading every device again for each of those
        // would never end, so only the two properties that matter count, and the others cost nothing.
        match relevant(key) {
            Relevant::No => Ok(()),
            Relevant::Name => self.report(id, |events, _| events.devices_changed()),
            Relevant::Format => self.report(id, Events::device_reconnected),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Relevant {
    No,
    Name,
    Format,
}

fn relevant(key: &PROPERTYKEY) -> Relevant {
    let is = |other: &PROPERTYKEY| key.fmtid == other.fmtid && key.pid == other.pid;
    if is(&FRIENDLY_NAME) {
        Relevant::Name
    } else if is(&DEVICE_FORMAT) {
        Relevant::Format
    } else {
        Relevant::No
    }
}

/// Reports one device's volume and mute changes.
#[implement(IAudioEndpointVolumeCallback)]
struct LevelListener {
    id: String,
    events: Arc<Events>,
}

impl IAudioEndpointVolumeCallback_Impl for LevelListener_Impl {
    fn OnNotify(&self, _data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| self.events.level_changed(&self.id)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_name_or_format_is_worth_reading_devices_again() {
        assert_eq!(relevant(&FRIENDLY_NAME), Relevant::Name);
        assert_eq!(relevant(&DEVICE_FORMAT), Relevant::Format);
        assert_eq!(relevant(&PROPERTYKEY { pid: 2, ..FRIENDLY_NAME }), Relevant::No);
        assert_eq!(relevant(&PROPERTYKEY { fmtid: OUR_CHANGES, pid: 14 }), Relevant::No);
    }
}
