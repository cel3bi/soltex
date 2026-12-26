//! Where the camera's photos and videos go, and what becomes of them.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::clock::Stamp;
use crate::config::VigilConfig;
use crate::home::Home;

/// What every recording's name starts with, so nothing else is ever taken for one.
const PREFIX: &str = "Vigil-";

/// Everything from one alarm.
#[derive(Clone, Debug, PartialEq)]
pub struct Recording {
    /// When the alarm went off, in local time.
    pub at: Stamp,
    pub video: Option<PathBuf>,
    /// In the order they were taken.
    pub photos: Vec<PathBuf>,
}

/// The recordings kept on this PC, the newest first. Reads the folder.
pub fn recordings(home: &Home, config: &VigilConfig) -> Vec<Recording> {
    let mut found: BTreeMap<String, Recording> = BTreeMap::new();
    for file in files_in(&kept(home, config)) {
        let Some((name, at)) = file.file_name().and_then(|name| name.to_str()).and_then(ours) else { continue };
        let entry = found.entry(name.to_owned()).or_insert(Recording { at, video: None, photos: Vec::new() });
        if file.extension().is_some_and(|kind| kind == "mp4") {
            entry.video = Some(file);
        } else {
            entry.photos.push(file);
        }
    }
    for recording in found.values_mut() {
        recording.photos.sort();
    }
    found.into_values().rev().collect()
}

/// Where recordings are kept: `Videos\Vigil`, unless the owner picked somewhere. With a data folder that isn't the real one, that's in
/// there too: the owner's own recordings are in the other.
pub fn kept(home: &Home, config: &VigilConfig) -> PathBuf {
    if let Some(folder) = &config.capture_dir {
        return folder.into();
    }
    let videos = if home.is_test() { None } else { soltex_win::paths::videos() };
    videos.unwrap_or_else(|| home.folder().join("Videos")).join("Vigil")
}

/// Where to record: where they're kept, or somewhere out of the way if they aren't.
pub(crate) fn folder(home: &Home, config: &VigilConfig) -> PathBuf {
    if config.keep_recordings { kept(home, config) } else { passing(home) }
}

fn passing(home: &Home) -> PathBuf {
    home.folder().join("recordings")
}

/// What everything from an alarm that starts now is called.
pub(crate) fn new_name() -> String {
    format!("{PREFIX}{}", Stamp::now().file())
}

/// `Vigil-2026-01-31_23-59-58.mp4` or `Vigil-2026-01-31_23-59-58-01.jpg`: the part up to the time, and the time.
fn ours(name: &str) -> Option<(&str, Stamp)> {
    const TIME: usize = "2026-01-31_23-59-58".len();
    let rest = name.strip_prefix(PREFIX)?;
    let (time, tail) = (rest.get(..TIME)?, rest.get(TIME..)?);
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    let stem = tail.strip_suffix(".mp4").or_else(|| tail.strip_suffix(".jpg"))?;
    if !(stem.is_empty() || stem.len() == 3 && stem.starts_with('-') && digits(&stem[1..])) {
        return None;
    }
    let shape = b"0000-00-00_00-00-00";
    if !time.bytes().zip(shape).all(|(b, &like)| if like == b'0' { b.is_ascii_digit() } else { b == like }) {
        return None;
    }
    let part = |from: usize, to: usize| time[from..to].parse().unwrap_or(0);
    let (year, month, day, hour, minute, second) = (part(0, 4), part(5, 7), part(8, 10), part(11, 13), part(14, 16), part(17, 19));
    Some((&name[..PREFIX.len() + TIME], Stamp { year, month, day, hour, minute, second, ms: 0, offset: 0 }))
}

fn is_ours(file: &Path) -> bool {
    file.file_name().and_then(|name| name.to_str()).is_some_and(|name| ours(name).is_some())
}

fn files_in(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file())).map(|entry| entry.path()).collect()
}

fn name(file: &Path) -> std::borrow::Cow<'_, str> {
    file.file_name().unwrap_or_default().to_string_lossy()
}

