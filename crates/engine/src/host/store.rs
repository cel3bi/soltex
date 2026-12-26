//! The profile file.

use super::models::AudioProfile;
use crate::error::{Error, ErrorKind, Result};
use std::io::ErrorKind as Io;
use std::path::Path;

/// Its name in the audio folder.
pub const PROFILE_FILE: &str = "independent-audio-v1.json";
const MAXIMUM_BYTES: usize = 262_144;

/// `None` when there is no file yet.
pub fn load_profile(path: &Path) -> Result<Option<AudioProfile>> {
    let bytes = match soltex_win::files::read_limited(path, MAXIMUM_BYTES as u64) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == Io::NotFound => return Ok(None),
        Err(error) if error.kind() == Io::InvalidData => return Err(too_large()),
        Err(_) => return Err(Error::new(ErrorKind::File, "The audio profile couldn't be read.")),
    };
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let profile: AudioProfile =
        serde_json::from_slice(bytes).map_err(|_| Error::new(ErrorKind::File, "The file isn't a Soltex audio profile."))?;
    profile.validate()?;
    Ok(Some(profile))
}

pub fn save_profile(path: &Path, profile: &AudioProfile) -> Result<()> {
    profile.validate()?;
    let bytes = serde_json::to_vec(profile).map_err(|_| Error::new(ErrorKind::File, "The audio profile couldn't be written."))?;
    if bytes.len() > MAXIMUM_BYTES {
        return Err(too_large());
    }
    soltex_win::files::write_atomic(path, &bytes)
        .map_err(|_| Error::new(ErrorKind::File, "The audio profile couldn't be saved. Nothing was changed."))
}

fn too_large() -> Error {
    Error::new(ErrorKind::File, "Audio profile exceeds the bounded file size.")
}
