//! Programs Windows starts at sign-in, with the same switch Task Manager uses: a program that is turned off is never
//! removed and can be turned on again.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use soltex_win::registry::{self, Hive, Value};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_CommonStartup, FOLDERID_Startup, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::GUID;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// What 32-bit installers write for every user.
const RUN_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
/// What is said when Windows or an entry's owner keeps the app from changing it.
const NEEDS_ADMINISTRATOR: &str = "Apps that start for every user need administrator rights; use Task Manager.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartupSource {
    UserRun,
    MachineRun,
    UserFolder,
    MachineFolder,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupApp {
    pub name: String,
    /// The command, or the file in the Startup folder.
    pub command: String,
    pub source: StartupSource,
    pub enabled: bool,
    /// The value that holds its on/off state.
    approved: String,
}

impl StartupApp {
    /// Entries for every user need administrator rights to change; Task Manager can.
    pub fn can_change(&self) -> bool {
        matches!(self.source, StartupSource::UserRun | StartupSource::UserFolder)
    }

    /// The line under its name.
    pub fn note(&self) -> &'static str {
        if self.can_change() { "Only for you" } else { "For every user · change it in Task Manager" }
    }
}

/// A place in the registry that has the same keys below it as a hive.
struct Root {
    hive: Hive,
    prefix: String,
}

impl Root {
    fn key(&self, path: &str) -> String {
        format!("{}{path}", self.prefix)
    }
}

pub struct StartupApps {
    user: Root,
    machine: Root,
    user_folder: Option<PathBuf>,
    machine_folder: Option<PathBuf>,
}

impl Default for StartupApps {
    /// This PC's.
    fn default() -> Self {
        let root = |hive| Root { hive, prefix: String::new() };
        Self {
            user: root(Hive::CurrentUser),
            machine: root(Hive::LocalMachine),
            user_folder: known_folder(&FOLDERID_Startup),
            machine_folder: known_folder(&FOLDERID_CommonStartup),
        }
    }
}

impl StartupApps {
    /// Every entry, by name. A place that can't be read counts as empty.
    pub fn list(&self) -> Vec<StartupApp> {
        let mut apps = Vec::new();
        for (root, run, approved, source) in [
            (&self.user, RUN, "Run", StartupSource::UserRun),
            (&self.machine, RUN, "Run", StartupSource::MachineRun),
            (&self.machine, RUN_32, "Run32", StartupSource::MachineRun),
        ] {
            let key = root.key(run);
            for name in registry::value_names(root.hive, &key).unwrap_or_default() {
                let Some(command) = registry::read_text(root.hive, &key, &name).filter(|_| !name.is_empty()) else { continue };
                let same = |app: &StartupApp| app.source == source && eq(&app.name, &name) && eq(&app.command, &command);
                if !apps.iter().any(same) {
                    let enabled = is_enabled(root, approved, &name);
                    apps.push(StartupApp { approved: name.clone(), name, command, source, enabled });
                }
            }
        }
        for (root, folder, source) in [
            (&self.user, &self.user_folder, StartupSource::UserFolder),
            (&self.machine, &self.machine_folder, StartupSource::MachineFolder),
        ] {
            for file in folder.as_deref().map(files).unwrap_or_default() {
                let text = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
                let approved = text(file.file_name());
                if !eq(&approved, "desktop.ini") {
                    let enabled = is_enabled(root, "StartupFolder", &approved);
                    apps.push(StartupApp {
                        name: text(file.file_stem()),
                        command: file.to_string_lossy().into_owned(),
                        source,
                        enabled,
                        approved,
                    });
                }
            }
        }
        apps.sort_by_key(|app| app.name.to_lowercase());
        apps
    }

    /// Turns an app on or off at sign-in. An error is a sentence for the person.
    pub fn set_enabled(&self, app: &StartupApp, enabled: bool) -> Result<(), String> {
        if !app.can_change() {
            return Err(NEEDS_ADMINISTRATOR.into());
        }
        let list = if app.source == StartupSource::UserFolder { "StartupFolder" } else { "Run" };
        // Task Manager's format: on or off, then when it was turned off.
        let mut state = [0_u8; 12];
        state[0] = if enabled { 0x02 } else { 0x03 };
        if !enabled {
            state[4..].copy_from_slice(&file_time(SystemTime::now()).to_le_bytes());
        }
        let key = self.user.key(&format!(r"{APPROVED}\{list}"));
        registry::write(self.user.hive, &key, &app.approved, &Value::Binary(state.into()))
            .map_err(|error| format!("{}: {}", app.name, crate::plain(&error)))
    }
}

