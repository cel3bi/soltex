//! Finds the places on this PC worth copying recordings to: the folders Google Drive, OneDrive and Dropbox upload by themselves,
//! and other drives. Vigil only ever copies files; uploading is up to those programs, so there's nothing to sign in to here.

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode, THREAD_ERROR_MODE};
use windows::core::PCWSTR;

use soltex_win::{from_wide, wide};

/// Somewhere recordings could be copied to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavePlace {
    pub name: String,
    pub folder: PathBuf,
    /// A line to go with the name, or empty.
    pub about: &'static str,
}

/// Google Drive isn't on this PC, and this is where to get it.
pub const GOOGLE_DRIVE_DOWNLOAD: &str = "https://www.google.com/drive/download/";

const SUBFOLDER: &str = "Vigil recordings";
const UPLOADS: &str = "Uploads by itself. If the PC shuts down first, it finishes the next time it's on.";

const REMOVABLE: u32 = 2;
const FIXED: u32 = 3;
const NETWORK: u32 = 4;

/// Slow, as it asks every drive: call from a worker thread.
pub fn save_places() -> Vec<SavePlace> {
    let mut before = THREAD_ERROR_MODE(0);
    // An empty card reader is no reason for Windows to put up a message.
    let _ = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&mut before)) };
    let found = find();
    let _ = unsafe { SetThreadErrorMode(before, None) };
    found
}

fn find() -> Vec<SavePlace> {
    let mut found: Vec<SavePlace> = Vec::new();
    let mut add = |name: String, folder: &Path, about| {
        let into = folder.join(SUBFOLDER);
        let same = |place: &SavePlace| place.folder.as_os_str().eq_ignore_ascii_case(into.as_os_str());
        if folder.is_dir() && !found.iter().any(same) {
            found.push(SavePlace { name, folder: into, about });
        }
    };
    let mine = |root: &Path| root.join("My Drive");
    let drives = drives();
    for drive in &drives {
        // Google Drive for desktop shows up as a drive of its own.
        let has_mine = mine(&drive.root).is_dir();
        if has_mine || drive.label.to_ascii_lowercase().contains("google drive") {
            add("Google Drive".into(), &if has_mine { mine(&drive.root) } else { drive.root.clone() }, UPLOADS);
        }
    }
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(home) = set("USERPROFILE") {
        add("Google Drive".into(), &mine(&home.join("Google Drive")), UPLOADS);
        add("Google Drive".into(), &mine(&home), UPLOADS);
    }
    for folder in ["OneDrive", "OneDriveCommercial"].into_iter().filter_map(set) {
        add("OneDrive".into(), &folder, UPLOADS);
    }
    if let Some(home) = set("USERPROFILE") {
        add("Dropbox".into(), &home.join("Dropbox"), UPLOADS);
    }
    let windows = soltex_win::paths::windows();
    for drive in &drives {
        if !matches!(drive.kind, REMOVABLE | FIXED | NETWORK) || windows.starts_with(&drive.root) || mine(&drive.root).is_dir() {
            continue;
        }
        let letter = drive.letter;
        let name = if drive.label.is_empty() { format!("Drive {letter}:") } else { format!("{} ({letter}:)", drive.label) };
        add(name, &drive.root, if drive.kind == REMOVABLE { "Only while it's plugged in." } else { "" });
    }
    found
}

struct Drive {
    letter: char,
    root: PathBuf,
    label: String,
    kind: u32,
}

/// The ones that are ready.
fn drives() -> Vec<Drive> {
    let there = unsafe { GetLogicalDrives() };
    let ready = |letter: char| {
        let root = format!("{letter}:\\");
        let name = wide(&root);
        let mut label = [0; 256];
        unsafe { GetVolumeInformationW(PCWSTR(name.as_ptr()), Some(&mut label), None, None, None, None) }.ok()?;
        Some(Drive { letter, root: root.into(), label: from_wide(&label), kind: unsafe { GetDriveTypeW(PCWSTR(name.as_ptr())) } })
    };
    ('A'..='Z').enumerate().filter(|(bit, _)| there >> bit & 1 != 0).filter_map(|(_, letter)| ready(letter)).collect()
}

/// Can files be put in this folder? Makes it if need be. What's wrong, or `None`. Slow for a network drive.
pub fn save_problem(folder: &Path) -> Option<String> {
    let probe = folder.join(format!("vigil-{}-{}.tmp", std::process::id(), crate::clock::tick_ms()));
    let tried = fs::create_dir_all(folder).and_then(|()| fs::write(&probe, "")).and_then(|()| fs::remove_file(&probe));
    tried.err().map(|error| format!("Vigil can't save there. {}", windows::core::Error::from(error).message().trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn places_to_save_are_real_and_named_once() {
        let places = save_places();
        let mut folders: Vec<_> = places.iter().map(|place| place.folder.to_string_lossy().to_lowercase()).collect();
        folders.sort_unstable();
        folders.dedup();
        assert_eq!(folders.len(), places.len());
        assert!(places.iter().all(|place| place.folder.parent().unwrap().is_dir()));

        let home = Scratch::new();
        assert_eq!(save_problem(&home.folder().join("new folder")), None);
        assert!(home.folder().join("new folder").read_dir().unwrap().next().is_none());
        let file = home.folder().join("file.txt");
        fs::write(&file, "x").unwrap();
        let problem = save_problem(&file.join("in a file")).unwrap();
        assert!(problem.starts_with("Vigil can't save there. ") && !problem.contains("os error"), "{problem}");
    }
}
