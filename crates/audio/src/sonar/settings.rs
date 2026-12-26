//! What is remembered about Sonar: whether its outputs move together, the two shortcut devices, and the priority list
//! for switching outputs automatically.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use soltex_win::files::{read_limited, write_atomic};

use crate::devices::same_id;
use crate::error::{Error, Result};
use crate::names;

const LARGEST_FILE: u64 = 1024 * 1024;
const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct SonarPreferences {
    /// Game, Chat, Media and Aux always play on the same device.
    pub linked: bool,
    /// Ctrl + Alt + 1 and 2 switch to the favorites, also while Soltex is in the background.
    pub shortcuts: bool,
    /// Device ids; a device may be away right now.
    pub favorites: [Option<String>; 2],
    kept: Kept,
}

impl Default for SonarPreferences {
    fn default() -> Self {
        Self { linked: true, shortcuts: false, favorites: [None, None], kept: Kept::default() }
    }
}

/// Values in the file that nothing here uses, written back as they were.
#[derive(Clone, Debug, PartialEq)]
struct Kept {
    width: f64,
    height: f64,
    other: Map<String, Value>,
}

impl Default for Kept {
    fn default() -> Self {
        Self { width: 1240.0, height: 810.0, other: Map::new() }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct PreferencesFile {
    version: u32,
    width: f64,
    height: f64,
    linked: bool,
    shortcuts: bool,
    favorite1: Option<String>,
    favorite2: Option<String>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

impl Default for PreferencesFile {
    fn default() -> Self {
        SonarPreferences::default().into()
    }
}

impl From<SonarPreferences> for PreferencesFile {
    fn from(preferences: SonarPreferences) -> Self {
        let [favorite1, favorite2] = preferences.favorites;
        let Kept { width, height, other } = preferences.kept;
        Self { version: VERSION, width, height, linked: preferences.linked, shortcuts: preferences.shortcuts, favorite1, favorite2, other }
    }
}

/// A device that was there once, with the name to show while it is away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct KnownOutput {
    pub id: String,
    pub name: String,
}

/// Which output Sonar's playback channels switch to by themselves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AutomaticOutput {
    version: u32,
    pub enabled: bool,
    /// Go back to a better device when it returns.
    pub return_to_preferred: bool,
    /// The device someone chose by hand. It wins while it is connected.
    #[serde(rename = "ManualEndpointId")]
    pub manual: Option<String>,
    #[serde(rename = "LastObservedEndpointId")]
    pub(super) last_seen: Option<String>,
    /// Switching waits, because the person's own choice doesn't fit the list.
    #[serde(rename = "ExternalSelectionHold")]
    pub on_hold: bool,
    #[serde(rename = "KnownDevices")]
    pub known: Vec<KnownOutput>,
    /// Only these are ever switched to, the first connected one first.
    #[serde(rename = "PriorityEndpointIds")]
    pub priority: Vec<String>,
    #[serde(rename = "ExcludedEndpointIds")]
    pub excluded: Vec<String>,
    /// The devices chosen for single channels while they weren't linked, by channel.
    #[serde(rename = "IndependentBusEndpointIds")]
    pub(super) independent: BTreeMap<String, String>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

impl Default for AutomaticOutput {
    fn default() -> Self {
        Self {
            version: VERSION,
            enabled: false,
            return_to_preferred: true,
            manual: None,
            last_seen: None,
            on_hold: false,
            known: Vec::new(),
            priority: Vec::new(),
            excluded: Vec::new(),
            independent: BTreeMap::new(),
            other: Map::new(),
        }
    }
}

/// One line of the priority list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriorityRow {
    pub id: String,
    pub name: String,
    pub included: bool,
    pub excluded: bool,
}

pub(super) fn contains(ids: &[String], id: &str) -> bool {
    ids.iter().any(|known| same_id(known, id))
}

impl AutomaticOutput {
    /// Every device to show: the priority list in its order, then all others that were ever seen.
    pub fn rows(&self) -> Vec<PriorityRow> {
        let mut rows: Vec<PriorityRow> = Vec::new();
        for id in self.priority.iter().chain(self.known.iter().map(|known| &known.id)) {
            if rows.iter().any(|row| same_id(&row.id, id)) {
                continue;
            }
            rows.push(PriorityRow {
                id: id.clone(),
                name: self.name_of(id).to_owned(),
                included: contains(&self.priority, id),
                excluded: contains(&self.excluded, id),
            });
        }
        let names: Vec<String> = names::numbered(rows.iter().map(|row| row.name.as_str()));
        for (row, name) in rows.iter_mut().zip(names) {
            row.name = name;
        }
        rows
    }

