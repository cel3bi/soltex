//! HTTPS and WebSockets through Windows' own WinHTTP: its certificates, its proxy settings, nothing of our own to keep up to date.
//! Everything here waits for an answer, so call it from a worker thread.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::Read;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Threading::WaitForMultipleObjects;
use windows::core::PCWSTR;

use soltex_win::wide;

use crate::win::{Event, guarded};

/// Why there's no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// It isn't an address this can go to.
    Address,
    TimedOut,
    /// Asked to stop waiting.
    Stopped,
    /// WinHTTP's error: no connection, a bad certificate and so on.
    Error(u32),
    /// The other side said something that makes no sense.
    Nonsense,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Address => f.write_str("not an address"),
            Self::TimedOut => f.write_str("timed out"),
            Self::Stopped => f.write_str("stopped"),
            Self::Error(12_007) => f.write_str("no such place"),
            Self::Error(12_029 | 12_030) => f.write_str("no connection"),
            Self::Error(12_175) => f.write_str("no secure connection"),
            Self::Error(code) => write!(f, "error {code}"),
            Self::Nonsense => f.write_str("made no sense"),
        }
    }
}

type Result<T> = std::result::Result<T, Failure>;

/// A web address, in pieces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    pub(crate) secure: bool,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// With whatever comes after a `?`.
    pub(crate) path: String,
}

impl Address {
    /// `None` if it isn't http, https, ws or wss.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (scheme, rest) = text.split_once("://")?;
        let secure = match scheme.to_ascii_lowercase().as_str() {
            "https" | "wss" => true,
            "http" | "ws" => false,
            _ => return None,
        };
        let rest = rest.split('#').next().unwrap_or_default();
        let end = rest.find(['/', '?', '\\']).unwrap_or(rest.len());
        let (host, path) = rest.split_at(end);
        // A name and password in an address would go to whoever is after the @.
        if host.contains('@') || text.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return None;
        }
        let (host, port) = match host.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, port.parse().ok()?),
            _ => (host, if secure { 443 } else { 80 }),
        };
        let path = if path.starts_with('?') { format!("/{path}") } else { path.replace('\\', "/") };
        let path = if path.is_empty() { "/".into() } else { path };
        (!host.is_empty()).then(|| Self { secure, host: host.to_ascii_lowercase(), port, path })
    }

    fn is_here(&self) -> bool {
        matches!(self.host.as_str(), "localhost" | "127.0.0.1" | "[::1]")
    }
}

pub(crate) struct Request<'a> {
    pub(crate) method: &'a str,
    pub(crate) address: &'a Address,
    pub(crate) headers: Vec<(&'a str, String)>,
    pub(crate) agent: Option<&'a str>,
    pub(crate) body: Body,
    /// Goes where the answer says to go instead. Never with a token in the headers: that isn't for another address.
    pub(crate) follow: bool,
}

pub(crate) enum Body {
    Nothing,
    Bytes(Vec<u8>),
    /// A file as it is, with something around it.
    File {
        before: Vec<u8>,
        file: File,
        size: u64,
        after: Vec<u8>,
    },
}

#[derive(Debug)]
pub(crate) struct Response {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

impl Response {
    pub(crate) fn is_fine(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub(crate) fn json(&self) -> Result<serde_json::Value> {
        serde_json::from_slice(&self.body).map_err(|_| Failure::Nonsense)
    }
}

/// An answer longer than this isn't one we asked for.
const LONGEST: usize = 8 * 1024 * 1024;
const PIECE: usize = 64 * 1024;

/// Sends it and waits for the whole answer, within the limit.
pub(crate) fn send(request: Request<'_>, limit: Duration, stop: Option<&Event>) -> Result<Response> {
    let until = Instant::now() + limit;
    let mut call = Call::open(&request, false)?;
    call.start(request.body, until, stop)?;
    let status = call.status()?;
    let mut body = Vec::new();
    loop {
        let piece = call.read(until, stop)?;
        if piece.is_empty() {
            return Ok(Response { status, body });
        }
        body.extend_from_slice(&piece);
        if body.len() > LONGEST {
            return Err(Failure::Nonsense);
        }
    }
}

// ---- WinHTTP ----

struct Net(*mut c_void);

// A WinHTTP handle belongs to no thread.
unsafe impl Send for Net {}

impl Net {
    fn new(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() { Err(last()) } else { Ok(Self(handle)) }
    }

