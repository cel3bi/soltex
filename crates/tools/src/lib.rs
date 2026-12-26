//! The everyday tools and the small personalisation services. No pages: the app draws those.
//!
//! * [`ToolsService`] runs what works outside the app's window: the shortcuts for always on top, the color picker and the
//!   text extractor, window zones, key remapping and keep awake.
//! * [`DarkModeSchedule`] switches Windows between light and dark by the time of day.
//! * [`BatchRename`] is the state behind a rename page; [`plan_rename`], [`rename`] and [`undo_rename`] do the work.
//! * [`StartupApps`], [`start_folders`] and [`pointer_schemes`] read and change single Windows settings.
//! * [`Setup`] and [`SetupImport`] export and import everything the app has set.
//!
//! Nothing here blocks unless its description says it is slow.

mod clipboard;
mod dark_mode;
pub mod keys;
mod ocr;
mod overlay;
mod paint;
mod picker;
mod picker_view;
mod pin;
mod pointers;
mod profile;
mod remap;
mod rename;
mod rename_job;
mod screen;
mod service;
mod settings;
mod start_folders;
mod startup;
#[cfg(test)]
mod testing;
mod zones;

use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub use dark_mode::{DarkModeSchedule, DarkModeSnapshot, ThemeSwitch, WindowsTheme};
pub use paint::DEFAULT_ACCENT;
pub use pointers::{DEFAULT_POINTERS, apply_pointers, current_pointers, pointer_label, pointer_schemes};
pub use profile::{BEFORE_IMPORT_SUFFIX, SETUP_FILE_NAME, Setup, SetupImport};
pub use rename::{RenameItem, RenameRule, RenameSource, Renamed, apply as rename, folder_items, plan as plan_rename, undo as undo_rename};
pub use rename_job::{BatchRename, RenameSnapshot};
pub use service::{ToolsCallbacks, ToolsService, ToolsSnapshot};
pub use settings::{DarkModeSettings, KeyRemap, KeyRemaps, TimeOfDay, ToolsSettings, WindowZonesLayout};
pub use start_folders::{StartFolder, show_start_folder, start_folders};
pub use startup::{StartupApp, StartupApps, StartupSource};
pub use zones::{Area, zones};

/// The data is whole even after a panic: nothing here leaves it half changed.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Windows' own sentence for an error, without the number.
pub(crate) fn plain(error: &io::Error) -> String {
    let text = error.to_string();
    text.rfind(" (os error ").map_or(text.as_str(), |end| &text[..end]).trim().to_owned()
}
