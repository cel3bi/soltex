//! Export and import of the whole setup: the app's settings, the Windows options it set, and the De-Windows items it
//! applied.
//!
//! The file is JSON: `{ "FormatVersion": 2, "App": {…}, "WindowsChoices": { id: choice }, "SystemItems": [ id ] }`.
//! Version 1.5 refuses a whole file for one app setting it can't read, so what only later versions know goes in a separate
//! `AppNewer` object, which it skips.
//!
//! A setup may come from anyone, so an import takes over only what it recognises: known settings with values of the right
//! kind, known Windows options, and files on this PC. Everything else is left out, and the person is told.

use std::path::Path;

use serde_json::{Map, Value, json};
use soltex_customize::{ChangeEngine, ChangeOutcome, ChangeResult, Setting, SystemEngine, SystemItem, SystemState, setting, system_item};
use soltex_win::files::{read_limited, write_atomic};
use soltex_win::wide;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::WindowsProgramming::DRIVE_REMOTE;
use windows::core::PCWSTR;

use crate::settings::{KeyRemaps, TimeOfDay, WindowZonesLayout};

type Object = Map<String, Value>;

/// 2: the privacy, tips, Start, search and File Explorer switches name the feature, so their two options swapped places
/// compared with format 1.
const FORMAT: u64 = 2;
/// The app settings may take 16 MB, plus room for the rest.
const MAXIMUM_BYTES: u64 = 17 * 1024 * 1024;
/// The version of the app settings inside.
const SCHEMA: u64 = 1;

/// The name offered for an exported setup.
pub const SETUP_FILE_NAME: &str = "Soltex setup.json";
/// Goes into the name of the copy of the app settings kept before an import replaces them.
pub const BEFORE_IMPORT_SUFFIX: &str = "before-import";

/// What a setting holds.
#[derive(Clone, Copy)]
enum Kind {
    Flag,
    Percent,
    /// One of these names, in any case, or its number.
    Name(&'static [&'static str]),
    Page,
    Pages,
    Color,
    Zones,
    Time,
    Remaps,
    /// Names, numbers and switches, read by the part of the app they belong to.
    Details,
    Groups,
    Video,
    /// "#RRGGBB" or the name of a preset.
    Accent,
}

/// About this PC or this app's own bookkeeping: never exported or imported. Each PC keeps its own.
const LOCAL: [&str; 3] = ["SchemaVersion", "ReportedDrift", "Window"];

const LOOKS: Kind = Kind::Name(&["Default", "Clear", "Opaque", "Acrylic", "Blur"]);

/// Name in the file, what it is in words, and what it holds. These are all version 1.5 knows.
const SETTINGS: [(&str, &str, Kind); 32] = [
    ("Theme", "App theme", Kind::Name(&["System", "Light", "Dark"])),
    ("ScalePercent", "Text and control size", Kind::Percent),
    ("Density", "Row spacing", Kind::Name(&["Comfortable", "Compact"])),
    ("Motion", "Animations", Kind::Name(&["System", "Reduced"])),
    ("StartPage", "Start page", Kind::Page),
    ("HiddenDestinations", "Hidden pages", Kind::Pages),
    ("StartAudioWhenSignedIn", "Start at sign-in", Kind::Flag),
    ("CloseToTrayNoticeShown", "Tray notice", Kind::Flag),
    ("WelcomeShown", "Welcome note", Kind::Flag),
    ("ConfirmQuitWhileAudioRuns", "Ask before quitting", Kind::Flag),
    ("AlwaysOnTopShortcut", "Always on top", Kind::Flag),
    ("ColorPickerShortcut", "Color picker", Kind::Flag),
    ("TextExtractorShortcut", "Text extractor", Kind::Flag),
    ("WindowZones", "Window zones", Kind::Zones),
    ("KeyRemaps", "Key remaps", Kind::Remaps),
    ("TaskbarStates", "Taskbar background", Kind::Details),
    ("TaskbarTweaks", "Taskbar details", Kind::Details),
    ("TaskbarScrollVolume", "Scroll for volume", Kind::Flag),
    // Version 1.0's taskbar settings, converted when they are read.
    ("TaskbarLook", "Taskbar background", LOOKS),
    ("TaskbarColor", "Taskbar color", Kind::Color),
    ("TaskbarLine", "Taskbar line", Kind::Flag),
    ("TaskbarMaximizedLook", "Taskbar background", LOOKS),
    ("DesktopGroups", "Desktop groups", Kind::Groups),
    ("DesktopWidgets", "Desktop widgets", Kind::Details),
    ("DesktopArrange", "Arrange the desktop", Kind::Flag),
    ("LiveWallpaper", "Video background", Kind::Video),
    ("DarkModeSchedule", "Automatic dark mode", Kind::Flag),
    ("LightFrom", "Light mode time", Kind::Time),
    ("DarkFrom", "Dark mode time", Kind::Time),
    ("Cooling", "Cooling", Kind::Details),
    // Since version 2.0.
    ("Accent", "Accent color", Kind::Accent),
    ("HideVigil", "Hidden pages", Kind::Flag),
];
const SINCE_2: [&str; 2] = ["Accent", "HideVigil"];

