//! Every change Soltex makes to Windows settings.
//!
//! * [`settings`] is the catalogue of per-user settings, [`Page`] says which rows go on which page, and
//!   [`ChangeEngine`] reads, changes and undoes them. Every value is journalled before it is written.
//! * [`system_items`] is the administrator catalogue (Full De-Windows). [`SystemChanges`] shows its state and starts the
//!   elevated helper, which is [`run_system_request`].
//! * [`DriftWatcher`] notices settings that are different again since Soltex set them.
//!
//! Nothing here turns off Defender, the firewall, Windows Update, UAC, Secure Boot or driver signing: see [`guard`].

mod catalog;
mod com;
mod drift;
mod engine;
mod explorer;
pub mod guard;
mod journal;
mod notify;
mod pages;
mod protected;
mod registry;
mod system_catalog;
mod system_client;
mod system_engine;
mod system_helper;
mod system_host;
#[cfg(test)]
mod testing;
mod timestamp;
mod tweaks;
mod value;
mod windows_info;

pub use catalog::{Choice, Group, PolicyHint, Setting, TakesEffect, Target, setting, settings};
pub use drift::{DriftMemory, DriftReport, DriftSnapshot, DriftWatcher, PutBack, normalize_ids, set_by_schedule};
pub use engine::{
    BLOCKED_BY_WINDOWS, ChangeEngine, ChangeOutcome, ChangeResult, HistoryEntry, ProfileState, SettingState, UndoOutcome, UndoResult,
};
pub use explorer::{RESTART_FAILED, RestartReminder, restart_explorer};
pub use journal::{ChangeJournal, JournalKind, JournalRecord, OperationId};
pub use notify::notify_windows;
pub use pages::{Page, Panel, Section};
pub use registry::{RegistryStore, WindowsRegistry};
pub use soltex_win::registry::Hive;
pub use system_catalog::{App, Blocked, SystemAction, SystemArea, SystemItem, system_item, system_items};
pub use system_client::{SystemAct, SystemChanges, SystemResponse, state_summary};
pub use system_engine::{HostResult, SystemEngine, SystemHost, SystemItemStatus, SystemResult, SystemState};
pub use system_helper::{SYSTEM_ARGUMENT, is_system_request, run_system_request};
pub use system_host::WindowsSystemHost;
pub use value::RegistryValue;
pub use windows_info::{PolicyFinding, protection_policies, windows_build, windows_description};