    fn option(&self, option: u32, value: &[u8]) -> Result<()> {
        unsafe { WinHttpSetOption(Some(self.0), option, Some(value)) }.map_err(from_windows)
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn last() -> Failure {
    from_windows(windows::core::Error::from_thread())
}

fn from_windows(error: windows::core::Error) -> Failure {
    Failure::Error(error.code().0 as u32 & 0xFFFF)
}

/// What WinHTTP tells us about one handle, and the memory it works in. It's kept until WinHTTP says it's done with the handle, so
/// giving up on a call can't leave WinHTTP writing into memory that's gone.
struct Link {
    socket: bool,
    news: Event,
    state: Mutex<State>,
    reading: UnsafeCell<Vec<u8>>,
    writing: UnsafeCell<Vec<u8>>,
}

// The buffers are only touched by us while no call that uses them is under way.
unsafe impl Send for Link {}
unsafe impl Sync for Link {}

#[derive(Default)]
struct State {
    /// The request went out, or its answer began.
    step: Option<std::result::Result<(), u32>>,
    read: Option<std::result::Result<(usize, WINHTTP_WEB_SOCKET_BUFFER_TYPE), u32>>,
    write: Option<std::result::Result<(), u32>>,
}

impl Link {
    fn new(socket: bool) -> Result<Arc<Self>> {
        let news = Event::new().map_err(from_windows)?;
        Ok(Arc::new(Self { socket, news, state: Mutex::default(), reading: vec![0; PIECE].into(), writing: Vec::new().into() }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<T>(&self, until: Instant, stop: Option<&Event>, mut take: impl FnMut(&mut State) -> Option<T>) -> Result<T> {
        loop {
            if let Some(found) = take(&mut self.state()) {
                return Ok(found);
            }
            let left = until.saturating_duration_since(Instant::now()).as_millis().min(60_000) as u32;
            if left == 0 {
                return Err(Failure::TimedOut);
            }
            let mut handles = vec![self.news.handle().raw()];
            handles.extend(stop.map(|stop| stop.handle().raw()));
            match unsafe { WaitForMultipleObjects(&handles, false, left) } {
                WAIT_OBJECT_0 | WAIT_TIMEOUT => {}
                _ => return Err(Failure::Stopped),
            }
        }
    }
}

unsafe extern "system" fn told(_: *mut c_void, context: usize, status: u32, info: *mut c_void, length: u32) {
    if context == 0 {
        return;
    }
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        // The last there is about this handle.
        drop(unsafe { Arc::from_raw(context as *const Link) });
        return;
    }
    guarded((), || {
        let link = unsafe { &*(context as *const Link) };
        let mut state = link.state();
        match status {
            WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => state.step = Some(Ok(())),
            WINHTTP_CALLBACK_STATUS_READ_COMPLETE if link.socket => {
                let read = unsafe { &*info.cast::<WINHTTP_WEB_SOCKET_STATUS>() };
                state.read = Some(Ok((read.dwBytesTransferred as usize, read.eBufferType)));
            }
            WINHTTP_CALLBACK_STATUS_READ_COMPLETE => state.read = Some(Ok((length as usize, WINHTTP_WEB_SOCKET_BUFFER_TYPE::default()))),
            WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE | WINHTTP_CALLBACK_STATUS_SHUTDOWN_COMPLETE => state.write = Some(Ok(())),
            WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
                // For a socket there's more after this, which isn't needed: whatever failed, the connection is over.
                let code = unsafe { &*info.cast::<WINHTTP_ASYNC_RESULT>() }.dwError;
                state.step = Some(Err(code));
                state.read = Some(Err(code));
                state.write = Some(Err(code));
            }
            _ => return,
        }
        drop(state);
        link.news.set();
    });
}

/// One request. The handles close in this order.
struct Call {
    request: Net,
    link: Arc<Link>,
    _connection: Net,
    _session: Net,
}

impl Call {
    fn open(request: &Request<'_>, socket: bool) -> Result<Self> {
        let address = request.address;
        let agent = request.agent.map(wide);
        let agent = agent.as_ref().map_or(PCWSTR::null(), |agent| PCWSTR(agent.as_ptr()));
        // Finding a proxy can take seconds, and there's none on the way to this PC.
        let proxy = if address.is_here() { WINHTTP_ACCESS_TYPE_NO_PROXY } else { WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY };
        let (host, path, method) = (wide(&address.host), wide(&address.path), wide(request.method));
        unsafe {
            let session = Net::new(WinHttpOpen(agent, proxy, PCWSTR::null(), PCWSTR::null(), WINHTTP_FLAG_ASYNC))?;
            WinHttpSetStatusCallback(session.0, Some(told), WINHTTP_CALLBACK_FLAG_ALL_NOTIFICATIONS, 0);
            let connection = Net::new(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), address.port, 0))?;
            let flags = if address.secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
            let opened = WinHttpOpenRequest(
                connection.0,
                PCWSTR(method.as_ptr()),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            );
            let opened = Net::new(opened)?;
            let link = Link::new(false)?;
            let context = Arc::into_raw(link.clone()) as usize;
            if let Err(failure) = opened.option(WINHTTP_OPTION_CONTEXT_VALUE, &context.to_ne_bytes()) {
                drop(Arc::from_raw(context as *const Link));
                return Err(failure);
            }
            let policy =
                if request.follow { WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP } else { WINHTTP_OPTION_REDIRECT_POLICY_NEVER };
            opened.option(WINHTTP_OPTION_REDIRECT_POLICY, &policy.to_ne_bytes())?;
            if socket {
                WinHttpSetOption(Some(opened.0), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None).map_err(from_windows)?;
            }
            for (name, value) in &request.headers {
                let line: Vec<u16> = format!("{name}: {value}").encode_utf16().collect();
                WinHttpAddRequestHeaders(opened.0, &line, WINHTTP_ADDREQ_FLAG_ADD).map_err(from_windows)?;
            }
            Ok(Self { request: opened, link, _connection: connection, _session: session })
        }
    }

    /// Sends the request, and waits until its answer begins.
    fn start(&mut self, body: Body, until: Instant, stop: Option<&Event>) -> Result<()> {
        let length = match &body {
            Body::Nothing => 0,
            Body::Bytes(bytes) => bytes.len() as u64,
            Body::File { before, size, after, .. } => before.len() as u64 + size + after.len() as u64,
        };
        let length = u32::try_from(length).map_err(|_| Failure::Nonsense)?;
        let context = Arc::as_ptr(&self.link) as usize;
        unsafe { WinHttpSendRequest(self.request.0, None, None, 0, length, context) }.map_err(from_windows)?;
        self.step(until, stop)?;
        match body {
            Body::Nothing => {}
            Body::Bytes(bytes) => self.write_all(&bytes, until, stop)?,
            Body::File { before, mut file, size, after } => {
                self.write_all(&before, until, stop)?;
                // Exactly as much as was promised, even if the file is still growing.
                let mut left = size;
                let mut piece = vec![0; PIECE];
                while left > 0 {
                    let part = &mut piece[..left.min(PIECE as u64) as usize];
                    file.read_exact(part).map_err(|_| Failure::Nonsense)?;
                    self.write_all(part, until, stop)?;
                    left -= part.len() as u64;
                }
                self.write_all(&after, until, stop)?;
            }
        }
        unsafe { WinHttpReceiveResponse(self.request.0, std::ptr::null_mut()) }.map_err(from_windows)?;
        self.step(until, stop)
    }

    fn step(&self, until: Instant, stop: Option<&Event>) -> Result<()> {
        self.link.wait(until, stop, |state| state.step.take())?.map_err(Failure::Error)
    }

    fn write_all(&mut self, bytes: &[u8], until: Instant, stop: Option<&Event>) -> Result<()> {
        for piece in bytes.chunks(PIECE) {
            // Nothing is being written: the last piece was waited for, and if that failed, so did the call.
            let writing = unsafe { &mut *self.link.writing.get() };
            writing.clear();
            writing.extend_from_slice(piece);
            unsafe { WinHttpWriteData(self.request.0, Some(writing.as_ptr().cast()), writing.len() as u32, std::ptr::null_mut()) }
                .map_err(from_windows)?;
            self.link.wait(until, stop, |state| state.write.take())?.map_err(Failure::Error)?;
        }
        Ok(())
    }

    fn status(&self) -> Result<u16> {
        let (mut status, mut size) = (0u32, 4u32);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        unsafe {
            WinHttpQueryHeaders(self.request.0, what, PCWSTR::null(), Some((&raw mut status).cast()), &mut size, std::ptr::null_mut())
        }
        .map_err(from_windows)?;
        Ok(status as u16)
    }

    /// The next piece of the answer. Empty at its end.
    fn read(&mut self, until: Instant, stop: Option<&Event>) -> Result<Vec<u8>> {
        let reading = unsafe { &mut *self.link.reading.get() };
        unsafe { WinHttpReadData(self.request.0, reading.as_mut_ptr().cast(), reading.len() as u32, std::ptr::null_mut()) }
            .map_err(from_windows)?;
        let (count, _) = self.link.wait(until, stop, |state| state.read.take())?.map_err(Failure::Error)?;
        Ok(reading[..count].to_vec())
    }
}

// ---- WebSockets ----

pub(crate) struct Socket {
    socket: Net,
    link: Arc<Link>,
    reading: bool,
    message: Vec<u8>,
    _call: Call,
}

pub(crate) enum Incoming {
    Message(Vec<u8>),
    /// The other side hung up, saying why.
    Closed(u16),
    /// Nothing, for as long as was asked.
    Quiet,
}

impl Socket {
    pub(crate) fn connect(address: &Address, agent: Option<&str>, limit: Duration, stop: Option<&Event>) -> Result<Self> {
        let until = Instant::now() + limit;
        let request = Request { method: "GET", address, headers: Vec::new(), agent, body: Body::Nothing, follow: false };
        let mut call = Call::open(&request, true)?;
        call.start(Body::Nothing, until, stop)?;
        if call.status()? != 101 {
            return Err(Failure::Nonsense);
        }
        let link = Link::new(true)?;
        let context = Arc::into_raw(link.clone()) as usize;
        let socket = Net::new(unsafe { WinHttpWebSocketCompleteUpgrade(call.request.0, Some(context)) }).inspect_err(|_| {
            drop(unsafe { Arc::from_raw(context as *const Link) });
        })?;
        Ok(Self { socket, link, reading: false, message: Vec::new(), _call: call })
    }

