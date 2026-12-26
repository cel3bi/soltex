//! The engine's process: serves its one app and ends with it.

use super::controller::{Controller, OpenDevices};
use super::identity::{self, Process};
use super::models::HostSnapshot;
use super::pipe::{End, Limits, Pipe};
use super::protocol::{self, Reply, Request, VERSION, operation};
use crate::devices::Devices;
use crate::error::{Error, ErrorKind, Result};
use crate::wasapi::WindowsDevices;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateSemaphoreW;
use windows::core::HSTRING;

/// Exit code when another engine already works for the same user and folder.
pub(super) const EXIT_IN_USE: i32 = 3;
const EXIT_FAILED: i32 = 1;
const TOKEN_PATIENCE: Duration = Duration::from_secs(10);
/// How long a new client may take to show the secret, and any client to finish a message it began.
const REQUEST_PATIENCE: Duration = Duration::from_secs(30);
const REPLY_PATIENCE: Duration = Duration::from_secs(10);

/// What the app passes on the command line. The secret isn't there, since every program of the same user can read command
/// lines; it comes through standard input.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Invitation {
    pub pipe: String,
    pub profile: PathBuf,
    pub owner: u32,
    /// When the owner was started, so another process that got its number later isn't taken for it.
    pub owner_start: i64,
}

impl Invitation {
    pub fn parse(args: &[String]) -> Result<Self> {
        let parse = || {
            let [pipe_flag, pipe, token_flag, "-", profile_flag, profile, owner_flag, owner, start_flag, start] =
                <[&str; 10]>::try_from(args.iter().map(String::as_str).collect::<Vec<_>>()).ok()?
            else {
                return None;
            };
            let flags = [pipe_flag, token_flag, profile_flag, owner_flag, start_flag];
            let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
            (flags == ["--pipe", "--token", "--profile", "--owner-pid", "--owner-start"]
                && pipe.starts_with("Soltex.Audio.Host.")
                && pipe.len() <= 80
                && !pipe.contains(['\\', '/'])
                && digits(owner)
                && digits(start))
            .then_some(())?;
            let profile = std::path::absolute(profile).ok()?;
            Some(Self { pipe: pipe.to_owned(), profile, owner: owner.parse().ok()?, owner_start: start.parse().ok()? })
        };
        parse().ok_or_else(|| {
            Error::invalid("The audio helper must be launched by its Soltex client with a valid owner and protocol identity.")
        })
    }

    pub fn to_args(&self) -> Vec<String> {
        let (owner, start) = (self.owner.to_string(), self.owner_start.to_string());
        let profile = self.profile.to_string_lossy();
        ["--pipe", &self.pipe, "--token", "-", "--profile", &profile, "--owner-pid", &owner, "--owner-start", &start]
            .map(str::to_owned)
            .to_vec()
    }
}

/// Runs the audio engine until the app that started this process ends or tells it to. `args` are the arguments after the
/// one that selects this mode. Returns the exit code.
///
/// It opens no device until the app asks it to start audio.
pub fn run_audio_host(args: &[String]) -> i32 {
    let run = || {
        let invitation = Invitation::parse(args)?;
        let token = read_token(std::io::stdin(), TOKEN_PATIENCE)?;
        serve(&invitation, &token, Arc::new(WindowsDevices::open))
    };
    match run() {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            if error.kind() == ErrorKind::Busy { EXIT_IN_USE } else { EXIT_FAILED }
        }
    }
}

/// Reads one line with the session's secret. Anything else, or nothing in time, is refused.
pub(super) fn read_token(input: impl Read + Send + 'static, patience: Duration) -> Result<String> {
    let (line, answer) = channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = BufReader::new(input.take(66)).read_until(b'\n', &mut text);
        let _ = line.send(text);
    });
    let text = answer.recv_timeout(patience).unwrap_or_default();
    let text = text.strip_suffix(b"\n").unwrap_or(&text);
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    if text.len() != 64 || !text.iter().all(u8::is_ascii_hexdigit) {
        return Err(Error::invalid("The audio helper did not receive a valid session secret from its owner."));
    }
    Ok(String::from_utf8_lossy(text).into_owned())
}

/// Makes the devices, again after a failure.
pub(super) type DeviceFactory = Arc<dyn Fn() -> Result<Box<dyn Devices>> + Send + Sync>;