/// The video and the photos of one alarm, by what they're called.
pub(crate) fn of(folder: &Path, called: &str) -> Vec<PathBuf> {
    let mut files = files_in(folder);
    files.retain(|file| is_ours(file) && name(file).starts_with(called));
    files.sort();
    files
}

/// Copies these to the owner's second place, if there is one. True if they all got there.
pub(crate) fn copy(home: &Home, config: &VigilConfig, files: &[PathBuf]) -> bool {
    let Some(to) = config.copy_dir.as_deref().map(Path::new) else { return false };
    let mut all = true;
    for file in files {
        let copied = fs::create_dir_all(to).and_then(|()| fs::copy(file, to.join(file.file_name().unwrap_or_default())));
        if let Err(error) = copied {
            all = false;
            home.log(format!("Couldn't copy {} to {}: {}", name(file), to.display(), error.kind()));
        }
    }
    all
}

/// Deletes these, for an owner who doesn't keep them.
pub(crate) fn discard(home: &Home, files: &[PathBuf]) {
    for file in files {
        match fs::remove_file(file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => home.log(format!("Couldn't delete {}: {}", name(file), error.kind())),
            _ => {}
        }
    }
}

/// Deletes recordings older than the owner wants them, going by the date in the name: only files named the way Vigil names them,
/// and only where Vigil keeps them, so nobody's holiday videos go with them.
pub(crate) fn tidy(home: &Home, config: &VigilConfig, now: Stamp) {
    const DAY: u64 = 24 * 60 * 60 * 10_000_000;
    let Some(now) = now.to_utc().filter(|_| config.keep_days > 0) else { return };
    let limit = config.keep_days.unsigned_abs() as u64 * DAY;
    let old = |file: &PathBuf| {
        let at = file.file_name().and_then(|name| name.to_str()).and_then(ours).and_then(|(_, at)| at.to_utc());
        at.is_some_and(|at| now.saturating_sub(at) > limit)
    };
    let files: Vec<PathBuf> = files_in(&kept(home, config)).into_iter().filter(old).collect();
    discard(home, &files);
}

/// Deletes what was left behind of recordings that weren't to be kept: the PC shut down before they'd gone, say. Ones that were to
/// be copied somewhere, and couldn't be, get another try and stay until it works.
pub(crate) fn sweep(home: &Home, config: &VigilConfig, now: SystemTime) {
    // Not one that's still being sent.
    let old = |file: &Path| {
        fs::metadata(file)
            .and_then(|info| info.modified())
            .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > Duration::from_secs(600)))
    };
    let photo = test_photo(home);
    if old(&photo) {
        discard(home, &[photo]);
    }
    for file in files_in(&passing(home)) {
        if is_ours(&file) && old(&file) {
            let file = [file];
            if config.copy_dir.is_none() || copy(home, config, &file) {
                discard(home, &file);
            }
        }
    }
}

