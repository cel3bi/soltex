//! App preferences in `Settings\app-settings-v1.json`.
//!
//! The file is kept as a JSON object and each setting is read on its own, so one value this version doesn't understand
//! never costs the others, and settings of a newer version survive being saved here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use soltex_cooling::CoolingSettings;

use crate::hub::lock;

/// Largest settings file read back or written.
const MAXIMUM_BYTES: u64 = 16 * 1024 * 1024;
const SCHEMA: u64 = 1;

/// Pages. `Customize` is the Privacy page and `MyPc` is Home: the names in the file never change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Destination {
    MyPc,
    Taskbar,
    Start,
    Explorer,
    Appearance,
    Multitasking,
    Desktop,
    Customize,
    Audio,
    Cooling,
    Vigil,
    Tools,
    History,
    Settings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MotionPreference {
    #[default]
    System,
    Reduced,
}

/// Where the window was, as Windows gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WindowPlace {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

/// One named setting with its type, its starting value and the check that makes a loaded value safe.
pub struct Key<T: 'static> {
    pub name: &'static str,
    start: fn() -> T,
    clean: fn(T) -> T,
}

impl<T> Key<T> {
    pub const fn new(name: &'static str, start: fn() -> T, clean: fn(T) -> T) -> Self {
        Self { name, start, clean }
    }
}

const fn plain<T>(name: &'static str, start: fn() -> T) -> Key<T> {
    fn same<T>(value: T) -> T {
        value
    }
    Key::new(name, start, same)
}

pub static THEME: Key<ThemePreference> = plain("Theme", ThemePreference::default);
/// "#RRGGBB", or the name of a preset.
pub static ACCENT: Key<String> = plain("Accent", || "Coral".to_owned());
pub static SCALE: Key<u32> = Key::new("ScalePercent", || 100, |percent| percent.clamp(100, 200));
pub static MOTION: Key<MotionPreference> = plain("Motion", MotionPreference::default);
pub static START_PAGE: Key<Destination> = Key::new(
    "StartPage",
    || Destination::MyPc,
    |page| if matches!(page, Destination::Settings | Destination::History) { Destination::MyPc } else { page },
);
pub static HIDDEN_PAGES: Key<Vec<Destination>> = Key::new("HiddenDestinations", Vec::new, |mut pages| {
    pages.retain(|page| !matches!(page, Destination::Settings | Destination::History));
    pages
});
/// Vigil has its own switch: versions before 2.0 can't read its name in the list above.
pub static HIDE_VIGIL: Key<bool> = plain("HideVigil", || false);
pub static START_AUDIO: Key<bool> = plain("StartAudioWhenSignedIn", || false);
pub static TRAY_NOTICE_SHOWN: Key<bool> = plain("CloseToTrayNoticeShown", || false);
pub static WELCOME_SHOWN: Key<bool> = plain("WelcomeShown", || false);
pub static CONFIRM_QUIT: Key<bool> = plain("ConfirmQuitWhileAudioRuns", || true);
/// Differences from what Soltex set that the person has already answered.
pub static REPORTED_DRIFT: Key<Option<String>> =
    Key::new("ReportedDrift", || None, |ids| ids.and_then(|ids| soltex_customize::normalize_ids(&ids)));
pub static DARK_MODE_SCHEDULE: Key<bool> = plain("DarkModeSchedule", || false);
pub static COOLING: Key<CoolingSettings> = Key::new("Cooling", CoolingSettings::default, CoolingSettings::normalize);
pub static WINDOW: Key<Option<WindowPlace>> = plain("Window", || None);

struct State {
    values: Map<String, Value>,
    /// Why the saved file was not used, in words for the person.
    problem: Option<String>,
    /// Where the unusable file was copied.
    copy: Option<PathBuf>,
}

pub struct Store {
    path: PathBuf,
    state: Mutex<State>,
}