fn eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The first byte's low bit means turned off.
fn is_enabled(root: &Root, list: &str, name: &str) -> bool {
    let state = registry::read(root.hive, &root.key(&format!(r"{APPROVED}\{list}")), name);
    !matches!(state, Ok(Some(Value::Binary(state))) if state.first().is_some_and(|first| first & 1 == 1))
}

fn files(folder: &Path) -> Vec<PathBuf> {
    let list = || -> io::Result<Vec<PathBuf>> {
        Ok(std::fs::read_dir(folder)?
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_dir()))
            .map(|e| e.path())
            .collect())
    };
    list().unwrap_or_default()
}

/// 100-nanosecond steps since 1601.
fn file_time(at: SystemTime) -> u64 {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() / 100;
    u64::try_from(since).unwrap_or(0) + 116_444_736_000_000_000
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(text.0.cast()));
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{RegistrySandbox, TempFolder};

    fn apps(sandbox: &RegistrySandbox, folder: Option<PathBuf>) -> StartupApps {
        let root = |name| Root { hive: Hive::CurrentUser, prefix: sandbox.key(name) + r"\" };
        StartupApps { user: root("user"), machine: root("machine"), user_folder: folder, machine_folder: None }
    }

    fn run(root: &Root, key: &str, name: &str, command: &str) {
        registry::write(root.hive, &root.key(key), name, &Value::Text(command.into())).unwrap();
    }

    fn find(apps: &StartupApps, name: &str) -> StartupApp {
        apps.list().into_iter().find(|app| app.name == name).unwrap()
    }

    #[test]
    fn lists_every_source_and_switches_the_users_own() {
        let (sandbox, folder) = (RegistrySandbox::new(), TempFolder::new());
        folder.file("Notes.lnk");
        folder.file("Desktop.ini");
        std::fs::create_dir(folder.join("Programs")).unwrap();
        let apps = apps(&sandbox, Some(folder.path().into()));
        run(&apps.user, RUN, "Chat", "\"C:\\Chat\\chat.exe\" --tray");
        run(&apps.machine, RUN, "driver panel", r"C:\Driver\panel.exe");
        let list = apps.list();
        assert_eq!(list.iter().map(|app| app.name.as_str()).collect::<Vec<_>>(), ["Chat", "driver panel", "Notes"]);
        assert!(list.iter().all(|app| app.enabled));
        assert_eq!(list.iter().map(StartupApp::can_change).collect::<Vec<_>>(), [true, false, true]);

        apps.set_enabled(&list[0], false).unwrap();
        apps.set_enabled(&list[2], false).unwrap();
        assert_eq!(apps.list().iter().map(|app| app.enabled).collect::<Vec<_>>(), [false, true, false]);
        let state = registry::read(Hive::CurrentUser, &apps.user.key(&format!(r"{APPROVED}\StartupFolder")), "Notes.lnk").unwrap();
        assert!(matches!(state, Some(Value::Binary(state)) if state.len() == 12 && state[0] == 0x03 && state[11] == 0x01));

        apps.set_enabled(&list[0], true).unwrap();
        assert!(find(&apps, "Chat").enabled);
        assert!(registry::read_text(Hive::CurrentUser, &apps.user.key(RUN), "Chat").is_some(), "the app's own entry stays");
        assert_eq!(apps.set_enabled(&list[1], false).unwrap_err(), NEEDS_ADMINISTRATOR);
        assert!(find(&apps, "driver panel").enabled);
    }

    #[test]
    fn entries_of_32_bit_installers_count_once() {
        let sandbox = RegistrySandbox::new();
        let apps = apps(&sandbox, None);
        run(&apps.machine, RUN, "Driver panel", r"C:\Driver\panel.exe");
        run(&apps.machine, RUN_32, "Driver panel", r"C:\Driver\panel.exe");
        run(&apps.machine, RUN_32, "Updater", "\"C:\\Updater\\update.exe\" /background");
        let off = Value::Binary(vec![3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        registry::write(Hive::CurrentUser, &apps.machine.key(&format!(r"{APPROVED}\Run32")), "Updater", &off).unwrap();
        assert_eq!(apps.list().len(), 2);
        let updater = find(&apps, "Updater");
        assert!(!updater.enabled && !updater.can_change() && updater.source == StartupSource::MachineRun);
        assert!(find(&apps, "Driver panel").enabled);
    }

    #[test]
    fn reading_this_pc_is_harmless() {
        let apps = StartupApps::default();
        assert!(apps.user_folder.is_some());
        assert!(apps.list().iter().all(|app| !app.name.is_empty()));
        assert_eq!(file_time(UNIX_EPOCH), 116_444_736_000_000_000);
    }
}
