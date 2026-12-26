//! The pipe between the app and its audio engine. Only the same Windows user can open it, and nothing waits forever.

use super::identity;
use crate::error::{Error, ErrorKind, Result};
use crate::event::Event;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::WaitForMultipleObjects;
use windows::core::HSTRING;

const BUFFER: u32 = 65536;

pub(super) struct Pipe {
    handle: OwnedHandle,
    done: Event,
}

/// Why a transfer didn't happen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum End {
    /// The process this one works for has ended.
    Stopped,
    TimedOut,
    /// The other side is gone, or sent something that makes no sense.
    Closed,
}

/// When to give up on a transfer.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// Giving up as soon as this is signalled, such as another process that has to be alive.
    pub stop: Option<HANDLE>,
    pub until: Option<Instant>,
}

impl Limits {
    pub fn within(time: Duration) -> Self {
        Self { stop: None, until: Some(Instant::now() + time) }
    }
}

impl Pipe {
    /// The server's end. Fails when the name is already in use.
    pub fn serve(name: &str) -> Result<Self> {
        let failed = || Error::new(ErrorKind::Connection, "The audio engine's connection couldn't be opened.");
        let user = identity::user()?;
        let security = identity::Descriptor::parse(&format!("O:{user}D:P(A;;GA;;;{user})"))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.0.0,
            bInheritHandle: false.into(),
        };
        let open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE;
        let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        let handle = unsafe { CreateNamedPipeW(&path(name), open, mode, 1, BUFFER, BUFFER, 0, Some(&attributes)) };
        if handle.is_invalid() {
            return Err(failed());
        }
        // SAFETY: the handle was just made and belongs to nobody else.
        Ok(Self { handle: unsafe { OwnedHandle::from_raw_handle(handle.0) }, done: Event::lasting()? })
    }

    /// Waits for a client.
    pub fn accept(&self, limits: Limits) -> Result<(), End> {
        match self.finish(limits, |operation| unsafe { ConnectNamedPipe(self.raw(), Some(operation)) }) {
            Err((_, error)) if error == Some(ERROR_PIPE_CONNECTED.to_hresult()) => Ok(()),
            other => other.map(drop).map_err(|(end, _)| end),
        }
    }

    /// Drops the current client, so the next one can come.
    pub fn disconnect(&self) {
        let _ = unsafe { DisconnectNamedPipe(self.raw()) };
    }

    /// The client's end, as soon as `server` has opened the pipe. `alive` tells whether it still runs.
    pub fn connect(name: &str, server: u32, limits: Limits, mut alive: impl FnMut() -> bool) -> Result<Self, End> {
        let path = path(name);
        // The server must not be able to act in this process's name.
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS;
        let handle = loop {
            let opened = unsafe { CreateFileW(&path, GENERIC_READ.0 | GENERIC_WRITE.0, FILE_SHARE_NONE, None, OPEN_EXISTING, flags, None) };
            match opened {
                Ok(handle) => break handle,
                Err(error) if error.code() == ERROR_ACCESS_DENIED.to_hresult() || !alive() => return Err(End::Closed),
                // Not there yet, or still busy with an earlier connection.
                Err(_) if limits.until.is_some_and(|until| Instant::now() >= until) => return Err(End::TimedOut),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        // SAFETY: the handle was just made and belongs to nobody else.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        let pipe = Self { handle, done: Event::lasting().map_err(|_| End::Closed)? };
        // Another program may have taken the name first. It gets nothing, above all not the session's secret.
        let mut owner = 0;
        let known = unsafe { GetNamedPipeServerProcessId(pipe.raw(), &mut owner) }.is_ok();
        let same_user = identity::user().is_ok_and(|user| identity::owner_of(pipe.raw()).is_some_and(|owner| owner == user));
        if known && owner == server && same_user { Ok(pipe) } else { Err(End::Closed) }
    }

    pub fn read(&self, mut buffer: &mut [u8], limits: Limits) -> Result<(), End> {
        while !buffer.is_empty() {
            let read = self.finish(limits, |operation| unsafe { ReadFile(self.raw(), Some(buffer), None, Some(operation)) });
            let read = read.map_err(|(end, _)| end)?;
            if read == 0 {
                return Err(End::Closed);
            }
            buffer = &mut buffer[read..];
        }
        Ok(())
    }

    pub fn write(&self, mut bytes: &[u8], limits: Limits) -> Result<(), End> {
        while !bytes.is_empty() {
            let written = self.finish(limits, |operation| unsafe { WriteFile(self.raw(), Some(bytes), None, Some(operation)) });
            bytes = &bytes[written.map_err(|(end, _)| end)?..];
        }
        Ok(())
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    /// Runs one operation to its end or to the limits. Windows is done with the operation's memory when this returns.
    fn finish(
        &self,
        limits: Limits,
        begin: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> Result<usize, (End, Option<windows::core::HRESULT>)> {
        let mut operation = OVERLAPPED { hEvent: self.done.handle(), ..OVERLAPPED::default() };
        let mut given_up = None;
        match begin(&mut operation) {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                given_up = self.wait(limits);
                if given_up.is_some() {
                    let _ = unsafe { CancelIoEx(self.raw(), Some(&operation)) };
                }
            }
            Err(error) => return Err((End::Closed, Some(error.code()))),
        }
        let mut count = 0;
        match unsafe { GetOverlappedResult(self.raw(), &operation, &mut count, true) } {
            Ok(()) => Ok(count as usize),
            Err(error) => Err((given_up.unwrap_or(End::Closed), Some(error.code()))),
        }
    }

    fn wait(&self, Limits { stop, until }: Limits) -> Option<End> {
        let handles = [self.done.handle(), stop.unwrap_or_default()];
        let handles = if stop.is_some() { &handles[..] } else { &handles[..1] };
        let time = until
            .map_or(u32::MAX, |until| until.saturating_duration_since(Instant::now()).as_millis().min(u128::from(u32::MAX - 1)) as u32);
        match unsafe { WaitForMultipleObjects(handles, false, time) } {
            WAIT_OBJECT_0 => None,
            other if other.0 == WAIT_OBJECT_0.0 + 1 => Some(End::Stopped),
            _ => Some(End::TimedOut),
        }
    }
}

fn path(name: &str) -> HSTRING {
    HSTRING::from(format!(r"\\.\pipe\{name}"))
}
