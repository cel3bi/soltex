//! What the app knows about this PC: its readings, its protection, Windows Update and remote help.
//!
//! * [`Monitor`] measures the processor, memory, storage, network and busiest apps, only while somebody holds a [`Watch`].
//! * [`Security`] follows Windows' own protection, runs Microsoft Defender's scans, checks files put in the imports
//!   folder, and keeps the quarantine and the activity log.
//! * [`RustDesk`] is a RustDesk already on this PC, checked before every start.
//! * [`check_for_updates`] asks Windows Update what is waiting.
//!
//! Protection is only ever read, or asked to scan or update itself. Nothing here can turn any of it off, weaken it or
//! add an exclusion: [`Security`] has no such call, and Defender is reached through a fixed list of three requests.

mod assess;
mod audit;
mod com;
mod crypto;
mod defender;
mod events;
mod facts;
mod imports;
mod library;
mod monitor;
mod outcome;
mod paths;
mod protection;
mod quarantine;
mod readings;
mod remote_help;
mod security;
mod security_center;
mod signature;
mod stamp;
mod store;
#[cfg(test)]
mod testing;
mod windows_update;
mod wmi;
mod worker;

pub use assess::{FileCheck, Verdict};
pub use defender::{DefenderStatus, Health};
pub use events::DefenderEvent;
pub use facts::{PcFacts, bytes_text, network_line, pc_facts, rate_text, uptime, uptime_text};
pub use monitor::{Detail, HISTORY, History, Monitor, Watch};
pub use outcome::{Cancel, Error, Notice, Report, Severity};
pub use protection::{Issue, ProtectionReport, ProtectionSnapshot, ProtectionState};
pub use quarantine::{ItemId, QuarantineEntry};
pub use readings::{Memory, Network, Process, Readings, Storage};
pub use remote_help::{PeerId, RustDesk, remote_help_status};
pub use security::Security;
pub use security_center::WindowsHealth;
pub use windows_update::{check_for_updates, updates_text};