/// In the order of their numbers in the file.
const PAGES: [&str; 14] = [
    "MyPc",
    "Customize",
    "Audio",
    "Tools",
    "History",
    "Settings",
    "Taskbar",
    "Start",
    "Explorer",
    "Appearance",
    "Multitasking",
    "Desktop",
    "Cooling",
    "Vigil",
];
/// How many of them version 1.5 has.
const PAGES_1_5: usize = 13;

const LONGEST_PATH: usize = 1024;
// More than any setting needs, and small enough that no file can fill the settings with something else.
const LONGEST_TEXT: usize = 100;
const MOST_ENTRIES: usize = 512;
const DEEPEST: usize = 8;

fn known(name: &str) -> Option<&'static (&'static str, &'static str, Kind)> {
    SETTINGS.iter().find(|(known, ..)| *known == name)
}

fn one_of(names: &[&'static str], value: &Value) -> Option<Value> {
    let index = match value {
        Value::Number(number) => usize::try_from(number.as_u64()?).ok()?,
        Value::String(text) => names.iter().position(|name| name.eq_ignore_ascii_case(text.trim()))?,
        _ => return None,
    };
    names.get(index).map(|name| Value::from(*name))
}

/// The value as this app writes it, or `None` when it makes no sense for the setting. Paths are not looked at here.
fn clean(kind: Kind, value: &Value) -> Option<Value> {
    match kind {
        Kind::Flag => value.is_boolean().then(|| value.clone()),
        Kind::Percent => value.as_u64().map(|percent| percent.clamp(100, 200).into()),
        Kind::Name(names) => one_of(names, value),
        Kind::Page => one_of(&PAGES, value),
        Kind::Pages => {
            let mut pages: Vec<Value> = Vec::new();
            for page in value.as_array()?.iter().filter_map(|page| one_of(&PAGES, page)) {
                if !pages.contains(&page) {
                    pages.push(page);
                }
            }
            Some(pages.into())
        }
        Kind::Color => value.as_u64().filter(|color| u32::try_from(*color).is_ok()).map(Value::from),
        Kind::Zones => WindowZonesLayout::read(value).map(|layout| layout.name().into()),
        Kind::Time => value.as_str().and_then(TimeOfDay::parse).map(|time| time.to_string().into()),
        Kind::Remaps => value.as_array().and_then(|_| serde_json::to_value(KeyRemaps::read(value)).ok()),
        Kind::Details => (matches!(value, Value::Object(_) | Value::Array(_)) && harmless(value, 0)).then(|| value.clone()),
        Kind::Groups => value.as_array().map(|groups| groups.iter().filter(|group| group.is_object()).cloned().collect()),
        Kind::Video => (value.is_null() || value.is_string()).then(|| value.clone()),
        Kind::Accent => value.as_str().filter(|text| text.len() <= 32 && harmless(value, 0) && !text.is_empty()).map(Value::from),
    }
}

/// Numbers, switches and short words: nothing that could be a path, an address or a command.
fn harmless(value: &Value, depth: usize) -> bool {
    let word = |text: &str| text.chars().count() <= LONGEST_TEXT && !text.chars().any(|c| c.is_control() || r#"\/%<>|"`$&;"#.contains(c));
    match value {
        Value::String(text) => word(text),
        Value::Array(list) => depth < DEEPEST && list.len() <= MOST_ENTRIES && list.iter().all(|value| harmless(value, depth + 1)),
        Value::Object(fields) => {
            depth < DEEPEST && fields.len() <= MOST_ENTRIES && fields.iter().all(|(name, value)| word(name) && harmless(value, depth + 1))
        }
        _ => true,
    }
}

/// Version 1.5 can read the cleaned value.
fn fits_1_5(name: &str, value: &Value) -> bool {
    let page = |page: &Value| PAGES[..PAGES_1_5].iter().any(|known| page == known);
    match known(name) {
        None => false,
        Some(_) if SINCE_2.contains(&name) => false,
        Some((_, _, Kind::Page)) => page(value),
        Some((_, _, Kind::Pages)) => value.as_array().is_some_and(|pages| pages.iter().all(page)),
        Some(_) => true,
    }
}

/// A setup as it is now, ready to be saved.
#[derive(Clone, Debug)]
pub struct Setup {
    app: Object,
    newer: Object,
    windows_choices: Vec<(&'static Setting, usize)>,
    system_items: Vec<&'static SystemItem>,
}

impl Setup {
    /// Captures this PC's setup: the app settings, the Windows options Soltex set, and the De-Windows items it applied.
    /// Changes nothing. Slow, since it reads Windows: call it from a worker thread.
    pub fn capture(settings: &Object, windows: &ChangeEngine, system: Option<&SystemEngine>) -> Self {
        let (mut app, mut newer) = (Object::new(), Object::new());
        for (name, value) in settings.iter().filter(|(name, _)| !LOCAL.contains(&name.as_str())) {
            let value = known(name).map_or_else(|| Some(value.clone()), |(_, _, kind)| clean(*kind, value));
            if let Some(value) = value {
                if fits_1_5(name, &value) { &mut app } else { &mut newer }.insert(name.clone(), value);
            }
        }
        // Without a start page 1.5 can read, it opens its own.
        app.insert("SchemaVersion".into(), SCHEMA.into());
        let windows_choices = windows.undoable().into_iter().filter_map(|s| Some((s, windows.inspect(s).choice?))).collect();
        let applied = system.map(SystemEngine::inspect_all).unwrap_or_default().into_iter();
        let system_items = applied.filter(|s| s.state == SystemState::Applied && s.can_undo).map(|s| s.item).collect();
        Self { app, newer, windows_choices, system_items }
    }

    fn to_json(&self) -> Value {
        json!({
            "FormatVersion": FORMAT,
            "App": self.app,
            "AppNewer": self.newer,
            "WindowsChoices": self.windows_choices.iter().map(|(s, choice)| (s.id.to_owned(), Value::from(*choice))).collect::<Object>(),
            "SystemItems": self.system_items.iter().map(|item| item.id).collect::<Vec<_>>(),
        })
    }

    /// Writes the setup, replacing the file. Either way the answer is what to tell the person.
    pub fn save(&self, path: &Path) -> Result<String, String> {
        let text = serde_json::to_vec_pretty(&self.to_json()).map_err(std::io::Error::from);
        text.and_then(|text| write_atomic(path, &text))
            .map_err(|error| format!("The setup could not be saved: {}", crate::plain(&error)))?;
        let (options, items) = (self.windows_choices.len(), self.system_items.len());
        Ok(format!("Saved: app settings, {} and {}.", count(options, "Windows option"), count(items, "De-Windows item")))
    }
}

fn count(number: usize, what: &str) -> String {
    format!("{number} {what}{}", if number == 1 { "" } else { "s" })
}

/// Where a path from a setup leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Here,
    /// Another computer. Opening it can send the person's Windows sign-in there.
    Elsewhere,
    /// Not a full path to a file or folder, or a program on another computer.
    Unusable,
}

/// `network` tells whether a drive letter is a network drive.
fn place(path: &str, network: &dyn Fn(char) -> bool) -> Place {
    let path = path.trim().replace('/', r"\");
    let plain = |rest: &str| !rest.chars().any(|c| c.is_control() || r#"<>:"|?*"#.contains(c));
    if path.chars().count() > LONGEST_PATH {
        return Place::Unusable;
    }
    let elsewhere = |rest: &str| {
        let named = rest.split('\\').next().is_some_and(|computer| !computer.is_empty() && !matches!(computer, "." | "?"));
        if named && plain(rest) && !is_program(rest) { Place::Elsewhere } else { Place::Unusable }
    };
    if path.get(..8).is_some_and(|start| start.eq_ignore_ascii_case(r"\\?\UNC\")) {
        return elsewhere(&path[8..]);
    }
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    if let Some(rest) = path.strip_prefix(r"\\") {
        return elsewhere(rest);
    }
    let mut letters = path.chars();
    match (letters.next(), letters.next(), letters.next()) {
        (Some(drive), Some(':'), Some('\\')) if drive.is_ascii_alphabetic() && plain(letters.as_str()) => {
            if !network(drive) {
                Place::Here
            } else if is_program(path) {
                Place::Unusable
            } else {
                Place::Elsewhere
            }
        }
        _ => Place::Unusable,
    }
}

/// Opening the file runs something.
fn is_program(path: &str) -> bool {
    const PROGRAMS: [&str; 39] = [
        "appinstaller",
        "application",
        "appref-ms",
        "appx",
        "appxbundle",
        "bat",
        "chm",
        "cmd",
        "com",
        "cpl",
        "dll",
        "exe",
        "gadget",
        "hta",
        "inf",
        "jar",
        "js",
        "jse",
        "library-ms",
        "lnk",
        "msc",
        "msi",
        "msix",
        "msixbundle",
        "msp",
        "pif",
        "ps1",
        "reg",
        "scf",
        "scr",
        "search-ms",
        "settingcontent-ms",
        "sys",
        "url",
        "vb",
        "vbe",
        "vbs",
        "wsf",
        "wsh",
    ];
    // Windows ignores spaces and periods at the end of a name.
    let extension =
        path.trim_end_matches([' ', '.']).rsplit('\\').next().and_then(|name| name.rsplit_once('.')).map(|(_, e)| e.to_lowercase());
    extension.is_some_and(|extension| PROGRAMS.contains(&extension.as_str()))
}

fn is_network_drive(letter: char) -> bool {
    let root = wide(format!(r"{letter}:\"));
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

/// A setup read from a file and checked. Nothing changes until the app applies it:
///
/// 1. ask [`Self::question`], and [`Self::elsewhere_question`] when there is one;
/// 2. keep a copy of the app settings, then replace them with [`Self::settings`];
/// 3. give [`Self::windows_choices`] to [`ChangeEngine::apply_choices`], which enters them in History;
/// 4. show [`Self::finished_message`].
#[derive(Clone, Debug)]
pub struct SetupImport {
    app: Object,
    /// The file knows the settings that came with version 2.0.
    from_2: bool,
    windows_choices: Vec<(&'static Setting, usize)>,
    system_items: Vec<&'static SystemItem>,
    elsewhere: Vec<String>,
    left_out: Vec<String>,
}

impl SetupImport {
    /// Reads a setup. An error is a sentence for the person. Slow on a slow drive.
    pub fn open(path: &Path) -> Result<Self, String> {
        let read = || {
            let bytes = read_limited(path, MAXIMUM_BYTES).map_err(|error| match error.kind() {
                std::io::ErrorKind::InvalidData => "It is too large to be a saved setup.".to_owned(),
                _ => crate::plain(&error),
            })?;
            Self::read(&bytes, &is_network_drive)
        };
        read().map_err(|why| format!("That file could not be read: {why}"))
    }

    fn read(bytes: &[u8], network: &dyn Fn(char) -> bool) -> Result<Self, String> {
        const NO_SETUP: &str = "It is not a saved setup.";
        const NEWER: &str = "This setup was saved by a newer version.";
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let Ok(Value::Object(file)) = serde_json::from_slice(bytes) else { return Err(NO_SETUP.into()) };
        // Both are in every setup ever saved. Without this check any JSON file would reset the app's settings.
        let format = file.get("FormatVersion").and_then(Value::as_u64).filter(|format| *format > 0).ok_or(NO_SETUP)?;
        let app = file.get("App").and_then(Value::as_object).ok_or(NO_SETUP)?;
        if format > FORMAT || app.get("SchemaVersion").and_then(Value::as_u64).is_some_and(|schema| schema > SCHEMA) {
            return Err(NEWER.into());
        }
        let newer = file.get("AppNewer").and_then(Value::as_object);
        let mut import = Self {
            app: Object::new(),
            from_2: newer.is_some(),
            windows_choices: Vec::new(),
            system_items: Vec::new(),
            elsewhere: Vec::new(),
            left_out: Vec::new(),
        };
        import.read_app(app.iter().chain(newer.into_iter().flatten()), network);

        let mut unknown = 0;
        for (id, choice) in file.get("WindowsChoices").and_then(Value::as_object).into_iter().flatten() {
            let found = setting(id).zip(choice.as_u64().and_then(|choice| usize::try_from(choice).ok()));
            match found.filter(|(setting, choice)| *choice < setting.choices.len()) {
                Some((setting, choice)) => {
                    let swapped = format < 2 && setting.swapped_in_profile_format_2();
                    import.windows_choices.push((setting, if swapped { 1 - choice } else { choice }));
                }
                None => unknown += 1,
            }
        }
        if unknown > 0 {
            import.left_out.push(format!("{} this version doesn't have", count(unknown, "Windows option")));
        }
        let mut unknown = 0;
        for id in file.get("SystemItems").and_then(Value::as_array).into_iter().flatten() {
            match id.as_str().and_then(system_item) {
                Some(item) if import.system_items.iter().any(|known| known.id == item.id) => {}
                Some(item) => import.system_items.push(item),
                None => unknown += 1,
            }
        }
        if unknown > 0 {
            import.left_out.push(format!("{} this version doesn't have", count(unknown, "De-Windows item")));
        }
        Ok(import)
    }

    fn read_app<'a>(&mut self, settings: impl Iterator<Item = (&'a String, &'a Value)>, network: &dyn Fn(char) -> bool) {
        let mut unknown = 0;
        for (name, value) in settings.filter(|(name, _)| !LOCAL.contains(&name.as_str())) {
            let Some((_, words, kind)) = known(name) else {
                // A setting that came later. It does no harm unless it could lead somewhere.
                let plain_name = name.len() <= LONGEST_TEXT && name.bytes().all(|b| b.is_ascii_alphanumeric());
                if plain_name && harmless(value, 1) && self.app.len() < MOST_ENTRIES {
                    self.app.insert(name.clone(), value.clone());
                } else {
                    unknown += 1;
                }
                continue;
            };
            let Some(mut value) = clean(*kind, value) else {
                self.left_out.push(format!("{words}: a value this version doesn't know"));
                continue;
            };
            match kind {
                Kind::Video => {
                    let usable =
                        value.as_str().is_none_or(|path| path.trim().is_empty() || (!is_program(path) && self.usable(path, network)));
                    if !usable {
                        self.left_out.push(format!("{words}: not a video file on this PC"));
                        continue;
                    }
                }
                Kind::Groups => {
                    let unusable = self.check_groups(&mut value, network);
                    if unusable > 0 {
                        self.left_out.push(format!("{words}: {} that can't be opened", count(unusable, "item")));
                    }
                }
                _ => {}
            }
            self.app.insert(name.clone(), value);
        }
        if unknown > 0 {
            self.left_out.push(format!("{} this version doesn't know", count(unknown, "app setting")));
        }
    }

    /// Takes the paths that lead nowhere out of the groups and says how many there were.
    fn check_groups(&mut self, groups: &mut Value, network: &dyn Fn(char) -> bool) -> usize {
        let mut unusable = 0;
        let Some(groups) = groups.as_array_mut() else { return 0 };
        for group in groups {
            let mut check = |path: &Value| {
                let Some(path) = path.as_str().filter(|path| !path.trim().is_empty()) else { return false };
                let usable = self.usable(path, network);
                unusable += usize::from(!usable);
                usable
            };
            if let Some(folder) = group.get_mut("Folder")
                && !check(folder)
            {
                *folder = Value::Null;
            }
            if let Some(items) = group.get_mut("Items").and_then(Value::as_array_mut) {
                items.retain(check);
            }
        }
        unusable
    }

    /// Notes a path on another computer, so the person can be asked about it.
    fn usable(&mut self, path: &str, network: &dyn Fn(char) -> bool) -> bool {
        let place = place(path, network);
        if place == Place::Elsewhere && !self.elsewhere.iter().any(|known| known.to_lowercase() == path.to_lowercase()) {
            self.elsewhere.push(path.to_owned());
        }
        place != Place::Unusable
    }

    /// What the file has that is not taken over, each as a short phrase.
    pub fn left_out(&self) -> &[String] {
        &self.left_out
    }

    /// The Windows options to set.
    pub fn windows_choices(&self) -> &[(&'static Setting, usize)] {
        &self.windows_choices
    }

    /// De-Windows items the setup had. They need administrator rights, so the person applies them on their own page.
    pub fn system_items(&self) -> &[&'static SystemItem] {
        &self.system_items
    }

    /// Paths on other computers: network shares and network drives. The app opens these as soon as it shows them (the
    /// background plays, a group lists its folder), so keep them only when the person says so.
    pub fn elsewhere(&self) -> &[String] {
        &self.elsewhere
    }

    /// What to ask before importing.
    pub fn question(&self) -> String {
        let mut question = format!(
            "Replace this app's settings and set {}?\n\nThe Windows options can be undone in History. \
             A copy of this app's current settings is kept in the data folder.",
            count(self.windows_choices.len(), "Windows option")
        );
        if !self.left_out.is_empty() {
            const SHOWN: usize = 6;
            question.push_str("\n\nLeft out:");
            for reason in self.left_out.iter().take(SHOWN) {
                question.push_str("\n• ");
                question.push_str(reason);
            }
            if self.left_out.len() > SHOWN {
                question.push_str(&format!("\n• {} more", self.left_out.len() - SHOWN));
            }
        }
        question
    }

    /// What to ask about paths on other computers: yes keeps them, no removes them, and no is the safe default.
    pub fn elsewhere_question(&self) -> Option<String> {
        let first: String = self.elsewhere.first()?.chars().filter(|c| !c.is_control()).take(200).collect();
        let start = match self.elsewhere.len() {
            1 => "This setup uses a location that is not on this PC:".to_owned(),
            many => format!("This setup uses {many} locations that are not on this PC, such as:"),
        };
        Some(format!(
            "{start}\n{first}\n\nOpening it can send your Windows sign-in to that computer. Keep these locations?\n\n\
             Yes keeps them. No removes them from the wallpaper and desktop groups."
        ))
    }

    /// The app settings after the import. `current` gives what only this PC knows, and what the file is too old to have.
    pub fn settings(&self, current: &Object, keep_elsewhere: bool) -> Object {
        let mut next = self.app.clone();
        for (name, value) in current {
            let too_new = !self.from_2 && (known(name).is_none() || SINCE_2.contains(&name.as_str())) && !next.contains_key(name);
            // The other settings have changed, so what was reported about the old ones no longer counts.
            if name != "ReportedDrift" && (LOCAL.contains(&name.as_str()) || too_new) {
                next.insert(name.clone(), value.clone());
            }
        }
        if !keep_elsewhere {
            let stays =
                |path: &Value| !path.as_str().is_some_and(|path| self.elsewhere.iter().any(|e| e.to_lowercase() == path.to_lowercase()));
            if next.get("LiveWallpaper").is_some_and(|path| !stays(path)) {
                next.insert("LiveWallpaper".into(), Value::Null);
            }
            for group in next.get_mut("DesktopGroups").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(folder) = group.get_mut("Folder")
                    && !stays(folder)
                {
                    *folder = Value::Null;
                }
                if let Some(items) = group.get_mut("Items").and_then(Value::as_array_mut) {
                    items.retain(stays);
                }
            }
        }
        next
    }

    /// What to say afterwards. `copy` is where the previous app settings are.
    pub fn finished_message(&self, results: &[ChangeResult], copy: Option<&Path>) -> String {
        let changed = results.iter().filter(|r| r.outcome == ChangeOutcome::Applied).count();
        let failed = results.iter().filter(|r| r.failed()).count();
        let mut message = format!("Imported. {} changed", count(changed, "Windows option"));
        if failed > 0 {
            message.push_str(&format!(", {failed} not changed"));
        }
        message.push('.');
        match self.system_items.len() {
            0 => {}
            1 => message.push_str(" 1 De-Windows item needs administrator: Home › Full De-Windows."),
            items => message.push_str(&format!(" {items} De-Windows items need administrator: Home › Full De-Windows.")),
        }
        if let Some(name) = copy.and_then(Path::file_name) {
            message.push_str(&format!(" Your previous app settings are in {}.", name.to_string_lossy()));
        }
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempFolder;
    use soltex_customize::{ChangeJournal, Hive, RegistryStore, RegistryValue, settings, system_items};
    use std::collections::HashMap;
    use std::io;
    use std::sync::{Arc, Mutex};

    /// A registry in memory.
    #[derive(Default)]
    struct Memory(Mutex<HashMap<(String, String), RegistryValue>>);

    impl RegistryStore for Memory {
        fn read(&self, _hive: Hive, path: &str, name: &str) -> io::Result<RegistryValue> {
            Ok(self.0.lock().unwrap().get(&(path.to_lowercase(), name.to_lowercase())).cloned().unwrap_or_default())
        }

        fn write(&self, path: &str, name: &str, value: &RegistryValue) -> io::Result<()> {
            self.0.lock().unwrap().insert((path.to_lowercase(), name.to_lowercase()), value.clone());
            Ok(())
        }
    }

    fn engine(folder: &TempFolder) -> ChangeEngine {
        let journal = ChangeJournal::open(folder.join("journal.jsonl")).unwrap();
        ChangeEngine::new(Arc::new(Memory::default()), journal, 26100, Arc::new(|| {}))
    }

    fn object(value: Value) -> Object {
        value.as_object().unwrap().clone()
    }

    /// Drive N: is a network drive.
    fn read(file: &Value) -> Result<SetupImport, String> {
        SetupImport::read(file.to_string().as_bytes(), &|drive| drive.eq_ignore_ascii_case(&'n'))
    }

    fn app(value: Value) -> SetupImport {
        read(&json!({ "FormatVersion": 2, "App": value })).unwrap()
    }

    #[test]
    fn a_setup_comes_back_the_same() {
        let folder = TempFolder::new();
        let windows = engine(&folder);
        let switch = settings().iter().find(|s| s.is_switch && s.minimum_build == 0).unwrap();
        let other = usize::from(windows.inspect(switch).choice != Some(1));
        assert_eq!(windows.apply_choice(switch, other).outcome, ChangeOutcome::Applied);
        let choice = windows.inspect(switch).choice.unwrap();

        let mine = object(json!({
            "SchemaVersion": 1, "Theme": "Dark", "ScalePercent": 125, "StartPage": "Vigil", "Accent": "#336699", "HideVigil": true,
            "HiddenDestinations": ["Audio"], "KeyRemaps": [{ "From": 20, "To": 27 }], "LightFrom": "06:30:00", "Cooling": { "Preset": "Quiet" },
            "DesktopGroups": [{ "Id": "a", "Title": "Work: C:\\", "Folder": null, "Items": ["C:\\Notes.lnk"], "Left": 1.5 }],
            "ReportedDrift": "x", "Window": { "Left": 5 }, "Later": 7
        }));
        let setup = Setup::capture(&mine, &windows, None);
        let file = folder.join(SETUP_FILE_NAME);
        assert_eq!(setup.save(&file).unwrap(), "Saved: app settings, 1 Windows option and 0 De-Windows items.");

        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["FormatVersion"], 2);
        for name in ["StartPage", "Accent", "HideVigil", "Later"] {
            assert!(
                saved["App"].get(name).is_none() && saved["AppNewer"].get(name).is_some(),
                "version 1.5 must be able to read App: {name}"
            );
        }
        for name in ["ReportedDrift", "Window"] {
            assert!(saved["App"].get(name).is_none() && saved["AppNewer"].get(name).is_none(), "{name} is about this PC");
        }

        let import = SetupImport::open(&file).unwrap();
        assert!(import.left_out().is_empty() && import.elsewhere_question().is_none(), "{:?}", import.left_out());
        assert_eq!(import.windows_choices().iter().map(|(s, c)| (s.id, *c)).collect::<Vec<_>>(), [(switch.id, choice)]);
        let other_pc =
            object(json!({ "Theme": "Light", "Accent": "Sky", "Window": { "Left": 9 }, "ReportedDrift": "y", "Motion": "Reduced" }));
        let mut expected = mine;
        expected.remove("ReportedDrift");
        expected.remove("SchemaVersion");
        expected.insert("Window".into(), json!({ "Left": 9 }));
        assert_eq!(import.settings(&other_pc, false), expected);
        assert!(
            import.question().starts_with("Replace this app's settings and set 1 Windows option?\n\nThe Windows options can be undone")
        );

        let results = windows.apply_choices(import.windows_choices());
        let copy = folder.join("app-settings-v1.before-import.json");
        assert_eq!(
            import.finished_message(&results, Some(&copy)),
            "Imported. 0 Windows options changed. Your previous app settings are in app-settings-v1.before-import.json."
        );
    }

    #[test]
    fn a_setup_from_1_5_keeps_what_it_could_not_know() {
        let system = system_items()[0].id;
        let swapped = settings().iter().find(|s| s.swapped_in_profile_format_2()).unwrap();
        let normal = settings().iter().find(|s| !s.swapped_in_profile_format_2() && s.choices.len() > 1).unwrap();
        let mut file = json!({
            "FormatVersion": 1,
            "App": { "SchemaVersion": 1, "Theme": "dark", "Density": 1, "TaskbarLook": "Acrylic", "TaskbarColor": 1711276032_u32, "ReportedDrift": null },
            "WindowsChoices": { swapped.id: 0, normal.id: 1, "gone": 1 },
            "SystemItems": [system, system, "gone", 4]
        });
        let import = read(&file).unwrap();
        let choice = |import: &SetupImport, id| import.windows_choices().iter().find(|(s, _)| s.id == id).map(|(_, choice)| *choice);
        assert_eq!((choice(&import, swapped.id), choice(&import, normal.id)), (Some(1), Some(1)));
        assert_eq!(import.system_items().len(), 1);
        assert_eq!(import.left_out(), ["1 Windows option this version doesn't have", "2 De-Windows items this version doesn't have"]);
        assert!(import.finished_message(&[], None).ends_with("1 De-Windows item needs administrator: Home › Full De-Windows."));

        let current = object(json!({ "Accent": "Sky", "HideVigil": true, "Motion": "Reduced", "Later": 1, "ReportedDrift": "x" }));
        let next = import.settings(&current, false);
        assert_eq!((&next["Theme"], &next["Density"], &next["TaskbarLook"]), (&json!("Dark"), &json!("Compact"), &json!("Acrylic")));
        assert_eq!((&next["Accent"], &next["HideVigil"], &next["Later"]), (&json!("Sky"), &json!(true), &json!(1)));
        assert!(!next.contains_key("Motion") && !next.contains_key("ReportedDrift"), "the file replaces what it could have had");

        file["FormatVersion"] = json!(2);
        assert_eq!(choice(&read(&file).unwrap(), swapped.id), Some(0));
    }

    #[test]
    fn files_that_are_no_setup_are_refused() {
        for text in ["", "{", "[]", "null", "{}", r#"{"App":{}}"#, r#"{"FormatVersion":0,"App":{}}"#, r#"{"FormatVersion":2,"App":null}"#] {
            assert_eq!(SetupImport::read(text.as_bytes(), &|_| false).unwrap_err(), "It is not a saved setup.", "{text}");
        }
        for file in [json!({ "FormatVersion": 3, "App": {} }), json!({ "FormatVersion": 2, "App": { "SchemaVersion": 2 } })] {
            assert_eq!(read(&file).unwrap_err(), "This setup was saved by a newer version.");
        }
        assert!(SetupImport::read(b"\xEF\xBB\xBF{\"FormatVersion\":2,\"App\":{}}", &|_| false).is_ok());

        let folder = TempFolder::new();
        let large = folder.join("large.json");
        std::fs::File::create(&large).unwrap().set_len(MAXIMUM_BYTES + 1).unwrap();
        assert_eq!(SetupImport::open(&large).unwrap_err(), "That file could not be read: It is too large to be a saved setup.");
        assert!(SetupImport::open(&folder.join("none.json")).unwrap_err().starts_with("That file could not be read: "));
    }

    #[test]
    fn values_of_the_wrong_kind_are_left_out() {
        let import = app(json!({
            "Theme": "Neon", "ScalePercent": 900, "AlwaysOnTopShortcut": "yes", "WindowZones": 3, "LightFrom": "26:00:00",
            "StartPage": 4, "HiddenDestinations": ["audio", "Nowhere", "Audio"], "KeyRemaps": [{ "From": 65, "To": 0 }, { "From": 20, "To": 0 }],
            "Cooling": { "Command": "C:\\Tools\\run.exe" }, "TaskbarTweaks": { "corners": "round" }, "Accent": "%TEMP%",
            "Evil": "\\\\server\\share", "Bad name!": 1, "Later": { "On": true }
        }));
        let next = import.settings(&Object::new(), false);
        assert_eq!(
            Value::Object(next),
            json!({
                "ScalePercent": 200, "WindowZones": "Grid", "StartPage": "History", "HiddenDestinations": ["Audio"],
                "KeyRemaps": [{ "From": 20, "To": 0 }], "TaskbarTweaks": { "corners": "round" }, "Later": { "On": true }
            })
        );
        let left = import.left_out();
        assert_eq!(left.len(), 6, "{left:?}");
        assert!(left.contains(&"App theme: a value this version doesn't know".to_owned()));
        assert!(left.contains(&"2 app settings this version doesn't know".to_owned()));
        let question = import.question();
        assert!(question.contains("\n\nLeft out:\n• ") && !question.contains("server"), "{question}");
        let deep = (0..20).fold(json!(1), |inner, _| json!([inner]));
        assert_eq!(app(json!({ "Later": deep, "DesktopWidgets": vec![1; 600] })).left_out().len(), 2);
    }

    #[test]
    fn paths_must_lead_to_a_file() {
        let place = |path: &str| place(path, &|drive| drive.eq_ignore_ascii_case(&'n'));
        for path in
            [r"C:\Videos\sea.mp4", "c:/Videos/sea.mp4", r"\\?\C:\Videos\sea.mp4", r"D:\", r"C:\Apps\Editor.lnk", r"C:\Grüße, 1 & 2.txt"]
        {
            assert_eq!(place(path), Place::Here, "{path}");
        }
        for path in [r"\\server\share\sea.mp4", "//server/share", r"\\?\UNC\server\share", r"\\?\unc\server\share", r"N:\Films"] {
            assert_eq!(place(path), Place::Elsewhere, "{path}");
        }
        for path in [
            "",
            "  ",
            "sea.mp4",
            r"..\sea.mp4",
            r"\Windows",
            "C:",
            "C:sea.mp4",
            "https://example.com/x",
            "shell:startup",
            "ms-settings:display",
            r"\\.\pipe\x",
            r"\\.\C:\x",
            r"\\?\GLOBALROOT\Device\x",
            r"\\",
            r"C:\x.txt:stream",
            r#""C:\x.exe" /run"#,
            "C:\\a\nb",
            r"C:\*.txt",
            r"%windir%\x",
            r"\\server\share\tool.exe",
            r"N:\tool.cmd",
            r"\\server\share\tool.EXE. ",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ] {
            assert_eq!(place(path), Place::Unusable, "{path:?}");
        }
        assert_eq!(place(&format!(r"C:\{}", "x".repeat(1100))), Place::Unusable);
    }

    #[test]
    fn places_on_other_computers_stay_only_when_wanted() {
        let import = app(json!({
            "LiveWallpaper": r"\\server\share\sea.mp4",
            "DesktopGroups": [
                { "Id": "a", "Folder": "N:\\Films", "Items": [] },
                { "Id": "b", "Folder": null, "Items": ["C:\\a.txt", "\\\\SERVER\\share\\SEA.mp4", "\\\\server\\share\\run.exe", "calc.exe", 7, ""] },
                "x"
            ]
        }));
        assert_eq!(import.elsewhere(), [r"N:\Films", r"\\SERVER\share\SEA.mp4"], "the same place counts once");
        assert_eq!(import.left_out(), ["Desktop groups: 2 items that can't be opened"]);
        let question = import.elsewhere_question().unwrap();
        assert!(question.starts_with("This setup uses 2 locations that are not on this PC, such as:\nN:\\Films\n"), "{question}");

        let kept = import.settings(&Object::new(), true);
        assert_eq!(kept["DesktopGroups"][1]["Items"], json!([r"C:\a.txt", r"\\SERVER\share\SEA.mp4"]));
        assert_eq!(kept["LiveWallpaper"], r"\\server\share\sea.mp4");
        let safe = import.settings(&Object::new(), false);
        assert_eq!(
            safe["DesktopGroups"],
            json!([{ "Id": "a", "Folder": null, "Items": [] }, { "Id": "b", "Folder": null, "Items": [r"C:\a.txt"] }])
        );
        assert_eq!(safe["LiveWallpaper"], Value::Null);

        let one = app(json!({ "LiveWallpaper": "N:\\sea.mp4" })).elsewhere_question().unwrap();
        assert!(one.starts_with("This setup uses a location that is not on this PC:\nN:\\sea.mp4\n\nOpening it can send"));
        let program = app(json!({ "LiveWallpaper": r"C:\Windows\notepad.exe" }));
        assert_eq!(program.left_out(), ["Video background: not a video file on this PC"]);
        assert!(!program.settings(&Object::new(), true).contains_key("LiveWallpaper"));
        assert!(app(json!({ "LiveWallpaper": null })).left_out().is_empty());
    }

    #[test]
    fn every_setting_is_known_once() {
        for (index, (name, words, _)) in SETTINGS.iter().enumerate() {
            assert!(SETTINGS[..index].iter().all(|(other, ..)| other != name) && !words.is_empty() && !LOCAL.contains(name), "{name}");
        }
        assert!(SINCE_2.iter().all(|name| known(name).is_some()));
    }
}
