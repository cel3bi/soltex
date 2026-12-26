//! The helper's log file, `helper.log` next to the staged DLL. Kept short; written only when something happens.

use std::fmt::Arguments;
use std::fs::OpenOptions;
use std::io::Write;

use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentThreadId;

use crate::config;

const MOST_BYTES: u64 = 256 * 1024;

/// `log!("...", ...)`: one line in the log, or nothing without one.
macro_rules! log {
    ($($text:tt)*) => { $crate::log::line(format_args!($($text)*)) };
}
pub(crate) use log;

pub fn line(text: Arguments) {
    let config = config::current();
    if config.log.as_os_str().is_empty() {
        return;
    }
    let now = unsafe { GetLocalTime() };
    let thread = unsafe { GetCurrentThreadId() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} [{thread}] {text}\r\n",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond, now.wMilliseconds
    );
    // A log that cannot be written is no reason to stop.
    let Ok(mut file) = OpenOptions::new().append(true).create(true).open(&config.log) else { return };
    if file.metadata().is_ok_and(|about| about.len() > MOST_BYTES) {
        // Appending does not allow shortening the file.
        let _ = OpenOptions::new().write(true).open(&config.log).and_then(|file| file.set_len(0));
    }
    let _ = file.write_all(line.as_bytes());
}
