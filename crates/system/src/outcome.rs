//! How things end: errors in plain sentences, a way to stop waiting, and what the person should be told.

use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Why something did not happen, in a sentence a person can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The [`Cancel`] was used.
    Stopped,
    Problem(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stopped => "Stopped waiting. A scan Windows already started may continue in Windows Security.",
            Self::Problem(problem) => problem,
        })
    }
}

impl std::error::Error for Error {}

impl Error {
    pub(crate) fn problem(text: impl Into<String>) -> Self {
        Self::Problem(text.into())
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::Interrupted { Self::Stopped } else { Self::Problem(sentence(&error)) }
    }
}

/// Stops waiting for something slow. Clones share the same switch.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    /// The error file work passes up when it was stopped.
    pub(crate) fn check(&self) -> io::Result<()> {
        if self.cancelled() { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Information,
    Caution,
    Critical,
}

/// Something that happened in the background and belongs in Recent events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub severity: Severity,
    pub area: &'static str,
    pub text: String,
}

/// Takes notices, on whichever thread they come up.
pub type Report = Arc<dyn Fn(Notice) + Send + Sync>;

pub(crate) fn invalid(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.into())
}

/// Windows itself stopped the file from being read, moved or run (`ERROR_VIRUS_INFECTED`, `ERROR_VIRUS_DELETED`).
pub(crate) fn is_infected(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(225 | 226))
}

/// Another program has the file open (sharing or lock violation).
pub(crate) fn is_in_use(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

pub(crate) fn sentence(error: &io::Error) -> String {
    let known = match error.raw_os_error() {
        Some(2 | 3) => "The file or folder isn't there any more.",
        Some(5) => "Windows denied access.",
        Some(32 | 33) => "Another program is using the file.",
        Some(39 | 112) => "The disk is full.",
        Some(80 | 183) => "There is already a file with that name.",
        Some(225 | 226) => "Microsoft Defender blocked the file because it contains a threat.",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    let text = error.to_string();
    let text = text.split(" (os error").next().unwrap_or_default().trim();
    if text.ends_with('.') { text.to_owned() } else { format!("{text}.") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_read_like_sentences() {
        for (code, text) in [(5, "Windows denied access."), (32, "Another program is using the file."), (112, "The disk is full.")] {
            assert_eq!(sentence(&io::Error::from_raw_os_error(code)), text);
        }
        // Whatever language Windows speaks, no code is shown.
        let other = sentence(&io::Error::from_raw_os_error(1450));
        assert!(!other.contains("1450") && other.ends_with('.'), "{other}");
        assert_eq!(sentence(&invalid("It is damaged.")), "It is damaged.");
        assert_eq!(Error::from(io::Error::from(io::ErrorKind::Interrupted)), Error::Stopped);
    }

    #[test]
    fn clones_of_a_cancel_share_the_switch() {
        let cancel = Cancel::new();
        let other = cancel.clone();
        assert!(cancel.check().is_ok());
        other.cancel();
        assert!(cancel.cancelled() && cancel.check().is_err());
    }
}
