//! COM on the current thread.

use std::marker::PhantomData;

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HRESULT;

/// Keep it for as long as the thread uses COM objects, and drop those first.
pub(crate) struct Apartment {
    entered: bool,
    /// It belongs to the thread that made it.
    _thread: PhantomData<*const ()>,
}

impl Apartment {
    /// A thread that is already set up the other way (a window's thread) works as well, and stays as it is.
    pub(crate) fn enter() -> Self {
        Self { entered: unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok(), _thread: PhantomData }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.entered {
            unsafe { CoUninitialize() };
        }
    }
}

/// Why Windows refused, in a sentence; `None` when it has no words for it either.
pub(crate) fn reason(code: HRESULT) -> Option<String> {
    let known = match code.0 as u32 {
        0x8007_0005 | 0x8004_1003 => "Windows denied access.",
        0x8007_000E => "There isn't enough memory.",
        0x8007_0BC2 => "Windows needs a restart first.",
        0x8007_0652 | 0x8024_0016 => "Another installation is running.",
        // Every way Windows Update has of saying that it can't reach its server.
        0x8024_4000..=0x8024_4FFF | 0x8024_0438 | 0x8007_2EE0..=0x8007_2EFF | 0x8007_2F8F | 0x800C_0005 => {
            "The update service could not be reached. Check your internet connection."
        }
        _ => {
            let text = code.message();
            let text = text.trim().trim_end_matches('.');
            return (!text.is_empty()).then(|| format!("{text}."));
        }
    };
    Some(known.into())
}
