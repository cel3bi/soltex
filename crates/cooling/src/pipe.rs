//! The cooling helper's pipe: one JSON line in, one JSON line out, per connection.

use std::io;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use soltex_win::registry::{self, Hive};
use soltex_win::wide;
use windows::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_NONE, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::PCWSTR;

use crate::board::{BoardConfig, BoardController, BoardReading};
use crate::overlapped::{Event, Handle, plain, request};

const PIPE_NAME: &str = "Soltex.CoolingHelper.v1";
/// The helper's Windows service.
pub const SERVICE_NAME: &str = "SoltexCoolingHelper";
/// The longest request accepted; a curve and a few header ids fit many times over.
const MAXIMUM_MESSAGE: usize = 64 * 1024;
const INSTANCES: u32 = 4;

/// Who may connect: the local system and administrators fully, people signed in at this PC (not over the network) to
/// read and write. Anything they can ask is inside the helper's safety limits.
const HELPER_ACCESS: &str = "D:P(D;;0x1f019f;;;NU)(A;;0x1f019f;;;SY)(A;;0x1f019f;;;BA)(A;;0x12019b;;;IU)";

/// "read" (the latest reading) or "configure" (a new config).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Request {
    op: String,
    config: Option<BoardConfig>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Response {
    ok: bool,
    reading: Option<BoardReading>,
    error: Option<String>,
}

/// Joins what `read` gives into one line. `None` when the other side closed without sending anything.
fn line(mut read: impl FnMut(&mut [u8]) -> io::Result<usize>) -> io::Result<Option<String>> {
    let mut buffer = [0; 4096];
    let mut line = Vec::new();
    loop {
        let count = read(&mut buffer)?;
        let end = buffer[..count].iter().position(|byte| *byte == b'\n');
        line.extend_from_slice(&buffer[..end.unwrap_or(count)]);
        if line.len() > MAXIMUM_MESSAGE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "The message is too long."));
        }
        if count == 0 && line.is_empty() {
            return Ok(None);
        }
        if count == 0 || end.is_some() {
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

/// One end of a connection, with the moment by which everything must be over.
struct Connection<'a> {
    pipe: &'a Handle,
    stop: &'a Event,
    until: Instant,
}

impl Connection<'_> {
    fn finish(&self, moved: io::Result<Option<usize>>) -> io::Result<usize> {
        match moved {
            Ok(Some(count)) => Ok(count),
            Ok(None) => Err(io::Error::new(io::ErrorKind::TimedOut, "The other side didn't answer in time.")),
            Err(error) => Err(error),
        }
    }

    /// 0 when the other side closed.
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        let (data, length) = (buffer.as_mut_ptr(), buffer.len());
        // SAFETY: `buffer` outlives the request, and nothing else looks at it meanwhile.
        let moved = unsafe {
            request(self.pipe, left, self.stop, |o| {
                ReadFile(self.pipe.raw(), Some(std::slice::from_raw_parts_mut(data, length)), None, Some(o))
            })
        };
        match self.finish(moved) {
            Err(error) if is(&error, ERROR_BROKEN_PIPE) => Ok(0),
            other => other,
        }
    }

    fn write(&self, text: &str) -> io::Result<()> {
        let bytes = format!("{text}\n").into_bytes();
        let mut sent = 0;
        while sent < bytes.len() {
            let left = self.until.saturating_duration_since(Instant::now());
            // SAFETY: `bytes` outlives the request.
            let moved = unsafe { request(self.pipe, left, self.stop, |o| WriteFile(self.pipe.raw(), Some(&bytes[sent..]), None, Some(o))) };
            sent += self.finish(moved)?;
        }
        Ok(())
    }
}

fn is(error: &io::Error, code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    error.raw_os_error() == Some(code.0 as i32)
}

type Save = Arc<dyn Fn(&BoardConfig) + Send + Sync>;

/// The helper's side of the pipe. Each connection gets one answer; nothing a client sends reaches the hardware
/// unchecked. Dropping it closes the pipe.
pub struct BoardPipeServer {
    stop: Event,
    workers: Vec<JoinHandle<()>>,
}

impl BoardPipeServer {
    /// `save` gets every accepted config, already made safe. Fails when the pipe's name is taken.
    pub fn start(controller: Arc<BoardController>, save: Save) -> io::Result<Self> {
        Self::start_as(PIPE_NAME, HELPER_ACCESS, &controller, &save)
    }

