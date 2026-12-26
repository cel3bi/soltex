//! The smallest HTTP client Sonar needs: this PC only, one request per connection, no redirects, no proxy, and firm
//! limits on time and size.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

/// For a whole request, from connecting to the last byte.
const LONGEST_WAIT: Duration = Duration::from_secs(4);
const LARGEST_ANSWER: usize = 2 * 1024 * 1024;
pub(super) const TOO_LARGE: &str = "Sonar's answer is too large.";
const LARGEST_HEAD: usize = 64 * 1024;
/// How often a waiting read looks whether Soltex is closing.
const LOOK_UP: Duration = Duration::from_millis(100);

pub(super) struct Http {
    port: u16,
    stop: Arc<AtomicBool>,
    longest_wait: Duration,
}

pub(super) struct Answer {
    pub status: u16,
    pub text: String,
}

fn no_answer() -> Error {
    Error::new("Sonar didn't answer.")
}

fn nonsense() -> Error {
    Error::new("Sonar's answer couldn't be understood.")
}

impl Http {
    pub fn new(port: u16, stop: Arc<AtomicBool>) -> Self {
        Self { port, stop, longest_wait: LONGEST_WAIT }
    }

    #[cfg(test)]
    pub fn waiting_at_most(self, longest_wait: Duration) -> Self {
        Self { longest_wait, ..self }
    }

    pub fn request(&self, method: &str, path: &str) -> Result<Answer> {
        if !path.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Error::new("That isn't a valid request to Sonar."));
        }
        let deadline = Instant::now() + self.longest_wait;
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port);
        let mut stream = TcpStream::connect_timeout(&address.into(), self.longest_wait).map_err(|_| no_answer())?;
        let _ = stream.set_nodelay(true);
        stream.set_write_timeout(Some(self.longest_wait)).map_err(|_| no_answer())?;
        let length = if method == "PUT" { "Content-Length: 0\r\n" } else { "" };
        let request = format!("{method} /{path} HTTP/1.1\r\nHost: {address}\r\n{length}Connection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).map_err(|_| no_answer())?;
        let mut incoming = Incoming { stream, stop: &self.stop, deadline, bytes: Vec::new(), used: 0 };
        let head = incoming.head()?;
        let body = match head.length {
            Length::Known(length) => incoming.exactly(length)?,
            Length::Chunked => incoming.chunks()?,
            Length::UntilClosed => incoming.rest()?,
        };
        Ok(Answer { status: head.status, text: String::from_utf8(body).map_err(|_| nonsense())? })
    }
}

enum Length {
    Known(usize),
    Chunked,
    UntilClosed,
}

struct Head {
    status: u16,
    length: Length,
}

struct Incoming<'a> {
    stream: TcpStream,
    stop: &'a AtomicBool,
    deadline: Instant,
    bytes: Vec<u8>,
    /// How much of `bytes` was already taken.
    used: usize,
}

impl Incoming<'_> {
    /// Waits for more bytes. `false` when the other side is done.
    fn more(&mut self) -> Result<bool> {
        let mut buffer = [0_u8; 16 * 1024];
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(Error::new("Audio is closing, so nothing was changed."));
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::new("Sonar took too long to answer."));
            }
            self.stream.set_read_timeout(Some(left.min(LOOK_UP))).map_err(|_| no_answer())?;
            match self.stream.read(&mut buffer) {
                Ok(0) => return Ok(false),
                Ok(count) => {
                    if self.bytes.len() + count > LARGEST_HEAD + LARGEST_ANSWER {
                        return Err(too_large());
                    }
                    self.bytes.extend_from_slice(&buffer[..count]);
                    return Ok(true);
                }
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(_) => return Err(no_answer()),
            }
        }
    }

    /// The next line without its end.
    fn line(&mut self, longest: usize) -> Result<String> {
        let mut searched = self.used;
        loop {
            if let Some(end) = self.bytes[searched..].iter().position(|byte| *byte == b'\n').map(|at| at + searched) {
                let line = String::from_utf8_lossy(&self.bytes[self.used..end]).trim_end_matches('\r').to_owned();
                self.used = end + 1;
                return Ok(line);
            }
            searched = self.bytes.len();
            if searched - self.used > longest || !self.more()? {
                return Err(nonsense());
            }
        }
    }

    fn head(&mut self) -> Result<Head> {
        let first = self.line(LARGEST_HEAD)?;
        let mut parts = first.split(' ');
        let version = parts.next().unwrap_or_default();
        let status = parts.next().and_then(|status| status.parse().ok()).filter(|status| (200..=599).contains(status));
        let status = status.filter(|_| version.starts_with("HTTP/1.")).ok_or_else(nonsense)?;
        let mut length = Length::UntilClosed;
        loop {
            let line = self.line(LARGEST_HEAD)?;
            if self.used > LARGEST_HEAD {
                return Err(nonsense());
            }
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').ok_or_else(nonsense)?;
            let value = value.trim();
            if name.eq_ignore_ascii_case("transfer-encoding") {
                if !value.eq_ignore_ascii_case("chunked") {
                    return Err(nonsense());
                }
                length = Length::Chunked;
            } else if name.eq_ignore_ascii_case("content-length") && !matches!(length, Length::Chunked) {
                length = Length::Known(value.parse().map_err(|_| nonsense())?);
            }
        }
        // These never have a body, whatever their head says.
        Ok(Head { status, length: if matches!(status, 204 | 304) { Length::Known(0) } else { length } })
    }

    fn exactly(&mut self, length: usize) -> Result<Vec<u8>> {
        if length > LARGEST_ANSWER {
            return Err(too_large());
        }
        while self.bytes.len() - self.used < length {
            if !self.more()? {
                return Err(nonsense());
            }
        }
        let taken = self.bytes[self.used..self.used + length].to_vec();
        self.used += length;
        Ok(taken)
    }

    fn chunks(&mut self) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        loop {
            let line = self.line(1024)?;
            let size = line.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(size, 16).map_err(|_| nonsense())?;
            if size == 0 {
                return Ok(body);
            }
            if size > LARGEST_ANSWER - body.len() {
                return Err(too_large());
            }
            body.extend(self.exactly(size)?);
            if !self.line(16)?.is_empty() {
                return Err(nonsense());
            }
        }
    }

    fn rest(&mut self) -> Result<Vec<u8>> {
        while self.more()? {
            if self.bytes.len() - self.used > LARGEST_ANSWER {
                return Err(too_large());
            }
        }
        Ok(self.bytes.split_off(self.used))
    }
}

