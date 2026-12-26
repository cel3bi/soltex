//! What the audio thread needs from Windows, as traits, so everything above them is tested without a sound card.

use std::collections::HashSet;
use std::sync::Mutex;

use crate::devices::{DeviceState, Direction, Role};
use crate::error::Result;
use crate::worker::{Queue, lock};

/// A device as Windows lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundDevice {
    pub id: String,
    /// The name Windows shows, not cleaned yet. Empty when it can't be read.
    pub name: String,
    pub state: DeviceState,
    pub bus: Option<String>,
    pub form: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub devices: Vec<FoundDevice>,
    /// Devices that are there but couldn't be read.
    pub unreadable: usize,
    /// More devices exist than are ever listed.
    pub cut_short: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub volume: f32,
    pub muted: bool,
}

/// All of Windows' audio, used from one thread only. Reading never changes anything.
pub trait CoreAudio {
    /// Starts reporting changes to `events`.
    fn listen(&mut self, events: &std::sync::Arc<Events>) -> Result<()>;
    fn devices(&mut self, direction: Direction) -> Result<Found>;
    fn default_device(&mut self, direction: Direction, role: Role) -> Result<Option<String>>;
    fn set_default_device(&mut self, id: &str, role: Role) -> Result<()>;
    fn level(&mut self, id: &str) -> Result<Level>;
    fn set_volume(&mut self, id: &str, volume: f32) -> Result<()>;
    fn set_muted(&mut self, id: &str, muted: bool) -> Result<()>;
    /// Reports volume and mute changes of exactly these devices from now on.
    fn watch_levels(&mut self, ids: &[&str]);
    fn open_meter(&mut self, id: &str) -> Result<Box<dyn Meter>>;
    /// The app sessions on one playback device, at most `most` of them. Also whether there were more.
    fn sessions(&mut self, device_id: &str, most: usize) -> Result<(Vec<Box<dyn SessionHandle>>, bool)>;
    /// Who a process is right now; `None` when it is gone or can't be looked at.
    fn process(&mut self, id: u32) -> Option<Process>;
}

pub trait Meter {
    /// The loudest sample since the last look, from 0 to 1.
    fn peak(&mut self) -> Result<f32>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Inactive,
    Active,
    Expired,
}

/// The parts of a session that identify it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionIdentity {
    pub instance_id: String,
    pub process_id: u32,
    /// The session belongs to one process, not to several at once.
    pub single_process: bool,
    pub is_system_sounds: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionLevel {
    pub state: SessionState,
    pub volume: f32,
    pub muted: bool,
    pub peak: Option<f32>,
}

pub trait SessionHandle {
    fn identity(&self) -> Result<SessionIdentity>;
    fn display_name(&self) -> Option<String>;
    fn icon_path(&self) -> Option<String>;
    fn level(&self) -> Result<SessionLevel>;
    fn set_volume(&self, volume: f32) -> Result<()>;
    fn set_muted(&self, muted: bool) -> Result<()>;
}

/// A process together with its start time, so a reused process id is never taken for the same app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Process {
    /// Start time in 100 ns steps since 1601, as Windows counts it.
    pub started: u64,
    pub path: Option<String>,
    /// The product name in the program file ("Google Chrome").
    pub description: Option<String>,
}

/// Changes Windows reported since the audio thread last looked. Safe to call from any thread, and cheap: some vendor
/// software sends dozens of notifications a second.
pub struct Events {
    changes: Mutex<Changes>,
    wake: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
pub(crate) struct Changes {
    /// Devices, names, states or defaults changed.
    pub devices: bool,
    /// Devices whose stream or connection changed, so an open meter on them is worthless.
    pub reconnected: HashSet<String>,
    /// Devices whose volume or mute changed.
    pub levels: HashSet<String>,
}

impl Events {
    pub(crate) fn new<C: Send + 'static>(queue: std::sync::Arc<Queue<C>>) -> Self {
        Self { changes: Mutex::default(), wake: Box::new(move || queue.nudge()) }
    }

    /// A device's name or a Windows default changed.
    pub fn devices_changed(&self) {
        lock(&self.changes).devices = true;
        (self.wake)();
    }

    /// A device came, went, or changed its format.
    pub fn device_reconnected(&self, id: &str) {
        let mut changes = lock(&self.changes);
        changes.devices = true;
        if !changes.reconnected.contains(id) {
            changes.reconnected.insert(id.to_owned());
        }
        drop(changes);
        (self.wake)();
    }

    pub fn level_changed(&self, id: &str) {
        let mut changes = lock(&self.changes);
        if changes.levels.contains(id) {
            return;
        }
        changes.levels.insert(id.to_owned());
        drop(changes);
        (self.wake)();
    }

    pub(crate) fn take(&self) -> Changes {
        std::mem::take(&mut lock(&self.changes))
    }
}
