//! COM on the calling thread.

use windows::Win32::System::Com::{COINIT, CoInitializeEx, CoUninitialize};

/// COM for as long as this lives; declare it before the objects that need it. A thread that already uses COM another way
/// stays as it is.
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn start(kind: COINIT) -> Self {
        Self(unsafe { CoInitializeEx(None, kind) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}
