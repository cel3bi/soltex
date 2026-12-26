//! The owner's own sounds and pictures. Copied into the data folder when they're picked, so moving or deleting the original
//! doesn't silence anything; the settings hold only file names.

use std::cmp::Ordering;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use windows::Win32::Globalization::{CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringEx, LINGUISTIC_IGNORECASE};
use windows::core::PCWSTR;

use crate::home::Home;

pub const SOUND_TYPES: &[&str] = &["mp3", "wav", "m4a", "wma", "aac", "flac"];
pub const PICTURE_TYPES: &[&str] = &["jpg", "jpeg", "png", "bmp", "gif", "mp4", "mov", "wmv", "m4v"];
const VIDEO_TYPES: &[&str] = &["mp4", "mov", "wmv", "m4v"];
const LIMIT: u64 = 200 << 20;

/// Just a file name, never a path: a settings file must not be able to name anything outside the folder.
pub(crate) fn is_plain_name(name: &str) -> bool {
    !name.trim_matches(['.', ' ']).trim().is_empty() && !name.contains(|letter: char| letter < ' ' || "\"<>|:*?\\/".contains(letter))
}

pub(crate) fn is_video(file: &Path) -> bool {
    has_type(file, VIDEO_TYPES)
}

fn has_type(file: &Path, types: &[&str]) -> bool {
    file.extension().and_then(|kind| kind.to_str()).is_some_and(|kind| types.iter().any(|known| known.eq_ignore_ascii_case(kind)))
}

fn existing(folder: &Path, name: Option<&str>) -> Option<PathBuf> {
    let path = folder.join(name.filter(|name| is_plain_name(name))?);
    path.is_file().then_some(path)
}

/// In the order people expect names in.
fn by_name(a: &str, b: &str) -> Ordering {
    let (x, y): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    match unsafe { CompareStringEx(PCWSTR::null(), LINGUISTIC_IGNORECASE, &x, &y, None, None, None) } {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_GREATER_THAN => Ordering::Greater,
        _ => a.cmp(b),
    }
}

impl Home {
    /// Where this sound is, or `None` if it's gone.
    pub fn sound(&self, name: Option<&str>) -> Option<PathBuf> {
        existing(&self.sounds(), name)
    }

    /// Where this picture or video is, or `None` if it's gone.
    pub fn picture(&self, name: Option<&str>) -> Option<PathBuf> {
        existing(&self.pictures(), name)
    }

    /// The sounds already there, for picking from.
    pub fn list_sounds(&self) -> Vec<String> {
        self.list(&self.sounds(), SOUND_TYPES)
    }

    pub fn list_pictures(&self) -> Vec<String> {
        self.list(&self.pictures(), PICTURE_TYPES)
    }

    /// Copies a sound in. Its name there, or what's wrong with it. Slow for a big one: call from a worker thread.
    pub fn add_sound(&self, file: &Path) -> Result<String, String> {
        self.add(file, &self.sounds(), SOUND_TYPES, "sound")
    }

    /// Copies a picture or video in, like [`Self::add_sound`].
    pub fn add_picture(&self, file: &Path) -> Result<String, String> {
        self.add(file, &self.pictures(), PICTURE_TYPES, "picture or video")
    }

    fn list(&self, folder: &Path, types: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()) && has_type(&entry.path(), types))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort_by(|a, b| by_name(a, b));
        names
    }

    fn add(&self, file: &Path, folder: &Path, types: &[&str], what: &str) -> Result<String, String> {
        if !has_type(file, types) {
            return Err(format!("That isn't a {what} Vigil can use. Try {}.", types[..4].join(", ")));
        }
        self.copy_in(file, folder).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => "That file isn't there any more.".to_owned(),
            io::ErrorKind::FileTooLarge => "That file is too big. The most is 200 MB.".to_owned(),
            _ => {
                self.log(format!("Alarm file not added: {error}"));
                "Couldn't copy that file.".to_owned()
            }
        })
    }

    fn copy_in(&self, file: &Path, folder: &Path) -> io::Result<String> {
        let info = fs::metadata(file)?;
        if !info.is_file() {
            return Err(io::ErrorKind::NotFound.into());
        }
        if info.len() > LIMIT {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        fs::create_dir_all(folder)?;
        let text = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
        let (name, stem, kind) = (text(file.file_name()), text(file.file_stem()), text(file.extension()));
        if file.parent().is_some_and(|from| from.canonicalize().ok() == folder.canonicalize().ok()) {
            return Ok(name);
        }
        // Another file with that name stays: it may be in use for something else.
        let names = std::iter::once(name).chain((2..).map(|number| format!("{stem} ({number}).{kind}")));
        for name in names {
            let there = folder.join(&name);
            if !there.exists() {
                fs::copy(file, &there)?;
                return Ok(name);
            }
            if same(file, &there)? {
                return Ok(name);
            }
        }
        unreachable!("there is always another number")
    }
}

fn same(a: &Path, b: &Path) -> io::Result<bool> {
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut x, mut y) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let count = a.read(&mut x)?;
        if count == 0 {
            return Ok(true);
        }
        if b.read_exact(&mut y[..count]).is_err() || x[..count] != y[..count] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn a_sound_is_copied_in_once() {
        let home = Scratch::new();
        let outside = home.folder().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let file = outside.join("Horn.MP3");
        fs::write(&file, "one").unwrap();
        assert_eq!(home.add_sound(&file).unwrap(), "Horn.MP3");
        assert_eq!(home.add_sound(&file).unwrap(), "Horn.MP3"); // the same again
        fs::write(&file, "two").unwrap();
        assert_eq!(home.add_sound(&file).unwrap(), "Horn (2).MP3"); // another one with that name
        assert_eq!(home.add_sound(&home.sounds().join("Horn.MP3")).unwrap(), "Horn.MP3"); // already there
        fs::remove_file(&file).unwrap();
        assert_eq!(fs::read_to_string(home.sound(Some("Horn.MP3")).unwrap()).unwrap(), "one");
        assert_eq!(home.list_sounds(), ["Horn (2).MP3", "Horn.MP3"]);
    }

    #[test]
    fn only_files_vigil_can_use() {
        let home = Scratch::new();
        let file = home.folder().join("notes.txt");
        fs::write(&file, "x").unwrap();
        assert_eq!(home.add_sound(&file).unwrap_err(), "That isn't a sound Vigil can use. Try mp3, wav, m4a, wma.");
        assert_eq!(home.add_picture(&file).unwrap_err(), "That isn't a picture or video Vigil can use. Try jpg, jpeg, png, bmp.");
        assert_eq!(home.add_sound(&home.folder().join("gone.mp3")).unwrap_err(), "That file isn't there any more.");
        assert!(home.list_sounds().is_empty() && home.list_pictures().is_empty());
        for name in ["", ".", "..", " ", "a\\b.mp3", "a/b.mp3", "C:x.mp3", "a\nb.mp3"] {
            assert!(!is_plain_name(name), "{name:?}");
            assert_eq!(home.sound(Some(name)), None);
        }
        assert!(is_plain_name("Horn (2).mp3") && is_video(Path::new("a.MP4")) && !is_video(Path::new("a.gif")));
    }
}