    /// Takes over the list as someone arranged it.
    pub fn set_rows(&mut self, rows: &[PriorityRow]) {
        self.priority = rows.iter().filter(|row| row.included).map(|row| row.id.clone()).collect();
        self.excluded = rows.iter().filter(|row| row.excluded).map(|row| row.id.clone()).collect();
    }

    /// Forgets the device chosen by hand, so the list decides again.
    pub fn clear_manual(&mut self) {
        self.manual = None;
        self.on_hold = false;
    }

    /// What is chosen by hand, in one line.
    pub fn manual_text(&self) -> String {
        match &self.manual {
            None => "No manual output pinned.".to_owned(),
            Some(id) if self.on_hold => format!("Manual selection: {} · automatic switching paused for this selection", self.name_of(id)),
            Some(id) => format!("Manual selection: {} · retained while disconnected", self.name_of(id)),
        }
    }

    fn name_of(&self, id: &str) -> &str {
        self.known.iter().find(|known| same_id(&known.id, id)).map_or("Saved device", |known| &known.name)
    }

    /// Adds what the running service learned while someone was editing a copy.
    pub(super) fn merge_learned(&mut self, current: &Self) {
        for known in &current.known {
            if !self.known.iter().any(|mine| same_id(&mine.id, &known.id)) {
                self.known.push(known.clone());
            }
        }
        self.independent.extend(current.independent.clone());
    }
}

/// One settings file. When it can't be understood it is never written over.
pub(super) struct SettingsFile {
    path: PathBuf,
    refused: Option<Error>,
    last: Option<Vec<u8>>,
}

impl SettingsFile {
    /// Reads the file. A missing one gives the defaults; for a broken one, `refuse` words the reason saving is off.
    fn open<T: DeserializeOwned + Default>(path: PathBuf, version: fn(&T) -> u32, refuse: impl Fn(&Path, Problem) -> Error) -> (Self, T) {
        let read = match read_limited(&path, LARGEST_FILE) {
            Ok(bytes) => {
                let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
                serde_json::from_slice::<T>(text).map_err(|error| Problem::Unreadable(error.to_string()))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(T::default()),
            Err(error) => Err(Problem::Unreadable(error.to_string())),
        };
        let read = read.and_then(|value| if version(&value) == VERSION { Ok(value) } else { Err(Problem::OtherVersion) });
        let (value, problem) = match read {
            Ok(value) => (value, None),
            Err(problem) => (T::default(), Some(problem)),
        };
        let refused = problem.map(|problem| refuse(&path, problem));
        (Self { path, refused, last: None }, value)
    }

    /// Why the file is left alone, if it is.
    pub fn problem(&self) -> Option<&Error> {
        self.refused.as_ref()
    }

    /// Writes the content unless it is what was written last.
    fn save(&mut self, content: Vec<u8>) -> Result<()> {
        if let Some(refused) = &self.refused {
            return Err(refused.clone());
        }
        if self.last.as_ref() != Some(&content) {
            write_atomic(&self.path, &content).map_err(|error| Error::new(error.to_string()))?;
            self.last = Some(content);
        }
        Ok(())
    }
}

enum Problem {
    Unreadable(String),
    OtherVersion,
}

const OTHER_VERSION: &str = "The settings file is from a different Soltex version, so it was left as it is.";

pub(super) struct Settings {
    pub preferences_file: SettingsFile,
    pub automatic_file: SettingsFile,
}

impl Settings {
    /// Reads both files in `folder`; quick, they are small.
    pub fn load(folder: &Path) -> (Self, SonarPreferences, AutomaticOutput) {
        let (preferences_file, preferences) = SettingsFile::open(
            folder.join("preferences.json"),
            |file: &PreferencesFile| file.version,
            |path, problem| match problem {
                Problem::OtherVersion => Error::new(OTHER_VERSION),
                Problem::Unreadable(_) => Error::new(format!(
                    "The settings file couldn't be read, so it was left as it is. Move preferences.json out of {} and reopen the mixer to reset settings.",
                    path.parent().unwrap_or(path).display()
                )),
            },
        );
        let (automatic_file, mut automatic) = SettingsFile::open(
            folder.join("device-policy.json"),
            |file: &AutomaticOutput| file.version,
            |_, problem| match problem {
                Problem::OtherVersion => Error::new(OTHER_VERSION),
                Problem::Unreadable(error) => {
                    Error::new(format!("Saved device preferences could not be read and have been preserved: {error}"))
                }
            },
        );
        automatic.known.retain(|known| !known.id.trim().is_empty() && !known.name.trim().is_empty());
        automatic.priority.retain(|id| !id.trim().is_empty());
        automatic.excluded.retain(|id| !id.trim().is_empty());
        let preferences = SonarPreferences {
            linked: preferences.linked,
            shortcuts: preferences.shortcuts,
            favorites: [preferences.favorite1, preferences.favorite2],
            kept: Kept { width: preferences.width, height: preferences.height, other: preferences.other },
        };
        (Self { preferences_file, automatic_file }, preferences, automatic)
    }