impl Store {
    /// Loads the file. One that can't be used is copied next to itself first, so saving never loses it.
    pub fn open(path: PathBuf) -> Self {
        let (values, problem) = load(&path);
        let copy = problem.as_ref().and_then(|_| {
            let copy = path.with_extension("unreadable.json");
            fs::copy(&path, &copy).ok().map(|_| copy)
        });
        Self { path, state: Mutex::new(State { values, problem, copy }) }
    }

    /// What went wrong when the settings were loaded, and where a copy is.
    pub fn problem(&self) -> Option<(String, Option<PathBuf>)> {
        let state = lock(&self.state);
        state.problem.clone().map(|problem| (problem, state.copy.clone()))
    }

    pub fn get<T: DeserializeOwned>(&self, key: &Key<T>) -> T {
        let found = lock(&self.state).values.get(key.name).cloned();
        (key.clean)(found.and_then(|value| serde_json::from_value(value).ok()).unwrap_or_else(key.start))
    }

    /// Saves a change the person made.
    pub fn set<T: Serialize>(&self, key: &Key<T>, value: T) -> io::Result<()> {
        let value = serde_json::to_value((key.clean)(value))?;
        let mut state = lock(&self.state);
        if state.values.get(key.name) == Some(&value) {
            return Ok(());
        }
        let mut next = state.values.clone();
        next.insert(key.name.to_owned(), value);
        next.insert("SchemaVersion".to_owned(), SCHEMA.into());
        self.save(&next)?;
        state.values = next;
        state.problem = None;
        Ok(())
    }

    /// The settings one part of the app keeps together, read from the whole file.
    pub fn part<T: DeserializeOwned + Default>(&self) -> T {
        serde_json::from_value(Value::Object(self.all())).unwrap_or_default()
    }

    /// Saves such a part. `retired` are the names older versions used for it: left in the file, they would be read again.
    pub fn set_part<T: Serialize>(&self, part: &T, retired: &[&str]) -> io::Result<()> {
        let Value::Object(part) = serde_json::to_value(part)? else { return Err(io::ErrorKind::InvalidInput.into()) };
        let mut state = lock(&self.state);
        let mut next = state.values.clone();
        next.retain(|name, _| !retired.contains(&name.as_str()));
        next.extend(part);
        next.insert("SchemaVersion".to_owned(), SCHEMA.into());
        if next != state.values {
            self.save(&next)?;
            state.values = next;
            state.problem = None;
        }
        Ok(())
    }

    /// Saves something nobody asked for (a notice was shown, the window moved). While a file that couldn't be read
    /// has no copy, nothing is saved this way.
    pub fn set_quietly<T: Serialize>(&self, key: &Key<T>, value: T) {
        {
            let state = lock(&self.state);
            if state.problem.is_some() && state.copy.is_none() {
                return;
            }
        }
        let _ = self.set(key, value);
    }

    /// Every value, for exporting.
    pub fn all(&self) -> Map<String, Value> {
        lock(&self.state).values.clone()
    }

