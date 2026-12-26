//! Drives the coolers and tells the Cooling page what they do.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::board::{BoardReading, lock};
use crate::clock::{Clock, SystemClock};
use crate::conflicts::{CoolingConflict, CoolingConflicts, WindowsConflicts};
use crate::engine::Engine;
use crate::fan_controller::FanKind;
use crate::graphics::{GraphicsCardReading, GraphicsCardSensor, NvidiaSensor};
use crate::hid::{HidBus, WindowsHidBus};
use crate::overlapped::Event;
use crate::pipe::{BoardLink, BoardPipeClient, HelperState, OnlyLooks};
use crate::settings::CoolingSettings;

/// Whether Soltex is driving a device, and how.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlState {
    /// Control isn't turned on; Soltex only reads.
    #[default]
    Off,
    /// Control is on, but another program sets the device, so Soltex only reads until that is turned off.
    Waiting,
    /// The device follows the user's curves.
    Following,
    /// A sensor failed or a pump stopped, so the device runs at 100%.
    FullSpeed,
    /// The device didn't take what Soltex sent.
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KrakenReading {
    pub name: String,
    pub firmware: String,
    pub coolant: Option<f64>,
    pub pump_rpm: i32,
    pub pump_duty: i32,
    pub fan_rpm: i32,
    pub fan_duty: i32,
    pub state: ControlState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FanReading {
    pub kind: FanKind,
    pub rpm: i32,
    pub duty: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FanControllerReading {
    pub name: String,
    pub firmware: String,
    /// Fan 1, 2 and 3.
    pub fans: [FanReading; 3],
    pub state: ControlState,
    /// The temperature the case fans follow.
    pub source_temperature: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemSeverity {
    Caution,
    Critical,
}

/// Something the user should know, in plain words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoolingProblem {
    pub severity: ProblemSeverity,
    pub message: String,
}

/// The cooling helper (motherboard headers and the processor temperature): whether it runs, and its reading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardView {
    pub state: HelperState,
    pub reading: Option<BoardReading>,
}

/// Everything the Cooling page shows, at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoolingSnapshot {
    /// False until the devices were looked for.
    pub searched: bool,
    pub kraken: Option<KrakenReading>,
    pub fan_controller: Option<FanControllerReading>,
    pub graphics_card: Option<GraphicsCardReading>,
    pub conflicts: Vec<CoolingConflict>,
    pub problems: Vec<CoolingProblem>,
    pub board: BoardView,
}

/// What the service reaches the PC through.
pub struct CoolingParts {
    pub bus: Box<dyn HidBus>,
    pub graphics: Box<dyn GraphicsCardSensor>,
    pub conflicts: Arc<dyn CoolingConflicts>,
    pub board: Box<dyn BoardLink>,
    pub clock: Arc<dyn Clock>,
}

impl CoolingParts {
    /// The real devices.
    pub fn windows() -> Self {
        Self {
            bus: Box::new(WindowsHidBus),
            graphics: Box::new(NvidiaSensor::default()),
            conflicts: Arc::new(WindowsConflicts::default()),
            board: Box::new(BoardPipeClient::default()),
            clock: Arc::new(SystemClock::default()),
        }
    }

    /// The real devices, for a second copy of Soltex: with settings that [`CoolingSettings::only_read`] it drives nothing,
    /// and never tells the helper to stop.
    pub fn windows_only_read() -> Self {
        Self { board: Box::new(OnlyLooks(Box::new(BoardPipeClient::default()))), ..Self::windows() }
    }
}

/// What the page and the settings ask of the next step.
#[derive(Clone, Debug, Default)]
pub(crate) struct Orders {
    pub settings: CoolingSettings,
    /// The Cooling page is open: read every second even when nothing is controlled.
    pub watching: bool,
    /// Look for other programs now.
    pub look_for_conflicts: bool,
    /// Hand the helper its config again.
    pub refresh_board: bool,
    /// The settings changed since the last step, so a cooler Soltex gave up on is tried again.
    pub try_again: bool,
}

struct Shared {
    orders: Mutex<(Orders, bool)>,
    woken: Condvar,
    stop: Event,
    snapshot: Mutex<CoolingSnapshot>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn order(&self, change: impl FnOnce(&mut Orders)) {
        let mut orders = lock(&self.orders);
        change(&mut orders.0);
        orders.1 = true;
        self.woken.notify_all();
    }