    fn start_as(name: &str, access: &str, controller: &Arc<BoardController>, save: &Save) -> io::Result<Self> {
        // All of them now: the first claims the name, and none is ever closed for another program to take its place.
        let pipes = (0..INSTANCES).map(|index| create(name, access, index == 0)).collect::<io::Result<Vec<_>>>()?;
        let mut server = Self { stop: Event::new()?, workers: Vec::new() };
        for pipe in pipes {
            let (stop, controller, save) = (server.stop.clone(), controller.clone(), save.clone());
            let work = move || serve(&pipe, &stop, &controller, &*save);
            server.workers.push(std::thread::Builder::new().name("cooling pipe".into()).spawn(work)?);
        }
        Ok(server)
    }
}

impl Drop for BoardPipeServer {
    fn drop(&mut self) {
        self.stop.set();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion below, freed once.
        unsafe {
            LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

fn create(name: &str, access: &str, first: bool) -> io::Result<Handle> {
    let (path, access) = (wide(format!(r"\\.\pipe\{name}")), wide(access));
    let mut descriptor = Descriptor(PSECURITY_DESCRIPTOR::default());
    let open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { Default::default() };
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: the strings and the descriptor outlive the calls that use them.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(access.as_ptr()), SDDL_REVISION_1, &mut descriptor.0, None)
            .map_err(|error| plain(&error))?;
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: false.into(),
        };
        let pipe = CreateNamedPipeW(PCWSTR(path.as_ptr()), open, mode, INSTANCES, 4096, 4096, 0, Some(&security));
        if pipe == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(Handle::new(pipe)) }
    }
}

fn serve(pipe: &Handle, stop: &Event, controller: &BoardController, save: &dyn Fn(&BoardConfig)) {
    while !stop.is_set() {
        // SAFETY: a connect has no buffer.
        let connected = match unsafe { request(pipe, Duration::MAX, stop, |o| ConnectNamedPipe(pipe.raw(), Some(o))) } {
            Ok(connected) => connected.is_some(),
            Err(error) => is(&error, ERROR_PIPE_CONNECTED),
        };
        if connected {
            let connection = Connection { pipe, stop, until: Instant::now() + Duration::from_secs(10) };
            // A client that sends nonsense or goes away only loses its own answer.
            let _ = answer(&connection, controller, save);
        }
        // SAFETY: the pipe is open; without a client this does nothing.
        let reset = unsafe { DisconnectNamedPipe(pipe.raw()) };
        if !connected && reset.is_err() {
            stop.wait(Duration::from_millis(200));
        }
    }
}

fn answer(connection: &Connection, controller: &BoardController, save: &dyn Fn(&BoardConfig)) -> io::Result<()> {
    let response = handle(line(|buffer| connection.read(buffer))?.as_deref(), controller, save);
    connection.write(&serde_json::to_string(&response)?)?;
    // Disconnecting throws away what the client hasn't read yet, so it closes first.
    while connection.read(&mut [0; 256])? > 0 {}
    Ok(())
}