    /// Keeps the file as it is now next to itself. `None` when there is nothing to keep.
    pub fn keep_copy(&self, suffix: &str) -> io::Result<Option<PathBuf>> {
        let copy = self.path.with_extension(format!("{suffix}.json"));
        match fs::copy(&self.path, &copy) {
            Ok(_) => Ok(Some(copy)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Replaces every value, for importing.
    pub fn replace(&self, mut values: Map<String, Value>) -> io::Result<()> {
        values.insert("SchemaVersion".to_owned(), SCHEMA.into());
        self.save(&values)?;
        let mut state = lock(&self.state);
        state.values = values;
        state.problem = None;
        Ok(())
    }

    fn save(&self, values: &Map<String, Value>) -> io::Result<()> {
        let text = serde_json::to_vec_pretty(values)?;
        if text.len() as u64 > MAXIMUM_BYTES {
            return Err(io::Error::other("Your app settings would be too large to save. Remove some desktop group items and try again."));
        }
        soltex_win::files::write_atomic(&self.path, &text)
    }
}

fn load(path: &Path) -> (Map<String, Value>, Option<String>) {
    let problem = |why: &str| (Map::new(), Some(format!("Your saved app settings {why}, so defaults are in use.")));
    let bytes = match soltex_win::files::read_limited(path, MAXIMUM_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (Map::new(), None),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => return problem("were too large to read"),
        Err(_) => return problem("could not be read"),
    };
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    match serde_json::from_slice(text) {
        Ok(Value::Object(values)) if values.get("SchemaVersion").and_then(Value::as_u64).unwrap_or(SCHEMA) > SCHEMA => {
            problem("were saved by a newer version")
        }
        Ok(Value::Object(values)) => (values, None),
        _ => problem("could not be read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path =
                std::env::temp_dir().join(format!("soltex-settings-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self) -> PathBuf {
            self.0.join("Settings").join("app-settings-v1.json")
        }
        fn with(text: &str) -> (Self, Store) {
            let folder = Self::new();
            fs::create_dir_all(folder.file().parent().unwrap()).unwrap();
            fs::write(folder.file(), text).unwrap();
            let store = Store::open(folder.file());
            (folder, store)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn starts_with_defaults_and_keeps_changes() {
        let folder = Folder::new();
        let store = Store::open(folder.file());
        assert!(store.problem().is_none());
        assert_eq!(store.get(&START_PAGE), Destination::MyPc);
        assert!(store.get(&CONFIRM_QUIT));
        store.set(&THEME, ThemePreference::Light).unwrap();
        store.set(&SCALE, 900).unwrap();
        let again = Store::open(folder.file());
        assert_eq!(again.get(&THEME), ThemePreference::Light);
        assert_eq!(again.get(&SCALE), 200);
    }

    #[test]
    fn keeps_what_it_does_not_understand() {
        let (folder, store) = Folder::with(
            "\u{FEFF}{\"SchemaVersion\":1,\"Theme\":\"Neon\",\"StartPage\":\"Audio\",\"HiddenDestinations\":[\"Tools\",\"Settings\"],\"Cooling\":{\"On\":true},\"Later\":[1]}",
        );
        assert_eq!(store.get(&THEME), ThemePreference::System);
        assert_eq!(store.get(&START_PAGE), Destination::Audio);
        assert_eq!(store.get(&HIDDEN_PAGES), [Destination::Tools]);
        store.set(&MOTION, MotionPreference::Reduced).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(folder.file()).unwrap()).unwrap();
        assert_eq!(saved["Cooling"]["On"], true);
        assert_eq!(saved["Later"][0], 1);
        assert_eq!(saved["Theme"], "Neon");
        assert_eq!(saved["Motion"], "Reduced");
    }

    #[test]
    fn the_taskbar_look_of_version_one_is_taken_over_once() {
        use soltex_taskbar::{TaskbarLookKind, TaskbarSettings, TaskbarState, TaskbarStateLook};
        let (folder, store) =
            Folder::with("{\"SchemaVersion\":1,\"TaskbarLook\":\"Acrylic\",\"TaskbarColor\":1711276032,\"Theme\":\"Dark\"}");
        let old: TaskbarSettings = store.part();
        assert_eq!(old.look(TaskbarState::Desktop).kind, TaskbarLookKind::Acrylic);
        let new = old.with_state(TaskbarState::Desktop, |look| TaskbarStateLook { kind: TaskbarLookKind::Clear, ..look });
        store.set_part(&new, &crate::app::RETIRED_TASKBAR).unwrap();
        let again = Store::open(folder.file());
        assert_eq!(again.part::<TaskbarSettings>(), new);
        assert_eq!(again.get(&THEME), ThemePreference::Dark);
        assert!(!again.all().contains_key("TaskbarLook"));
    }

    #[test]
    fn never_loses_a_file_it_cannot_read() {
        for text in ["{ not json", "[]", "{\"SchemaVersion\":9}"] {
            let (_folder, store) = Folder::with(text);
            let (_, copy) = store.problem().unwrap();
            assert_eq!(fs::read_to_string(copy.unwrap()).unwrap(), text);
            store.set_quietly(&WELCOME_SHOWN, true);
            assert!(store.get(&WELCOME_SHOWN));
        }
    }
}