pub(crate) fn test_photo(home: &Home) -> PathBuf {
    home.folder().join("test-photo.jpg")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    fn make(home: &Home, folder: &str, name: &str) -> PathBuf {
        let folder = home.folder().join(folder);
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join(name);
        fs::write(&file, name).unwrap();
        file
    }

    #[test]
    fn one_alarms_files_are_found_and_copied() {
        let home = Scratch::new();
        let video = make(&home, "kept", "Vigil-2026-12-10_14-01-51.mp4");
        let photo = make(&home, "kept", "Vigil-2026-12-10_14-01-51-01.jpg");
        make(&home, "kept", "Vigil-2026-12-10_14-01-52.mp4");
        make(&home, "kept", "Vigil-2026-12-10_14-01-51 holiday.jpg");
        let files = of(&home.folder().join("kept"), "Vigil-2026-12-10_14-01-51");
        assert_eq!(files, [photo.clone(), video.clone()]);

        let to = home.folder().join("drive").join("Vigil recordings");
        let config = |folder: &Path| VigilConfig { copy_dir: Some(folder.to_string_lossy().into_owned()), ..Default::default() };
        assert!(copy(&home, &config(&to), &files));
        assert_eq!(files_in(&to).len(), 2);
        assert!(!copy(&home, &config(&to), &[home.folder().join("gone.mp4")]));
        assert!(!copy(&home, &config(&video.join("not a folder")), &files));
        assert!(!copy(&home, &VigilConfig::default(), &files)); // nowhere to copy to

        let kept = VigilConfig { capture_dir: Some(home.folder().join("kept").to_string_lossy().into_owned()), ..Default::default() };
        let list = recordings(&home, &kept);
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].at.second, list[1].at.time()), (52, "14:01:51".into()));
        assert_eq!((&list[1].video, &list[1].photos), (&Some(video), &vec![photo]));
    }

    #[test]
    fn only_the_real_vigil_uses_the_owners_videos() {
        let mut config = VigilConfig::default();
        assert_eq!(kept(&Scratch::like_the_real_one(), &config), soltex_win::paths::videos().unwrap().join("Vigil"));

        let home = Scratch::new();
        let there = kept(&home, &config);
        assert!(there.starts_with(home.folder()) && folder(&home, &config) == there);
        // Not where the ones go that aren't kept, which are cleared away after a while.
        let video = make(&home, "Videos\\Vigil", "Vigil-2026-11-01_10-00-00.mp4");
        assert_eq!(recordings(&home, &config).len(), 1);
        sweep(&home, &config, SystemTime::now() + Duration::from_secs(3600));
        assert!(video.exists());
        config.keep_days = 30;
        tidy(&home, &config, Stamp { year: 2026, month: 12, day: 10, hour: 0, minute: 0, second: 0, ms: 0, offset: 0 });
        assert!(!video.exists());
    }

    #[test]
    fn only_old_recordings_are_tidied_away_and_nothing_else() {
        let home = Scratch::new();
        let old = ["Vigil-2026-11-01_10-00-00.mp4", "Vigil-2026-11-01_10-00-00-03.jpg"].map(|name| make(&home, "kept", name));
        let stay = [
            "Vigil-2026-12-09_10-00-00.mp4",
            "holiday.mp4",
            "Vigil-2026-11-01 birthday.mp4",
            "Vigil-2026-11-01_10-00-00.txt",
            "Vigil-2026-99-99_10-00-00.mp4",
            "2026-11-01_10-00-00.mp4",
        ]
        .map(|name| make(&home, "kept", name));
        let deeper = make(&home, "kept\\sub", "Vigil-2026-11-01_10-00-00.mp4");
        let now = Stamp { year: 2026, month: 12, day: 10, hour: 0, minute: 0, second: 0, ms: 0, offset: 0 };
        let mut config = VigilConfig { capture_dir: Some(home.folder().join("kept").to_string_lossy().into_owned()), ..Default::default() };
        tidy(&home, &config, now); // for good, unless told otherwise
        assert!(old.iter().all(|file| file.exists()));
        config.keep_days = 30;
        tidy(&home, &config, now);
        assert!(old.iter().all(|file| !file.exists()));
        assert!(stay.iter().all(|file| file.exists()) && deeper.exists());
    }

    #[test]
    fn what_was_left_behind_goes_unless_it_still_has_to_be_copied() {
        let home = Scratch::new();
        let mut config = VigilConfig { keep_recordings: false, ..Default::default() };
        assert_eq!(folder(&home, &config), home.folder().join("recordings"));
        let video = make(&home, "recordings", "Vigil-2026-12-10_14-01-51.mp4");
        let other = make(&home, "recordings", "notes.txt");
        let test = make(&home, "", "test-photo.jpg");
        let soon = SystemTime::now() + Duration::from_secs(3600);
        sweep(&home, &config, SystemTime::now()); // still being sent, perhaps
        assert!(video.exists() && test.exists());
        let nowhere = make(&home, "kept", "file.txt").join("not a folder");
        config.copy_dir = Some(nowhere.to_string_lossy().into_owned());
        sweep(&home, &config, soon);
        assert!(video.exists() && !test.exists());
        let to = home.folder().join("drive");
        config.copy_dir = Some(to.to_string_lossy().into_owned());
        sweep(&home, &config, soon);
        assert!(!video.exists() && to.join("Vigil-2026-12-10_14-01-51.mp4").exists() && other.exists());
    }
}