pub(super) fn serve(invitation: &Invitation, token: &str, devices: DeviceFactory) -> Result<()> {
    let _ownership = claim(&invitation.pipe)?;
    let owner = Process::open(invitation.owner).filter(|owner| owner.started() == Some(invitation.owner_start));
    // Without its app there is nobody to work for.
    let Some(owner) = owner else { return Ok(()) };
    let pipe = Pipe::serve(&invitation.pipe)?;
    let stop = Some(owner.handle());
    let mut engine = Engine { profile: invitation.profile.clone(), devices, controller: None };
    loop {
        match pipe.accept(Limits { stop, until: None }) {
            Ok(()) => {}
            Err(End::Stopped) => return engine.close(),
            // The client was gone again before it was let in. The sound goes on, and so does the wait for the next one.
            Err(_) => {
                pipe.disconnect();
                continue;
            }
        }
        match converse(&pipe, stop, token, &mut engine) {
            Some(result) => return result,
            None => pipe.disconnect(),
        }
    }
}

/// Answers one client until it leaves. Returns the result to end with once the engine has shut down.
fn converse(pipe: &Pipe, stop: Option<HANDLE>, token: &str, engine: &mut Engine) -> Option<Result<()>> {
    // Someone who hasn't shown the secret yet can't keep the app out for long. The app itself may be silent for hours.
    let mut wait = Limits { stop, ..Limits::within(REQUEST_PATIENCE) };
    loop {
        let request: Request = match protocol::read(pipe, wait, REQUEST_PATIENCE) {
            Ok(request) => request,
            Err(End::Stopped) => return Some(engine.close()),
            Err(_) => return None,
        };
        if request.version != VERSION || request.id.is_empty() || !identity::same_secret(&request.token, token) {
            return None;
        }
        wait.until = None;
        let mut reply = Reply { version: VERSION, id: request.id.clone(), ..Reply::default() };
        let shutdown = request.operation == operation::SHUTDOWN;
        let answer = if shutdown { engine.close().map(|()| None) } else { engine.answer(request).map(Some) };
        let result = match answer {
            Ok(snapshot) => {
                reply.snapshot = snapshot;
                Ok(())
            }
            Err(error) => {
                (reply.error, reply.error_kind) = (Some(error.to_string()), Some(error.kind()));
                Err(error)
            }
        };
        let sent = protocol::write(pipe, &reply, Limits { stop, ..Limits::within(REPLY_PATIENCE) });
        if shutdown {
            return Some(result);
        }
        match sent {
            Ok(()) => {}
            Err(End::Stopped) => return Some(engine.close()),
            Err(_) => return None,
        }
    }
}

struct Engine {
    profile: PathBuf,
    devices: DeviceFactory,
    controller: Option<Controller>,
}

impl Engine {
    fn answer(&mut self, request: Request) -> Result<HostSnapshot> {
        let controller = match &mut self.controller {
            Some(controller) if controller.is_alive() => controller,
            // The first time, or again when Windows audio was not available before.
            empty => {
                let devices = self.devices.clone();
                let open: OpenDevices = Box::new(move || devices());
                empty.insert(Controller::new(Some(self.profile.clone()), open, true)?)
            }
        };
        match (request.operation.as_str(), request.profile, request.capture_endpoint_id) {
            (operation::READ, ..) => controller.read(),
            (operation::START, ..) => controller.start(),
            (operation::STOP, ..) => controller.stop(),
            (operation::APPLY, Some(profile), _) => controller.apply(profile),
            (operation::START_STREAM, ..) => controller.start_stream(),
            (operation::START_TEST, _, Some(endpoint)) => controller.start_test(endpoint),
            (operation::STOP_TEST, ..) => controller.stop_test(),
            _ => Err(Error::invalid("Unknown or incomplete audio host operation.")),
        }
    }

    fn close(&mut self) -> Result<()> {
        self.controller.take().map_or(Ok(()), Controller::close)
    }
}

/// Makes this the only engine for the user and folder, for as long as the result is kept.
fn claim(pipe: &str) -> Result<OwnedHandle> {
    let semaphore = unsafe { CreateSemaphoreW(None, 0, 1, &HSTRING::from(format!(r"Local\{pipe}.Owner"))) };
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let taken = || Error::busy("Another audio host already owns this user/profile.");
    let semaphore = semaphore.map_err(|_| taken())?;
    // SAFETY: the handle was just made and belongs to nobody else.
    let semaphore = unsafe { OwnedHandle::from_raw_handle(semaphore.0) };
    if existed { Err(taken()) } else { Ok(semaphore) }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