fn handle(line: Option<&str>, controller: &BoardController, save: &dyn Fn(&BoardConfig)) -> Response {
    let refuse = |error: &str| Response { error: Some(error.to_owned()), ..Response::default() };
    let Some(line) = line else { return refuse("Empty request.") };
    let Ok(request) = serde_json::from_str::<Request>(line) else { return refuse("Unreadable request.") };
    match (request.op.as_str(), request.config) {
        ("read", _) => {}
        ("configure", Some(config)) => {
            let config = config.normalize();
            controller.configure(config.clone());
            save(&config);
        }
        _ => return refuse("Unknown request."),
    }
    Response { ok: true, reading: Some(controller.reading()), error: None }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HelperState {
    #[default]
    NotInstalled,
    /// Installed, but its pipe doesn't answer (stopping, starting or failed).
    NotAnswering,
    Running,
}

/// Soltex's side: talks to the helper, without administrator rights. A call takes at most three seconds, less once
/// `stop` is set.
pub trait BoardLink: Send {
    /// As of the last call.
    fn state(&self) -> HelperState;

    /// The helper's latest reading, or `None` when it doesn't answer.
    fn read(&mut self, stop: &Event) -> Option<BoardReading>;

    /// Hands the helper a new config; false when it didn't take it.
    fn configure(&mut self, config: &BoardConfig, stop: &Event) -> bool;
}

/// For a second copy of Soltex: reads what the helper reports, and leaves its config to the copy that drives the fans.
pub struct OnlyLooks(pub Box<dyn BoardLink>);

impl BoardLink for OnlyLooks {
    fn state(&self) -> HelperState {
        self.0.state()
    }
    fn read(&mut self, stop: &Event) -> Option<BoardReading> {
        self.0.read(stop)
    }
    fn configure(&mut self, _: &BoardConfig, _: &Event) -> bool {
        true
    }
}

pub struct BoardPipeClient {
    pipe: String,
    installed: fn() -> bool,
    state: HelperState,
}

impl Default for BoardPipeClient {
    fn default() -> Self {
        Self::new(PIPE_NAME, helper_installed)
    }
}

/// True when the helper's service is registered (everyone may read the service list).
pub fn helper_installed() -> bool {
    registry::key_exists(Hive::LocalMachine, &format!(r"SYSTEM\CurrentControlSet\Services\{SERVICE_NAME}"))
}

impl BoardPipeClient {
    fn new(name: &str, installed: fn() -> bool) -> Self {
        Self { pipe: format!(r"\\.\pipe\{name}"), installed, state: HelperState::NotInstalled }
    }

    fn send(&mut self, request: &Request, stop: &Event) -> Option<Response> {
        let response = self.exchange(request, stop);
        self.state = match response {
            Ok(_) => HelperState::Running,
            Err(_) if (self.installed)() => HelperState::NotAnswering,
            Err(_) => HelperState::NotInstalled,
        };
        response.ok()
    }

    fn exchange(&self, request: &Request, stop: &Event) -> io::Result<Response> {
        let until = Instant::now() + Duration::from_secs(3);
        let pipe = loop {
            match connect(&self.pipe) {
                Err(error) if is(&error, ERROR_PIPE_BUSY) && Instant::now() < until && !stop.wait(Duration::from_millis(50)) => {}
                other => break other?,
            }
        };
        let connection = Connection { pipe: &pipe, stop, until };
        connection.write(&serde_json::to_string(request)?)?;
        let answer = line(|buffer| connection.read(buffer))?.ok_or(io::ErrorKind::UnexpectedEof)?;
        Ok(serde_json::from_str(&answer)?)
    }
}

fn connect(path: &str) -> io::Result<Handle> {
    let path = wide(path);
    let access = (FILE_GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES).0;
    // Whoever answers may learn who is asking, but can't act as them.
    let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
    // SAFETY: `path` is terminated and outlives the call.
    unsafe { CreateFileW(PCWSTR(path.as_ptr()), access, FILE_SHARE_NONE, None, OPEN_EXISTING, flags, None) }
        .map(Handle::new)
        .map_err(|error| plain(&error))
}

impl BoardLink for BoardPipeClient {
    fn state(&self) -> HelperState {
        self.state
    }

    fn read(&mut self, stop: &Event) -> Option<BoardReading> {
        self.send(&Request { op: "read".into(), config: None }, stop)?.reading
    }

    fn configure(&mut self, config: &BoardConfig, stop: &Event) -> bool {
        self.send(&Request { op: "configure".into(), config: Some(config.clone()) }, stop).is_some_and(|response| response.ok)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::board::lock;
    use crate::curve::FanCurve;
    use crate::fakes::{FakeBoard, ManualClock};

    /// Only the account running the tests.
    const TEST_ACCESS: &str = "D:P(D;;0x1f019f;;;NU)(A;;0x1f019f;;;OW)";

    fn unique_name() -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        format!("Soltex.CoolingHelper.Test.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
    }

    struct Rig {
        name: String,
        controller: Arc<BoardController>,
        saved: Arc<Mutex<Vec<BoardConfig>>>,
        server: Option<BoardPipeServer>,
        stop: Event,
    }

    fn rig() -> Rig {
        let (board, _) = FakeBoard::new();
        let controller = Arc::new(BoardController::new(Box::new(board), "2.0.0", Arc::new(ManualClock::default())));
        controller.step();
        let saved = Arc::new(Mutex::new(Vec::new()));
        let save: Save = {
            let saved = saved.clone();
            Arc::new(move |config: &BoardConfig| lock(&saved).push(config.clone()))
        };
        let name = unique_name();
        let server = BoardPipeServer::start_as(&name, TEST_ACCESS, &controller, &save).unwrap();
        Rig { name, controller, saved, server: Some(server), stop: Event::new().unwrap() }
    }

    #[test]
    fn reads_and_configures() {
        let rig = rig();
        let mut client = BoardPipeClient::new(&rig.name, || true);
        for _ in 0..10 {
            let reading = client.read(&rig.stop).unwrap();
            assert_eq!((reading.sample.board.as_str(), reading.helper_version.as_str()), ("Test board", "2.0.0"));
            assert_eq!(client.state(), HelperState::Running);
        }
        let config =
            BoardConfig { enabled: true, curve: FanCurve::new(&[(20, 5), (90, 5)]), headers: vec!["cpu".into()], include_silent: false };
        assert!(client.configure(&config, &rig.stop));
        let saved = lock(&rig.saved);
        assert_eq!(saved.len(), 1);
        assert!(saved[0].curve.points.iter().all(|p| p.duty >= 25), "The saved config wasn't made safe.");
        assert_eq!(saved[0].headers, ["cpu"]);
        assert!(rig.controller.config().enabled);
    }

    #[test]
    fn several_clients_at_once_all_get_an_answer() {
        let rig = rig();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let mut client = BoardPipeClient::new(&rig.name, || true);
                    assert!((0..5).all(|_| client.read(&rig.stop).is_some()));
                });
            }
        });
    }

    #[test]
    fn anything_else_is_refused() {
        let rig = rig();
        let ask = |text: Option<&str>| handle(text, &rig.controller, &|_| panic!("A bad request was saved."));
        for (text, error) in [
            (None, "Empty request."),
            (Some("not json"), "Unreadable request."),
            (Some("[1]"), "Unreadable request."),
            (Some(r#"{"Op":"delete"}"#), "Unknown request."),
            (Some(r#"{"Op":"configure"}"#), "Unknown request."),
            (Some(r#"{"Op":null}"#), "Unreadable request."),
        ] {
            let response = ask(text);
            assert_eq!((response.ok, response.error.as_deref()), (false, Some(error)), "{text:?}");
        }
        assert!(ask(Some(r#"{"Op":"read","Config":null}"#)).ok);
    }

    #[test]
    fn a_line_has_a_longest_length() {
        let mut sent = 0;
        let long = line(|buffer| {
            sent += buffer.len();
            Ok(buffer.len())
        });
        assert_eq!(long.unwrap_err().to_string(), "The message is too long.");
        assert!(sent <= MAXIMUM_MESSAGE + 8192);
        let mut parts = [b"{\"Op\":".as_slice(), b"\"read\"}\nleft over"].into_iter();
        let joined = line(|buffer| {
            let part = parts.next().unwrap_or_default();
            buffer[..part.len()].copy_from_slice(part);
            Ok(part.len())
        });
        assert_eq!(joined.unwrap().as_deref(), Some(r#"{"Op":"read"}"#));
        assert_eq!(line(|_| Ok(0)).unwrap(), None);
    }

    #[test]
    fn a_missing_helper_is_told_apart_from_a_stopped_one_at_once() {
        let stop = Event::new().unwrap();
        let start = Instant::now();
        let name = unique_name();
        let mut missing = BoardPipeClient::new(&name, || false);
        assert!(missing.read(&stop).is_none());
        assert_eq!(missing.state(), HelperState::NotInstalled);
        let mut stopped = BoardPipeClient::new(&name, || true);
        assert!(!stopped.configure(&BoardConfig::default(), &stop));
        assert_eq!(stopped.state(), HelperState::NotAnswering);
        assert!(start.elapsed() < Duration::from_secs(2), "Waited for a pipe that isn't there.");
    }

    #[test]
    fn the_pipe_belongs_to_one_server_and_closes_with_it() {
        let mut rig = rig();
        let save: Save = Arc::new(|_| {});
        assert!(BoardPipeServer::start_as(&rig.name, TEST_ACCESS, &rig.controller, &save).is_err(), "The name was shared.");
        // A client that connects and says nothing doesn't hold the server up.
        let silent = connect(&format!(r"\\.\pipe\{}", rig.name)).unwrap();
        let start = Instant::now();
        rig.server = None;
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(silent);
        assert!(BoardPipeClient::new(&rig.name, || true).read(&rig.stop).is_none());
    }

    #[test]
    fn the_helpers_access_list_is_valid() {
        assert!(create(&unique_name(), HELPER_ACCESS, true).is_ok());
    }

    /// The exact bytes 1.x sends and expects.
    #[test]
    fn messages_keep_their_shape() {
        let read = serde_json::to_string(&Request { op: "read".into(), config: None }).unwrap();
        assert_eq!(read, r#"{"Op":"read","Config":null}"#);
        let config = BoardConfig { enabled: true, curve: FanCurve::new(&[(20, 25)]), headers: vec![], include_silent: true };
        assert_eq!(
            serde_json::to_string(&Request { op: "configure".into(), config: Some(config) }).unwrap(),
            r#"{"Op":"configure","Config":{"Enabled":true,"Curve":{"Points":[{"Temperature":20,"Duty":25}]},"Headers":[],"IncludeSilent":true}}"#
        );
        let reply = r#"{"Ok":true,"Reading":{"Sample":{"Board":"B","Chip":null,"CpuTemperature":41,"Headers":[{"Id":"a","Name":"CPU Fan","Rpm":900,"Duty":null,"Controllable":true,"IsPump":false,"Managed":false}]},"Following":true,"FullSpeed":false,"HelperVersion":"1.5.2","Problems":[]},"Error":null}"#;
        let response: Response = serde_json::from_str(reply).unwrap();
        let sample = &response.reading.as_ref().unwrap().sample;
        assert_eq!((sample.cpu_temperature, sample.headers[0].rpm), (Some(41.0), 900));
        assert_eq!(serde_json::to_string(&response).unwrap(), reply.replace(":41,", ":41.0,"));
    }
}