    pub(crate) fn send(&mut self, text: &str, limit: Duration, stop: Option<&Event>) -> Result<()> {
        let writing = unsafe { &mut *self.link.writing.get() };
        writing.clear();
        writing.extend_from_slice(text.as_bytes());
        check(unsafe { WinHttpWebSocketSend(self.socket.0, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE, Some(writing)) })?;
        self.link.wait(Instant::now() + limit, stop, |state| state.write.take())?.map_err(Failure::Error)
    }

    pub(crate) fn receive(&mut self, until: Instant, stop: Option<&Event>) -> Result<Incoming> {
        loop {
            if !self.reading {
                let reading = unsafe { &mut *self.link.reading.get() };
                let (mut count, mut kind) = (0, WINHTTP_WEB_SOCKET_BUFFER_TYPE::default());
                check(unsafe {
                    WinHttpWebSocketReceive(self.socket.0, reading.as_mut_ptr().cast(), reading.len() as u32, &mut count, &mut kind)
                })?;
                self.reading = true;
            }
            let (count, kind) = match self.link.wait(until, stop, |state| state.read.take()) {
                Err(Failure::TimedOut) => return Ok(Incoming::Quiet),
                other => other?.map_err(Failure::Error)?,
            };
            self.reading = false;
            if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                let (mut why, mut length) = (0, 0);
                unsafe { WinHttpWebSocketQueryCloseStatus(self.socket.0, &mut why, None, 0, &mut length) };
                return Ok(Incoming::Closed(why));
            }
            self.message.extend_from_slice(unsafe { &(&(*self.link.reading.get()))[..count] });
            if self.message.len() > LONGEST {
                return Err(Failure::Nonsense);
            }
            if matches!(kind, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE | WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE) {
                return Ok(Incoming::Message(std::mem::take(&mut self.message)));
            }
        }
    }

