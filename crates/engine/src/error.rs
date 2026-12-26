use crate::json::numbered;
use std::fmt;

numbered! {
    /// What kind of problem it is. The text says the rest.
    pub enum ErrorKind {
        /// A value or choice that cannot be used.
        Invalid = 0,
        /// The request does not fit what is running now.
        Busy = 1,
        /// A device, or Windows audio itself, refused.
        Device = 2,
        /// A device in use was unplugged, or its sound format was changed. It can be opened again if it is still there.
        DeviceChanged = 3,
        /// A file could not be read or written.
        File = 4,
        /// The audio engine's process could not be reached.
        Connection = 5,
        /// The request took too long.
        Timeout = 6,
    }
}

/// A problem in one plain sentence, ready to show.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message)
    }

    pub(crate) fn busy(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Busy, message)
    }

    pub(crate) fn device(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Device, message)
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}
