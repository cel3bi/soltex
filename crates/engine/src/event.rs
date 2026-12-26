//! A Windows event, for waiting on several things at once.

use crate::error::{Error, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::core::PCWSTR;

pub(crate) struct Event(OwnedHandle);

impl Event {
    /// Goes back to unset by itself once a waiting thread has seen it.
    pub fn automatic() -> Result<Self> {
        Self::new(false)
    }

    /// Stays set until its next use.
    pub fn lasting() -> Result<Self> {
        Self::new(true)
    }

    fn new(manual: bool) -> Result<Self> {
        let event = unsafe { CreateEventW(None, manual, false, PCWSTR::null()) };
        let event = event.map_err(|_| Error::device("Windows is out of resources."))?;
        // SAFETY: the handle was just made and belongs to nobody else.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(event.0) }))
    }

    pub fn set(&self) {
        let _ = unsafe { SetEvent(self.handle()) };
    }

    pub fn handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }
}