    /// Says goodbye, and waits a moment for it to go out.
    pub(crate) fn close(self) {
        const NORMAL: u16 = 1000;
        if unsafe { WinHttpWebSocketShutdown(self.socket.0, NORMAL, None, 0) } == 0 {
            let _ = self.link.wait(Instant::now() + Duration::from_secs(2), None, |state| state.write.take());
        }
    }
}

fn check(code: u32) -> Result<()> {
    if code == 0 { Ok(()) } else { Err(Failure::Error(code)) }
}

/// A web server on this PC for tests: one that says what it was asked, and can hold a WebSocket open.
#[cfg(test)]
pub(crate) mod server {
    use crate::crypto;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Debug)]
    pub(crate) struct Asked {
        pub(crate) method: String,
        pub(crate) path: String,
        pub(crate) headers: HashMap<String, String>,
        pub(crate) body: Vec<u8>,
    }

    impl Asked {
        pub(crate) fn header(&self, name: &str) -> &str {
            self.headers.get(name).map_or("", String::as_str)
        }
    }

    type Answer = dyn Fn(&Asked) -> (u16, String) + Send + Sync;

    pub(crate) struct Server {
        pub(crate) port: u16,
        pub(crate) asked: Receiver<Asked>,
        /// What came through the WebSocket.
        pub(crate) said: Receiver<Vec<u8>>,
        socket: Arc<Mutex<Option<TcpStream>>>,
    }

