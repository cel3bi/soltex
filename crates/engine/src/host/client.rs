//! The app's side of the audio engine: starts its process, asks it things, and ends it.

use super::identity;
use super::models::{AudioProfile, HostSnapshot};
use super::pipe::{End, Limits, Pipe};
use super::protocol::{self, Reply, Request, VERSION, operation};
use super::server::{EXIT_IN_USE, Invitation};
use super::store::PROFILE_FILE;
use crate::error::{Error, ErrorKind, Result};
use std::io::{ErrorKind as Io, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// Connecting and the answer together.
const REQUEST_PATIENCE: Duration = Duration::from_secs(12);
/// Fading out and closing every device.
const CLOSE_PATIENCE: Duration = Duration::from_secs(8);
const KILL_PATIENCE: Duration = Duration::from_secs(3);

/// The program that runs the audio engine. The app names itself, with the argument that makes it call
/// [`run_audio_host`](super::run_audio_host) with the arguments after that one.
#[derive(Clone, PartialEq, Debug)]
pub struct HostProgram {
    pub path: PathBuf,
    pub arguments: Vec<String>,
}

/// What the engine can be asked to do.
#[derive(Clone, PartialEq, Debug)]
pub(super) enum Action {
    Read,
    Start,
    Stop,
    Apply(Box<AudioProfile>),
    StartStream,
    StartTest(String),
    StopTest,
}

/// The audio engine, wherever it runs.
pub(super) trait Engine: Send {
    fn request(&mut self, action: Action) -> Result<HostSnapshot>;
    /// Fades out, closes every device and ends. Does nothing when it isn't running.
    fn close(&mut self) -> Result<()>;
}

pub(super) struct HostClient {
    program: HostProgram,
    folder: PathBuf,
    running: Option<Running>,
    request_patience: Duration,
    close_patience: Duration,
}

struct Running {
    child: Child,
    name: String,
    secret: String,
    pipe: Option<Pipe>,
}

impl HostClient {
    /// `folder` holds the audio profile. Starts nothing until the first request.
    pub fn new(program: HostProgram, folder: PathBuf) -> Self {
        Self { program, folder, running: None, request_patience: REQUEST_PATIENCE, close_patience: CLOSE_PATIENCE }
    }
}

impl Running {
    fn start(program: &HostProgram, folder: &Path) -> Result<Self> {
        let refused = |error: std::io::Error| match error.kind() {
            Io::NotFound => {
                Error::new(ErrorKind::Connection, "The audio engine is missing from this installation. Reinstall Soltex to restore it.")
            }
            _ => Error::new(ErrorKind::Connection, "Windows didn't let the audio engine start."),
        };
        std::fs::create_dir_all(folder).map_err(|_| Error::new(ErrorKind::File, "The audio settings folder couldn't be created."))?;
        let secret = identity::secret()?;
        let invitation = Invitation {
            pipe: identity::pipe_name(folder)?,
            profile: folder.join(PROFILE_FILE),
            owner: std::process::id(),
            owner_start: identity::own_start()?,
        };
        let mut child = Command::new(&program.path)
            .args(&program.arguments)
            .args(invitation.to_args())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .map_err(refused)?;
        if let Some(mut input) = child.stdin.take() {
            // If this fails the process ends by itself, and connecting reports that.
            let _ = writeln!(input, "{secret}");
        }
        Ok(Self { child, name: invitation.pipe, secret, pipe: None })
    }

    /// The exit code once the process has ended.
    fn ended(&mut self) -> Option<i32> {
        self.child.try_wait().ok().flatten().map(|status| status.code().unwrap_or(-1))
    }

    fn connect(&mut self, until: Instant) -> Result<Pipe> {
        if let Some(pipe) = self.pipe.take() {
            return Ok(pipe);
        }
        let limits = Limits { stop: None, until: Some(until) };
        let id = self.child.id();
        Pipe::connect(&self.name, id, limits, || matches!(self.child.try_wait(), Ok(None))).map_err(|end| match (self.ended(), end) {
            (Some(EXIT_IN_USE), _) => Error::new(ErrorKind::Connection, "Another audio host already owns this user/profile."),
            (Some(code), _) => Error::new(ErrorKind::Connection, format!("Audio host exited with code {code}.")),
            (None, End::TimedOut) => Error::new(ErrorKind::Timeout, "The audio engine didn't answer in time."),
            (None, _) => Error::new(ErrorKind::Connection, "The audio engine's connection was refused."),
        })
    }

    /// Sends one request and waits for its answer. The connection is kept only when both went well, since whatever comes
    /// later on a broken one could belong to anything. A request is never sent twice: it may have had its effect.
    fn exchange(&mut self, mut request: Request, until: Instant) -> Result<Reply> {
        let pipe = self.connect(until)?;
        let limits = Limits { stop: None, until: Some(until) };
        (request.version, request.id, request.token) = (VERSION, identity::request_id()?, self.secret.clone());
        let reply = protocol::write(&pipe, &request, limits).and_then(|()| {
            let left = until.saturating_duration_since(Instant::now());
            protocol::read::<Reply>(&pipe, limits, left)
        });
        let reply = reply.map_err(|end| {
            let kind = if end == End::TimedOut { ErrorKind::Timeout } else { ErrorKind::Connection };
            Error::new(kind, "Lost the connection to the audio engine. Check the current state before you try the change again.")
        })?;
        if reply.version != VERSION || reply.id != request.id {
            return Err(Error::new(ErrorKind::Connection, "Audio host response identity mismatch."));
        }
        self.pipe = Some(pipe);
        Ok(reply)
    }

    /// Waits for the process to end. Returns its exit code, or `None` when it still runs.
    fn wait(&mut self, until: Instant) -> Option<i32> {
        loop {
            match self.ended() {
                None if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                ended => return ended,
            }
        }
    }

    fn close(mut self, patience: Duration) -> Result<()> {
        let failed = |text: String| Err(Error::new(ErrorKind::Connection, text));
        if let Some(code) = self.ended() {
            return if code == 0 { Ok(()) } else { failed(format!("Audio host exited with code {code}.")) };
        }
        let until = Instant::now() + patience;
        let reply = self.exchange(Request { operation: operation::SHUTDOWN.to_owned(), ..Request::default() }, until);
        let Some(code) = self.wait(until) else {
            let _ = self.child.kill();
            self.wait(Instant::now() + KILL_PATIENCE);
            return failed(
                "The owned audio helper required a forced stop after graceful shutdown failed. No other process was terminated.".to_owned(),
            );
        };
        match reply {
            Err(_) => failed("The owned audio helper exited, but did not confirm a clean shutdown.".to_owned()),
            Ok(Reply { error: Some(error), error_kind, .. }) => Err(Error::new(error_kind.unwrap_or(ErrorKind::Device), error)),
            Ok(_) if code != 0 => failed(format!("Audio host exited with code {code}.")),
            Ok(_) => Ok(()),
        }
    }
}

impl Engine for HostClient {
    fn request(&mut self, action: Action) -> Result<HostSnapshot> {
        let until = Instant::now() + self.request_patience;
        if self.running.as_mut().is_some_and(|running| running.ended().is_some()) {
            self.running = None;
        }
        let running = match &mut self.running {
            Some(running) => running,
            none => none.insert(Running::start(&self.program, &self.folder)?),
        };
        let (operation, profile, capture_endpoint_id) = match action {
            Action::Read => (operation::READ, None, None),
            Action::Start => (operation::START, None, None),
            Action::Stop => (operation::STOP, None, None),
            Action::Apply(profile) => (operation::APPLY, Some(*profile), None),
            Action::StartStream => (operation::START_STREAM, None, None),
            Action::StartTest(endpoint) => (operation::START_TEST, None, Some(endpoint)),
            Action::StopTest => (operation::STOP_TEST, None, None),
        };
        let request = Request { operation: operation.to_owned(), profile, capture_endpoint_id, ..Request::default() };
        let reply = running.exchange(request, until)?;
        match (reply.error, reply.snapshot) {
            (Some(error), _) => Err(Error::new(reply.error_kind.unwrap_or(ErrorKind::Device), error)),
            (None, Some(snapshot)) => Ok(snapshot),
            (None, None) => Err(Error::new(ErrorKind::Connection, "Host response contains no state.")),
        }
    }

    fn close(&mut self) -> Result<()> {
        self.running.take().map_or(Ok(()), |running| running.close(self.close_patience))
    }
}

impl Drop for HostClient {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