    pub fn save_preferences(&mut self, preferences: &SonarPreferences) -> Result<()> {
        let file = PreferencesFile::from(preferences.clone());
        self.preferences_file.save(serde_json::to_vec(&file).map_err(|error| Error::new(error.to_string()))?)
    }

    pub fn save_automatic(&mut self, automatic: &AutomaticOutput) -> Result<()> {
        self.automatic_file.save(serde_json::to_vec_pretty(automatic).map_err(|error| Error::new(error.to_string()))?)
    }
}

/// Whether the settings in `folder` need Sonar watched while its page is closed: the shortcuts or automatic switching
/// are on. Reads two small files and asks Sonar nothing.
pub fn needs_background(folder: &Path) -> bool {
    let (_, preferences, automatic) = Settings::load(folder);
    preferences.shortcuts || automatic.enabled
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!("soltex-sonar-settings-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nothing_saved_means_nothing_runs_in_the_background() {
        let folder = Folder::new();
        let (_, preferences, automatic) = Settings::load(&folder.0.join("missing"));
        assert_eq!((preferences, automatic), (SonarPreferences::default(), AutomaticOutput::default()));
        assert!(!needs_background(&folder.0));
        fs::write(folder.0.join("preferences.json"), r#"{"Shortcuts":true}"#).unwrap();
        assert!(needs_background(&folder.0));
        fs::write(folder.0.join("preferences.json"), "{}").unwrap();
        assert!(!needs_background(&folder.0));
        fs::write(folder.0.join("device-policy.json"), r#"{"Enabled":true}"#).unwrap();
        assert!(needs_background(&folder.0));
    }

    #[test]
    fn files_of_an_earlier_version_keep_everything() {
        let folder = Folder::new();
        let preferences =
            r#"{"Version":1,"Width":1300.5,"Height":700,"Linked":false,"Shortcuts":true,"Favorite1":"{a}","Favorite2":null,"Later":[1]}"#;
        let automatic = r#"{"Version":1,"Enabled":true,"ReturnToPreferred":false,"ManualEndpointId":"{a}","LastObservedEndpointId":"{b}",
            "ExternalSelectionHold":true,"KnownDevices":[{"Id":"{a}","Name":"Studio 5"}],"PriorityEndpointIds":["{a}","{b}"],
            "ExcludedEndpointIds":["{c}"],"IndependentBusEndpointIds":{"chat":"{b}"},"Later":"x"}"#;
        fs::write(folder.0.join("preferences.json"), format!("\u{feff}{preferences}")).unwrap();
        fs::write(folder.0.join("device-policy.json"), automatic).unwrap();
        let (mut settings, read, policy) = Settings::load(&folder.0);
        assert!(!read.linked && read.shortcuts);
        assert_eq!(read.favorites, [Some("{a}".to_owned()), None]);
        assert_eq!(policy.priority, ["{a}", "{b}"]);
        assert_eq!(policy.manual_text(), "Manual selection: Studio 5 · automatic switching paused for this selection");
        settings.save_preferences(&read).unwrap();
        settings.save_automatic(&policy).unwrap();
        for (name, before) in [("preferences.json", preferences), ("device-policy.json", automatic)] {
            let after: Value = serde_json::from_slice(&fs::read(folder.0.join(name)).unwrap()).unwrap();
            let mut before: Value = serde_json::from_str(before).unwrap();
            if name == "preferences.json" {
                before["Height"] = 700.0.into();
            }
            assert_eq!(after, before);
        }
    }

    #[test]
    fn a_file_that_cannot_be_understood_is_left_alone() {
        for broken in ["not json", r#"{"Version":2}"#, r#"{"KnownDevices":null}"#] {
            let folder = Folder::new();
            for name in ["preferences.json", "device-policy.json"] {
                fs::write(folder.0.join(name), broken).unwrap();
            }
            let (mut settings, preferences, automatic) = Settings::load(&folder.0);
            assert!(settings.automatic_file.problem().is_some());
            assert!(!automatic.enabled);
            assert!(settings.save_automatic(&automatic).is_err());
            assert_eq!(fs::read_to_string(folder.0.join("device-policy.json")).unwrap(), broken);
            if settings.preferences_file.problem().is_some() {
                assert!(settings.save_preferences(&preferences).is_err());
                assert_eq!(fs::read_to_string(folder.0.join("preferences.json")).unwrap(), broken);
            }
        }
    }

    #[test]
    fn unchanged_settings_are_not_written_again() {
        let folder = Folder::new();
        let (mut settings, preferences, _) = Settings::load(&folder.0);
        settings.save_preferences(&preferences).unwrap();
        fs::remove_file(folder.0.join("preferences.json")).unwrap();
        settings.save_preferences(&preferences).unwrap();
        assert!(!folder.0.join("preferences.json").exists());
        settings.save_preferences(&SonarPreferences { linked: false, ..preferences }).unwrap();
        assert!(folder.0.join("preferences.json").exists());
    }

    #[test]
    fn the_priority_list_shows_every_device_once_and_takes_changes() {
        let known = |id: &str, name: &str| KnownOutput { id: id.to_owned(), name: name.to_owned() };
        let mut automatic = AutomaticOutput {
            known: vec![known("a", "Speakers"), known("b", "Speakers"), known("c", "Studio 5")],
            priority: vec!["c".to_owned(), "gone".to_owned()],
            excluded: vec!["A".to_owned()],
            ..AutomaticOutput::default()
        };
        let mut rows = automatic.rows();
        let shown: Vec<_> = rows.iter().map(|row| (row.name.as_str(), row.included, row.excluded)).collect();
        assert_eq!(
            shown,
            [("Studio 5", true, false), ("Saved device", true, false), ("Speakers", false, true), ("Speakers (2)", false, false)]
        );
        rows.swap(0, 1);
        rows[3].included = true;
        automatic.set_rows(&rows);
        assert_eq!(automatic.priority, ["gone", "c", "b"]);
        assert_eq!(automatic.excluded, ["a"]);
        automatic.manual = Some("c".to_owned());
        assert_eq!(automatic.manual_text(), "Manual selection: Studio 5 · retained while disconnected");
        automatic.clear_manual();
        assert_eq!(automatic.manual_text(), "No manual output pinned.");
    }
}
