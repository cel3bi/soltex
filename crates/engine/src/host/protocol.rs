//! What goes through the pipe: a length and one JSON document each way.

use super::models::{AudioProfile, HostSnapshot};
use super::pipe::{End, Limits, Pipe};
use crate::error::ErrorKind;
use crate::json::record;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

pub(super) const VERSION: u32 = 1;
pub(super) const MAXIMUM_MESSAGE: usize = 524_288;

pub(super) mod operation {
    pub const READ: &str = "read";
    pub const START: &str = "start";
    pub const STOP: &str = "stop";
    pub const APPLY: &str = "apply";
    pub const START_STREAM: &str = "stream-start";
    pub const START_TEST: &str = "mic-test";
    pub const STOP_TEST: &str = "mic-test-stop";
    pub const SHUTDOWN: &str = "shutdown";
}

record! {
    pub struct Request {
        "Version" version: u32 = 0,
        "Id" id: String = String::new(),
        "Token" token: String = String::new(),
        "Operation" operation: String = String::new(),
        "Profile" profile: Option<AudioProfile> = None,
        "CaptureEndpointId" capture_endpoint_id: Option<String> = None,
    }
}

record! {
    pub struct Reply {
        "Version" version: u32 = 0,
        "Id" id: String = String::new(),
        "Snapshot" snapshot: Option<HostSnapshot> = None,
        "Error" error: Option<String> = None,
        "ErrorKind" error_kind: Option<ErrorKind> = None,
    }
}

pub(super) fn write(pipe: &Pipe, message: &impl Serialize, limits: Limits) -> Result<(), End> {
    let mut bytes = vec![0; 4];
    serde_json::to_writer(&mut bytes, message).map_err(|_| End::Closed)?;
    let length = bytes.len() - 4;
    if length > MAXIMUM_MESSAGE {
        return Err(End::Closed);
    }
    bytes[..4].copy_from_slice(&(length as u32).to_le_bytes());
    pipe.write(&bytes, limits)
}

/// Waits for a message within `wait`; once it has begun, the rest has to follow within `patience`.
pub(super) fn read<T: DeserializeOwned>(pipe: &Pipe, wait: Limits, patience: Duration) -> Result<T, End> {
    let mut length = [0; 4];
    pipe.read(&mut length[..1], wait)?;
    let limits = Limits { stop: wait.stop, ..Limits::within(patience) };
    pipe.read(&mut length[1..], limits)?;
    let length = u32::from_le_bytes(length) as usize;
    if !(1..=MAXIMUM_MESSAGE).contains(&length) {
        return Err(End::Closed);
    }
    let mut body = vec![0; length];
    pipe.read(&mut body, limits)?;
    serde_json::from_slice(&body).map_err(|_| End::Closed)
}
