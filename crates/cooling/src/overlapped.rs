//! Windows file requests that can time out or be cancelled.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject};

/// A handle that closes itself.
pub(crate) struct Handle(HANDLE);

// SAFETY: a kernel handle isn't tied to a thread, and the requests made here can overlap.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    /// Takes over a valid handle.
    pub fn new(handle: HANDLE) -> Self {
        Self(handle)
    }
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A Windows event that stays set until it is reset.
#[derive(Clone)]
pub struct Event(Arc<Handle>);

impl Event {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain call; the handle is owned by the wrapper.
        let handle = unsafe { CreateEventW(None, true, false, None) }.map_err(|error| plain(&error))?;
        Ok(Self(Arc::new(Handle::new(handle))))
    }

    pub fn set(&self) {
        // SAFETY: the handle is valid for as long as `self`.
        unsafe {
            let _ = SetEvent(self.0.raw());
        }
    }

    pub fn reset(&self) {
        // SAFETY: as in `set`.
        unsafe {
            let _ = ResetEvent(self.0.raw());
        }
    }

    pub fn is_set(&self) -> bool {
        self.wait(Duration::ZERO)
    }

    /// True once the event is set; false when `timeout` passed first.
    pub fn wait(&self, timeout: Duration) -> bool {
        // SAFETY: as in `set`.
        unsafe { WaitForSingleObject(self.0.raw(), milliseconds(timeout)) == WAIT_OBJECT_0 }
    }
}

fn milliseconds(timeout: Duration) -> u32 {
    u32::try_from(timeout.as_millis()).unwrap_or(INFINITE).min(INFINITE - 1)
}

/// Runs one overlapped request on `file` and returns how many bytes it moved, or `None` when `timeout` passed or `stop`
/// was set first. The request is over when this returns, so its buffer may go away then.
///
/// # Safety
/// `start` must begin at most one request on `file` with the `OVERLAPPED` it is given, on a buffer that outlives this call.
pub(crate) unsafe fn request(
    file: &Handle,
    timeout: Duration,
    stop: &Event,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<Option<usize>> {
    if stop.is_set() {
        return Ok(None);
    }
    let done = Event::new()?;
    let mut overlapped = OVERLAPPED { hEvent: done.0.raw(), ..Default::default() };
    match start(&mut overlapped) {
        Ok(()) => {}
        Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {}
        Err(error) => return Err(plain(&error)),
    }
    let mut moved = 0;
    // SAFETY: `overlapped` lives until the request is over: either it finished, or it is cancelled and waited for here.
    unsafe {
        let finished = WaitForMultipleObjects(&[done.0.raw(), stop.0.raw()], false, milliseconds(timeout)) == WAIT_OBJECT_0;
        if !finished {
            let _ = CancelIoEx(file.raw(), Some(&overlapped));
        }
        match GetOverlappedResult(file.raw(), &overlapped, &mut moved, true) {
            Ok(()) => Ok(Some(moved as usize)),
            Err(error) if !finished && error.code() == ERROR_OPERATION_ABORTED.to_hresult() => Ok(None),
            Err(error) => Err(plain(&error)),
        }
    }
}

/// The Win32 error inside a COM-style one, so `raw_os_error` and the message are the usual ones.
pub(crate) fn plain(error: &windows::core::Error) -> io::Error {
    let code = error.code().0 as u32;
    if code >> 16 == 0x8007 { io::Error::from_raw_os_error((code & 0xFFFF) as i32) } else { io::Error::other(error.message()) }
}
