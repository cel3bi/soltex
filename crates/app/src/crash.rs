//! A local report for failures nothing else caught. Nothing is sent anywhere.

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::System::SystemInformation::GetSystemTime;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MESSAGEBOX_STYLE, MessageBoxW};
use windows::core::PCWSTR;

use soltex_win::wide;

const MAXIMUM_REPORTS: usize = 20;

/// Writes a report for every panic from here on.
pub fn install(folder: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("background").to_owned();
        let what = info.payload_as_str().unwrap_or("(no message)");
        let place = info.location().map(ToString::to_string).unwrap_or_default();
        let trace = std::backtrace::Backtrace::force_capture();
        write(&folder, &name, &format!("{what}\nat {place}\n\n{trace}"));
    }));
}

fn write(folder: &Path, source: &str, text: &str) -> Option<PathBuf> {
    let now = unsafe { GetSystemTime() };
    let source: String = source.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(40).collect();
    let stamp = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond, now.wMilliseconds
    );
    let path = folder.join(format!("crash-{stamp}-{source}.txt"));
    let report = format!(
        "Soltex failure report (local only)\nTime (UTC): {stamp}\nSource: {source}\nVersion: {}\n\n{text}\n",
        env!("CARGO_PKG_VERSION")
    );
    fs::create_dir_all(folder).ok()?;
    fs::write(&path, report).ok()?;
    prune(folder);
    Some(path)
}

fn prune(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    let mut reports: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("crash-") && name.ends_with(".txt"))
        })
        .collect();
    reports.sort();
    for old in reports.iter().rev().skip(MAXIMUM_REPORTS) {
        let _ = fs::remove_file(old);
    }
}

/// A plain Windows message, for when there is no window to show it in.
pub fn message(text: &str, serious: bool) {
    let style = if serious { MB_OK | MB_ICONERROR } else { MB_OK | MESSAGEBOX_STYLE(0) };
    unsafe {
        MessageBoxW(None, PCWSTR(wide(text).as_ptr()), windows::core::w!("Soltex"), style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_reports_only() {
        let folder = std::env::temp_dir().join(format!("soltex-crash-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        for index in 0..25 {
            fs::write(folder.join(format!("crash-2020010{}-{index:02}.txt", index % 10)), "x").unwrap();
        }
        fs::write(folder.join("notes.txt"), "mine").unwrap();
        let path = write(&folder, "win dow/1", "boom").unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("boom"));
        assert!(path.to_string_lossy().ends_with("-window1.txt"));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), MAXIMUM_REPORTS + 1);
        fs::remove_dir_all(folder).unwrap();
    }
}