    fn take_orders(&self) -> Orders {
        let mut orders = lock(&self.orders);
        orders.1 = false;
        let taken = orders.0.clone();
        (orders.0.look_for_conflicts, orders.0.refresh_board, orders.0.try_again) = (false, false, false);
        taken
    }

    /// Until something is ordered, or `pause` passed.
    fn rest(&self, pause: Option<Duration>) {
        let orders = lock(&self.orders);
        let asleep = |orders: &mut (Orders, bool)| !orders.1 && !self.stop.is_set();
        match pause {
            Some(pause) => drop(self.woken.wait_timeout_while(orders, pause, asleep).unwrap_or_else(PoisonError::into_inner)),
            None => drop(self.woken.wait_while(orders, asleep).unwrap_or_else(PoisonError::into_inner)),
        }
    }
}

/// Drives the coolers on a thread of its own. The Kraken gets its curves stored once (and again after it was unplugged,
/// lost power or was changed by something else); the case fans are followed live with hysteresis; the motherboard headers
/// are left to the helper. It does nothing while no device is controlled and the page is closed.
///
/// Dropping it leaves the case fans at [`CoolingSettings::case_fans_when_closed`] when Soltex drove them, and closes the
/// devices. The Kraken keeps its stored curves on its own.
pub struct CoolingService {
    shared: Arc<Shared>,
    conflicts: Arc<dyn CoolingConflicts>,
    thread: Option<JoinHandle<()>>,
}

impl CoolingService {
    /// `changed` is called on the service's thread after every step; it should only wake the page.
    pub fn start(parts: CoolingParts, settings: CoolingSettings, changed: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        let orders = Orders { settings: settings.normalize(), ..Orders::default() };
        let shared = Arc::new(Shared {
            orders: Mutex::new((orders, false)),
            woken: Condvar::new(),
            stop: Event::new()?,
            snapshot: Mutex::default(),
            changed,
        });
        let conflicts = parts.conflicts.clone();
        let engine = Engine::new(parts, shared.stop.clone());
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new().name("cooling".into()).spawn(move || run(&shared, engine))?
        };
        Ok(Self { shared, conflicts, thread: Some(thread) })
    }

    /// The latest readings.
    pub fn snapshot(&self) -> CoolingSnapshot {
        lock(&self.shared.snapshot).clone()
    }

    /// What the service follows, made safe.
    pub fn settings(&self) -> CoolingSettings {
        lock(&self.shared.orders).0.settings.clone()
    }

    /// Followed from the next step on, which starts now.
    pub fn apply(&self, settings: CoolingSettings) {
        let settings = settings.normalize();
        if self.settings() != settings {
            self.shared.order(|orders| {
                orders.settings = settings;
                orders.try_again = true;
            });
        }
    }

    /// Tells the service that the Cooling page is open (it reads every second) or closed. Cheap to repeat.
    pub fn set_watching(&self, watching: bool) {
        let changed = lock(&self.shared.orders).0.watching != watching;
        if changed {
            self.shared.order(|orders| {
                orders.watching = watching;
                orders.look_for_conflicts |= watching;
            });
        }
    }

    /// Hands the helper its config again, after it was installed or restarted.
    pub fn refresh_board(&self) {
        self.shared.order(|orders| orders.refresh_board = true);
    }

    /// Turns a scheduled task off (not deleted), then looks again. The error is a sentence for the user. Slow: call from
    /// a worker thread.
    pub fn turn_off(&self, conflict: &CoolingConflict) -> Result<(), String> {
        let result = self.conflicts.turn_off(conflict);
        self.shared.order(|orders| orders.look_for_conflicts = true);
        result
    }
}

impl Drop for CoolingService {
    fn drop(&mut self) {
        self.shared.stop.set();
        self.shared.order(|_| {});
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(shared: &Shared, mut engine: Engine) {
    while !shared.stop.is_set() {
        let orders = shared.take_orders();
        let pause = if engine.active(&orders) {
            // A bug in one step must not end the control of the fans.
            if let Ok(Some(snapshot)) = catch_unwind(AssertUnwindSafe(|| engine.step(&orders))) {
                *lock(&shared.snapshot) = snapshot;
                (shared.changed)();
            }
            Some(Duration::from_secs(if orders.watching { 1 } else { 2 }))
        } else {
            engine.close_devices();
            None
        };
        // What was active only until this step (fans to leave, a helper to turn off) may be done now.
        let pause = if engine.active(&orders) { pause } else { pause.and(Some(Duration::ZERO)) };
        shared.rest(pause);
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