fn too_large() -> Error {
    Error::new(TOO_LARGE)
}

/// A device id as one step of a path.
pub(super) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() * 2);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            escaped.push(byte.into());
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use super::*;

    /// A server that takes one request, answers with exactly these bytes and then closes or stays silent.
    fn server(answer: Vec<u8>, hold: Duration) -> (Http, Arc<AtomicBool>, JoinHandle<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                request.push(byte[0]);
            }
            // The other side may hang up early; that is one of the cases.
            let _ = stream.write_all(&answer);
            std::thread::sleep(hold);
            String::from_utf8(request).unwrap()
        });
        let stop = Arc::new(AtomicBool::new(false));
        (Http::new(port, stop.clone()), stop, thread)
    }

    fn get(answer: impl Into<Vec<u8>>) -> Result<Answer> {
        let (http, _, thread) = server(answer.into(), Duration::ZERO);
        let answer = http.request("GET", "AudioDevices");
        thread.join().unwrap();
        answer
    }

    #[test]
    fn answers_arrive_whole_in_every_usual_form() {
        for answer in [
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Type: text/plain\r\n\r\ntrue",
            "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\ntru\r\n1;x=y\r\ne\r\n0\r\n\r\n",
            "HTTP/1.1 200 OK\r\n\r\ntrue",
        ] {
            let answer = get(answer).unwrap();
            assert_eq!((answer.status, answer.text.as_str()), (200, "true"));
        }
        assert_eq!(get("HTTP/1.1 204 No Content\r\n\r\n").unwrap().status, 204);
    }

    #[test]
    fn a_redirect_is_not_followed() {
        let answer = get("HTTP/1.1 302 Found\r\nLocation: http://example.com/\r\nContent-Length: 0\r\n\r\n").unwrap();
        assert_eq!(answer.status, 302);
    }

    #[test]
    fn broken_and_oversized_answers_are_refused() {
        for answer in [
            "",
            "SSH-2.0-server\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort",
            "HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nFFFFFFFFFFFFFFFF\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n300000\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n",
        ] {
            assert!(get(answer).is_err(), "{answer:?}");
        }
        let mut endless = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        endless.resize(LARGEST_ANSWER + LARGEST_HEAD + 100_000, b' ');
        assert_eq!(get(endless).err(), Some(too_large()));
        let mut head = b"HTTP/1.1 200 OK\r\nX: ".to_vec();
        head.resize(LARGEST_HEAD * 3, b'x');
        assert!(get(head).is_err());
    }

    #[test]
    fn a_silent_server_is_given_up_on() {
        let (http, _, thread) = server(b"HTTP/1.1 200 OK\r\n".to_vec(), Duration::from_millis(600));
        let started = Instant::now();
        let error = http.waiting_at_most(Duration::from_millis(200)).request("GET", "AudioDevices").err().unwrap();
        assert_eq!(error.message(), "Sonar took too long to answer.");
        assert!(started.elapsed() < Duration::from_millis(550));
        thread.join().unwrap();
    }

    #[test]
    fn closing_soltex_ends_a_waiting_request() {
        let (http, stop, thread) = server(Vec::new(), Duration::from_millis(500));
        stop.store(true, Ordering::Relaxed);
        let started = Instant::now();
        assert!(http.request("GET", "AudioDevices").is_err());
        assert!(started.elapsed() < Duration::from_millis(450));
        thread.join().unwrap();
    }

    #[test]
    fn requests_are_plain_and_stay_on_this_pc() {
        let (http, _, thread) = server(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec(), Duration::ZERO);
        let port = http.port;
        http.request("PUT", &format!("ClassicRedirections/game/deviceId/{}", escape("{0.0.0}.{a b/é}"))).unwrap();
        assert_eq!(
            thread.join().unwrap(),
            format!(
                "PUT /ClassicRedirections/game/deviceId/%7B0.0.0%7D.%7Ba%20b%2F%C3%A9%7D HTTP/1.1\r\n\
                 Host: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        );
        let unused = Http::new(1, Arc::default());
        for path in ["a b", "a\r\nX: y", "é"] {
            assert!(unused.request("GET", path).is_err());
        }
    }
}