    impl Server {
        pub(crate) fn start(answer: impl Fn(&Asked) -> (u16, String) + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let ((tell, asked), (say, said)) = (channel(), channel());
            let socket = Arc::new(Mutex::new(None));
            let (answer, theirs): (Arc<Answer>, _) = (Arc::new(answer), socket.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (tell, say, answer, socket) = (tell.clone(), say.clone(), answer.clone(), theirs.clone());
                    std::thread::spawn(move || serve(stream, &tell, &say, &*answer, &socket));
                }
            });
            Self { port, asked, said, socket }
        }

        pub(crate) fn next(&self) -> Asked {
            self.asked.recv_timeout(Duration::from_secs(15)).expect("nothing was asked")
        }

        /// Is there a WebSocket nobody has hung up?
        pub(crate) fn is_connected(&self) -> bool {
            self.socket.lock().unwrap().is_some()
        }

        /// Through the WebSocket.
        pub(crate) fn say(&self, text: &str) {
            self.frame(0x81, text.as_bytes());
        }

        /// Hangs up, saying why.
        pub(crate) fn hang_up(&self, why: u16) {
            self.frame(0x88, &why.to_be_bytes());
            *self.socket.lock().unwrap() = None;
        }

        fn frame(&self, kind: u8, bytes: &[u8]) {
            let mut frame = vec![kind];
            match bytes.len() {
                short @ 0..126 => frame.push(short as u8),
                long => {
                    frame.push(126);
                    frame.extend_from_slice(&(long as u16).to_be_bytes());
                }
            }
            frame.extend_from_slice(bytes);
            self.socket.lock().unwrap().as_mut().expect("nobody is connected").write_all(&frame).unwrap();
        }
    }

    fn serve(stream: TcpStream, tell: &Sender<Asked>, say: &Sender<Vec<u8>>, answer: &Answer, socket: &Mutex<Option<TcpStream>>) {
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let mut parts = line.split_whitespace().map(str::to_owned);
            let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
            let mut headers = HashMap::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let Some((name, value)) = line.trim_end().split_once(": ") else { break };
                headers.insert(name.to_ascii_lowercase(), value.to_owned());
            }
            if let Some(key) = headers.get("sec-websocket-key") {
                let accept = crypto::to_base64(&crypto::sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
                let head = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                // Whoever waits for the first message finds the socket there.
                let mut theirs = socket.lock().unwrap();
                writer.write_all(head.as_bytes()).unwrap();
                *theirs = Some(writer);
                drop(theirs);
                while let Some(message) = frame(&mut reader) {
                    let _ = say.send(message);
                }
                return;
            }
            let length = headers.get("content-length").and_then(|length| length.parse().ok()).unwrap_or(0);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let asked = Asked { method, path, headers, body };
            let (status, text) = answer(&asked);
            let _ = tell.send(asked);
            let length = if status == 204 { String::new() } else { format!("Content-Length: {}\r\n", text.len()) };
            if write!(writer, "HTTP/1.1 {status} X\r\n{length}\r\n{text}").is_err() {
                return;
            }
        }
    }

    /// One text message from the client, or `None` when it hangs up.
    fn frame(reader: &mut impl Read) -> Option<Vec<u8>> {
        let mut head = [0; 2];
        reader.read_exact(&mut head).ok()?;
        let length = match head[1] & 0x7F {
            126 => {
                let mut long = [0; 2];
                reader.read_exact(&mut long).ok()?;
                usize::from(u16::from_be_bytes(long))
            }
            short => usize::from(short),
        };
        let mut mask = [0; 4];
        reader.read_exact(&mut mask).ok()?;
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).ok()?;
        bytes.iter_mut().enumerate().for_each(|(index, byte)| *byte ^= mask[index % 4]);
        (head[0] & 0x0F == 1).then_some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::server::Server;
    use super::*;

    const LIMIT: Duration = Duration::from_secs(15);

    fn here(server: &Server, path: &str) -> Address {
        Address::parse(&format!("http://localhost:{}{path}", server.port)).unwrap()
    }

    #[test]
    fn addresses() {
        let parse = |text| Address::parse(text).map(|a| (a.secure, a.host, a.port, a.path));
        assert_eq!(parse("https://Example.com/a?b=c#d"), Some((true, "example.com".into(), 443, "/a?b=c".into())));
        assert_eq!(parse("wss://gateway.example?v=10"), Some((true, "gateway.example".into(), 443, "/?v=10".into())));
        assert_eq!(parse(" http://localhost:81 "), Some((false, "localhost".into(), 81, "/".into())));
        for bad in ["", "example.com", "ftp://example.com/", "https://", "https://a@b/", "https://a b/", "https://a:x/"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn asks_and_gets_the_answer() {
        let server = Server::start(|asked| (if asked.path == "/no" { 404 } else { 200 }, "x".repeat(200_000)));
        let address = here(&server, "/a?b=1");
        let body = "ö".repeat(70_000).into_bytes();
        let request = Request {
            method: "POST",
            address: &address,
            headers: vec![("Title", "Hi".into())],
            agent: Some("Test"),
            body: Body::Bytes(body.clone()),
            follow: false,
        };
        let response = send(request, LIMIT, None).unwrap();
        assert!(response.is_fine() && response.body.len() == 200_000);
        let asked = server.next();
        assert_eq!(
            (asked.method.as_str(), asked.path.as_str(), asked.header("title"), asked.header("user-agent")),
            ("POST", "/a?b=1", "Hi", "Test")
        );
        assert_eq!(asked.body, body);

        let address = here(&server, "/no");
        let request = Request { method: "GET", address: &address, headers: vec![], agent: None, body: Body::Nothing, follow: false };
        assert_eq!(send(request, LIMIT, None).unwrap().status, 404);
        assert_eq!(server.next().header("user-agent"), "");
    }

    #[test]
    fn sends_a_file_with_something_around_it() {
        let server = Server::start(|_| (200, String::new()));
        let path = std::env::temp_dir().join(format!("vigil-http-{}", std::process::id()));
        std::fs::write(&path, vec![7; 150_000]).unwrap();
        let address = here(&server, "/");
        let body = Body::File { before: b"<".to_vec(), file: File::open(&path).unwrap(), size: 140_000, after: b">".to_vec() };
        send(Request { method: "PUT", address: &address, headers: vec![], agent: None, body, follow: false }, LIMIT, None).unwrap();
        let asked = server.next();
        assert_eq!((asked.body.len(), asked.body[0], asked.body[140_001]), (140_002, b'<', b'>'));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn gives_up_when_told_or_when_it_takes_too_long() {
        // Something that takes the connection and never says a word.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = Address::parse(&format!("http://localhost:{}/", silent.local_addr().unwrap().port())).unwrap();
        let request = || Request { method: "GET", address: &address, headers: vec![], agent: None, body: Body::Nothing, follow: false };
        assert_eq!(send(request(), Duration::from_millis(300), None).unwrap_err(), Failure::TimedOut);
        let stop = Event::new().unwrap();
        stop.set();
        assert_eq!(send(request(), LIMIT, Some(&stop)).unwrap_err(), Failure::Stopped);
        drop(silent);
        assert!(matches!(send(request(), LIMIT, None).unwrap_err(), Failure::Error(_)));
    }

    #[test]
    fn talks_both_ways_over_a_socket() {
        let server = Server::start(|_| (404, String::new()));
        let mut socket = Socket::connect(&here(&server, "/gateway"), None, LIMIT, None).unwrap();
        assert!(matches!(socket.receive(Instant::now() + Duration::from_millis(50), None), Ok(Incoming::Quiet)));
        socket.send("hello", LIMIT, None).unwrap(); // while still listening
        assert_eq!(server.said.recv_timeout(LIMIT).unwrap(), b"hello");
        server.say(&"y".repeat(1000));
        let Ok(Incoming::Message(message)) = socket.receive(Instant::now() + LIMIT, None) else { panic!("no message") };
        assert_eq!(message.len(), 1000);
        server.hang_up(4004);
        assert!(matches!(socket.receive(Instant::now() + LIMIT, None), Ok(Incoming::Closed(4004))));
        socket.close();
    }
}
