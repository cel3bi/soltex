//! SteelSeries Sonar, when it is installed: its channels, their devices, and the apps in them.
//!
//! Sonar is another program with a small web service of its own on this PC. Soltex only talks to the one belonging to
//! the installed program, never starts or installs it, and asks nothing while no one looks.

mod automatic;
mod client;
mod discovery;
mod http;
#[cfg(any(test, feature = "testing"))]
pub mod pretend;
mod protocol;
mod service;
mod settings;
mod view;

pub(crate) use client::{NOT_SWITCHED, UNKNOWN_DEVICE};
pub use client::{SonarApi, SonarPc, SonarRoute};
pub use discovery::is_installed;
pub use protocol::{ChannelId, ChatMix, ChatMixState, SonarChannel, SonarDevice, SonarSession, SonarSnapshot};
pub use service::{Sonar, SonarService, SonarState};
pub use settings::{AutomaticOutput, KnownOutput, PriorityRow, SonarPreferences, needs_background};
pub use view::SonarApp;

#[cfg(test)]
pub(crate) mod tests;
