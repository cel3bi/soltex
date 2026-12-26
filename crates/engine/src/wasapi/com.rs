//! COM, and what Windows audio's error codes mean to a person.

use super::stream::Direction;
use crate::error::{Error, ErrorKind, Result};
use std::marker::PhantomData;
use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_ENDPOINT_CREATE_FAILED, AUDCLNT_E_EXCLUSIVE_MODE_ONLY,
    AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_E_UNSUPPORTED_FORMAT, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::PWSTR;

/// Keeps COM running on this thread, in the multithreaded apartment.
pub(super) struct Com(PhantomData<*const ()>);

impl Com {
    pub fn start() -> Result<Self> {
        match unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            Ok(()) => Ok(Self(PhantomData)),
            Err(error) => Err(unknown("Windows audio couldn't be started", &error)),
        }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// COM must be running on this thread.
pub(super) fn enumerator(_com: &Com) -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|error| unknown("Windows audio is unavailable", &error))
}

/// A sentence with Windows' code at the end, for a support question.
pub(super) fn unknown(what: &str, error: &windows::core::Error) -> Error {
    Error::device(format!("{what} (0x{:08X}).", error.code().0))
}

/// Why a device didn't open or stopped working.
pub(super) fn explain(error: &windows::core::Error, direction: Direction) -> Error {
    let code = error.code();
    if code == AUDCLNT_E_DEVICE_INVALIDATED || code == AUDCLNT_E_RESOURCES_INVALIDATED {
        return Error::new(ErrorKind::DeviceChanged, "The device was unplugged or its sound format changed.");
    }
    Error::device(if code == AUDCLNT_E_DEVICE_IN_USE || code == AUDCLNT_E_EXCLUSIVE_MODE_ONLY {
        "Another app is using this device on its own. Close that app, or turn off exclusive mode for the device in Windows."
    } else if code == AUDCLNT_E_SERVICE_NOT_RUNNING {
        "The Windows Audio service isn't running."
    } else if code == ERROR_NOT_FOUND.to_hresult() {
        "The device is no longer connected."
    } else if code == E_ACCESSDENIED && direction == Direction::Capture {
        "Windows is blocking the microphone. Turn on microphone access for desktop apps in Windows privacy settings."
    } else if code == AUDCLNT_E_UNSUPPORTED_FORMAT {
        "Windows can't convert this device's sound format."
    } else if code == AUDCLNT_E_ENDPOINT_CREATE_FAILED {
        "Windows couldn't open this device. Unplug it and plug it back in, or restart the PC."
    } else {
        return unknown("The device stopped working or didn't open", error);
    })
}

/// A text Windows allocated for us, freed once copied.
pub(super) fn take_text(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    let copy = String::from_utf16_lossy(unsafe { text.as_wide() });
    unsafe { CoTaskMemFree(Some(text.0.cast())) };
    copy
}
