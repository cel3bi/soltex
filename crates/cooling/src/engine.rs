//! One step of the cooling service: find the devices, read, decide, write.
//!
//! Safety comes first. A coolant sensor that fails or reads nonsense, or a stopped pump, sends everything to 100%; a
//! case fan source that stays away sends the case fans to 100%, and so does coolant at its full-speed temperature. While
//! another program sets the coolers, nothing is written to them.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use crate::board::BoardConfig;
use crate::clock::Clock;
use crate::conflicts::CoolingConflict;
use crate::curve::{CurveRange, CurveSource, DutyFollower, FAN_MINIMUM, FULL, STALE_AFTER};
use crate::fan_controller::{self, CHANNELS, FanController, FanKind};
use crate::graphics::GraphicsCardReading;
use crate::kraken::{self, Channel, FULL_SPEED, Kraken, KrakenStatus, StoredCurve, stored_duty_at};
use crate::overlapped::Event;
use crate::pipe::HelperState;
use crate::service::{
    BoardView, ControlState, CoolingParts, CoolingProblem, CoolingSnapshot, FanControllerReading, FanReading, KrakenReading, Orders,
    ProblemSeverity,
};
use crate::settings::CoolingSettings;

const DISCOVERY_INTERVAL: Duration = Duration::from_secs(10);
/// How often other programs are looked for: often while the page is open, rarely otherwise (it starts schtasks).
const CONFLICT_INTERVAL_WATCHING: Duration = Duration::from_secs(30);
const CONFLICT_INTERVAL: Duration = Duration::from_secs(10 * 60);
const PUMP_STOP_LIMIT: Duration = Duration::from_secs(5);
const FAN_STOP_LIMIT: Duration = Duration::from_secs(10);
/// How long the cooler gets to reach a new duty before it is compared with the stored curve.
const SETTLE_TIME: Duration = Duration::from_secs(4);
const DRIFT_TOLERANCE: i32 = 3;
const DRIFT_STEPS: u32 = 3;
const MAXIMUM_RESTORES: usize = 3;
const RESTORE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// The Kraken and what Soltex did to it since it was opened.
struct Cooler {
    device: Kraken,
    started: bool,
    /// The curves it was sent last, and when; `None` while Soltex doesn't control it.
    stored: Option<([StoredCurve; 2], Duration)>,
    drift: u32,
    restores: VecDeque<Duration>,
    gave_up: bool,
    failure: Option<String>,
}

/// The fan controller and what Soltex did to it since it was opened.
struct CaseFans {
    device: FanController,
    /// It looked for its fans (done once, when Soltex starts driving it).
    searched: bool,
    /// Soltex drives the fans, so they have to be left at a safe duty.
    driven: bool,
    written: Option<i32>,
    mismatches: u32,
    follower: DutyFollower,
    failure: Option<String>,
    stopped_since: [Option<Duration>; CHANNELS],
}

/// The temperature the case fans follow. One that misses a read or two keeps its last value.
#[derive(Default)]
struct Source {
    of: CurveSource,
    last: Option<(f64, Duration)>,
}

impl Source {
    /// `reading` comes with the moment it was made, so an old one doesn't get the ten seconds twice.
    fn next(&mut self, of: CurveSource, reading: Option<(f64, Duration)>, now: Duration) -> Option<f64> {
        if self.of != of {
            *self = Self { of, last: None };
        }
        if reading.is_some_and(|(value, _)| CurveRange::of(of).is_sane(value)) {
            self.last = reading;
        }
        self.last.filter(|(_, at)| now.saturating_sub(*at) < STALE_AFTER).map(|(value, _)| value)
    }
}

pub(crate) struct Engine {
    parts: CoolingParts,
    stop: Event,
    clock: Arc<dyn Clock>,
    kraken: Option<Cooler>,
    fans: Option<CaseFans>,
    source: Source,
    /// The duty the case fans are left at.
    closed_duty: i32,
    pump_stopped_since: Option<Duration>,
    discovered_at: Option<Duration>,
    conflicts_at: Option<Duration>,
    conflicts: Vec<CoolingConflict>,
    /// The config the running helper took last.
    board_sent: Option<BoardConfig>,
    /// The helper was asked to drive the headers and hasn't been told to stop.
    board_on: bool,
    board_state: HelperState,
}

struct Problems(Vec<CoolingProblem>);

impl Problems {
    fn caution(&mut self, message: impl Into<String>) {
        self.0.push(CoolingProblem { severity: ProblemSeverity::Caution, message: message.into() });
    }
    fn critical(&mut self, message: impl Into<String>) {
        self.0.push(CoolingProblem { severity: ProblemSeverity::Critical, message: message.into() });
    }
}

impl Engine {
    pub fn new(parts: CoolingParts, stop: Event) -> Self {
        Self {
            clock: parts.clock.clone(),
            parts,
            stop,
            kraken: None,
            fans: None,
            source: Source::default(),
            closed_duty: FULL,
            pump_stopped_since: None,
            discovered_at: None,
            conflicts_at: None,
            conflicts: Vec::new(),
            board_sent: None,
            board_on: false,
            board_state: HelperState::NotInstalled,
        }
    }

    /// True while there is something to read or to drive, or to leave in a safe state.
    pub fn active(&self, orders: &Orders) -> bool {
        let s = &orders.settings;
        let driven = self.fans.as_ref().is_some_and(|fans| fans.driven);
        orders.watching || s.control_kraken || s.control_case_fans || s.control_board_fans || driven || self.board_on
    }

    /// `None` when the service stopped meanwhile; nothing is written after that.
    pub fn step(&mut self, orders: &Orders) -> Option<CoolingSnapshot> {
        let settings = &orders.settings;
        let now = self.clock.now();
        self.closed_duty = settings.case_fans_when_closed.clamp(FAN_MINIMUM, FULL);
        // Conflicts first: a device found while another program sets it is opened read-only.
        let interval = if orders.watching { CONFLICT_INTERVAL_WATCHING } else { CONFLICT_INTERVAL };
        if orders.look_for_conflicts || self.conflicts_at.is_none_or(|at| now.saturating_sub(at) >= interval) {
            self.conflicts = self.parts.conflicts.find(&self.stop);
            self.conflicts_at = Some(now);
        }
        if self.stop.is_set() {
            return None;
        }
        let blocked = !self.conflicts.is_empty();
        self.discover(settings.control_case_fans && !blocked, now);
        if let Some(cooler) = self.kraken.as_mut().filter(|_| orders.try_again) {
            cooler.gave_up = false;
        }
        let graphics_card = self.parts.graphics.read();
        if self.stop.is_set() {
            return None;
        }
        let mut problems = Problems(Vec::new());
        let kraken = self.step_kraken(settings, blocked, now, &mut problems);
        let fan_controller = self.step_fans(settings, blocked, kraken.as_ref(), graphics_card.as_ref(), now, &mut problems);
        let board = self.step_board(orders, &mut problems);
        let conflicts = self.conflicts.clone();
        Some(CoolingSnapshot { searched: true, kraken, fan_controller, graphics_card, conflicts, problems: problems.0, board })
    }

    fn discover(&mut self, may_write: bool, now: Duration) {
        self.kraken.take_if(|cooler| cooler.device.link.lost());
        self.fans.take_if(|fans| fans.device.link.lost());
        if self.kraken.is_some() && self.fans.is_some() {
            return;
        }
        if self.discovered_at.is_some_and(|at| now.saturating_sub(at) < DISCOVERY_INTERVAL) {
            return;
        }
        self.discovered_at = Some(now);
        let devices = self.parts.bus.find(kraken::VENDOR);
        // A device that can't be opened now is tried again at the next look.
        let bus = &*self.parts.bus;
        if self.kraken.is_none()
            && let Some(info) = devices.iter().find(|d| kraken::supports(d.vendor_id, d.product_id))
        {
            self.kraken = Kraken::open(bus, info, self.clock.clone(), &self.stop).ok().map(Cooler::new);
        }
        if self.fans.is_none()
            && let Some(info) = devices.iter().find(|d| fan_controller::supports(d.vendor_id, d.product_id))
        {
            self.fans = FanController::open(bus, info, may_write, self.clock.clone(), &self.stop).ok().map(CaseFans::new);
        }
    }

    fn pump_stopped(&self, now: Duration) -> bool {
        self.pump_stopped_since.is_some_and(|since| now.saturating_sub(since) >= PUMP_STOP_LIMIT)
    }

    fn step_kraken(&mut self, settings: &CoolingSettings, blocked: bool, now: Duration, problems: &mut Problems) -> Option<KrakenReading> {
        let cooler = self.kraken.as_mut()?;
        let control = settings.control_kraken && !blocked;
        // After a power loss the cooler reports nothing until it is started; start it before judging its sensor.
        if control && !cooler.started {
            cooler.started = cooler.device.start_reporting().is_ok();
        }
        let _ = cooler.device.refresh(&self.stop);
        let status = cooler.device.link.fresh();
        let coolant = status.and_then(|s| s.coolant);
        match status {
            Some(KrakenStatus { pump_rpm: 0, .. }) => self.pump_stopped_since = self.pump_stopped_since.or(Some(now)),
            _ => self.pump_stopped_since = None,
        }
        let pump_stopped = self.pump_stopped(now);
        let cooler = self.kraken.as_mut()?;

        let state = if !control {
            cooler.stored = None;
            cooler.failure = None;
            if settings.control_kraken { ControlState::Waiting } else { ControlState::Off }
        } else if self.stop.is_set() {
            // A wait that was cut short says nothing about the sensor.
            ControlState::Following
        } else {
            let emergency = coolant.is_none() || pump_stopped;
            let wanted = if emergency {
                [FULL_SPEED; 2]
            } else {
                [Channel::Pump.stored(&settings.pump_curve), Channel::Fans.stored(&settings.radiator_curve)]
            };
            if !cooler.device.link.lost() {
                cooler.follow(wanted, status.filter(|_| !emergency), now);
            }
            if cooler.failure.is_some() || cooler.gave_up {
                ControlState::Failed
            } else if emergency {
                ControlState::FullSpeed
            } else {
                ControlState::Following
            }
        };

        if status.is_some() && coolant.is_none() {
            problems.critical(if control {
                "The Kraken's coolant sensor isn't reading properly, so its pump and fans run at full speed."
            } else {
                "The Kraken's coolant sensor isn't reading properly."
            });
        } else if status.is_none() && cooler.device.link.count() > 0 {
            problems.critical("The Kraken stopped reporting its status.");
        }
        if pump_stopped {
            problems.critical("The Kraken's pump isn't turning. Check its power cable; fans run at full speed while Soltex controls them.");
        }
        if let Some(failure) = &cooler.failure {
            problems.caution(format!("The Kraken didn't take the new curves: {failure}"));
        }
        if cooler.gave_up {
            problems
                .caution("Something else keeps changing the Kraken's speeds, so Soltex stopped setting them. Change a curve to try again.");
        }
        let shown = status.or(cooler.device.link.status()).unwrap_or_default();
        Some(KrakenReading {
            name: kraken::NAME.into(),
            firmware: cooler.device.link.firmware.clone(),
            coolant,
            pump_rpm: shown.pump_rpm,
            pump_duty: shown.pump_duty,
            fan_rpm: shown.fan_rpm,
            fan_duty: shown.fan_duty,
            state,
        })
    }

    fn step_fans(
        &mut self,
        settings: &CoolingSettings,
        blocked: bool,
        kraken: Option<&KrakenReading>,
        card: Option<&GraphicsCardReading>,
        now: Duration,
        problems: &mut Problems,
    ) -> Option<FanControllerReading> {
        let pump_stopped = self.pump_stopped(now);
        let fans = self.fans.as_mut()?;
        let coolant = kraken.and_then(|k| k.coolant);
        let coolant_age = self.kraken.as_ref().and_then(|cooler| cooler.device.link.age()).unwrap_or_default();
        let of = settings.case_source;
        let reading = match of {
            CurveSource::GraphicsCard => card.map(|c| (c.temperature, now)),
            _ => coolant.map(|c| (c, now.saturating_sub(coolant_age))),
        };
        let temperature = self.source.next(of, reading, now);

        let drive = settings.control_case_fans && !blocked && !fans.device.link.lost();
        if drive && !fans.searched && !self.stop.is_set() {
            // A fan plugged into a free channel is only found when the controller looks again. That resets the duties.
            fans.driven = true;
            fans.failure = fans.device.find_fans(&self.stop).err();
            fans.searched = true;
            fans.written = None;
        }
        let status = fans.device.link.fresh();
        let state = if drive && !self.stop.is_set() {
            let wanted = fans.follower.next(temperature, &settings.case_curve, CurveRange::of(of), FAN_MINIMUM);
            let hot = pump_stopped || coolant.is_some_and(|c| c >= f64::from(CurveRange::COOLANT.full_speed));
            fans.set(if hot { FULL } else { wanted });
            if temperature.is_none() {
                let what = if of == CurveSource::GraphicsCard { "graphics card" } else { "coolant" };
                problems.caution(format!("The {what} temperature isn't available, so the case fans run at full speed."));
            }
            if fans.failure.is_some() {
                ControlState::Failed
            } else if hot || temperature.is_none() {
                ControlState::FullSpeed
            } else {
                ControlState::Following
            }
        } else {
            if fans.driven && !self.stop.is_set() {
                fans.leave(self.closed_duty);
            }
            fans.failure = None;
            if settings.control_case_fans { ControlState::Waiting } else { ControlState::Off }
        };
        if let Some(failure) = &fans.failure {
            problems.caution(format!("The fan controller didn't take the new speed: {failure}"));
        }

        let shown = status.or(fans.device.link.status()).unwrap_or_default();
        for (index, since) in fans.stopped_since.iter_mut().enumerate() {
            let stopped = shown.kinds[index] != FanKind::None && shown.rpm[index] == 0 && shown.duty[index] >= FAN_MINIMUM;
            *since = if status.is_some() && stopped { since.or(Some(now)) } else { None };
            if since.is_some_and(|since| now.saturating_sub(since) >= FAN_STOP_LIMIT) {
                problems.caution(format!("Case fan {} isn't turning.", index + 1));
            }
        }
        if status.is_none() && fans.device.link.count() > 0 {
            problems.caution("The fan controller stopped reporting its fans.");
        }
        Some(FanControllerReading {
            name: fan_controller::NAME.into(),
            firmware: fans.device.link.firmware.clone(),
            fans: std::array::from_fn(|i| FanReading { kind: shown.kinds[i], rpm: shown.rpm[i], duty: shown.duty[i] }),
            state,
            source_temperature: temperature,
        })
    }

    /// The motherboard headers live in the elevated helper, which runs their curve itself: it gets the config when that
    /// changes (or the helper came back), and is asked for its latest reading.
    fn step_board(&mut self, orders: &Orders, problems: &mut Problems) -> BoardView {
        let control = orders.settings.control_board_fans;
        if orders.refresh_board {
            self.board_sent = None;
        }
        self.board_on |= control;
        if !orders.watching && !self.board_on {
            return BoardView { state: self.board_state, reading: None };
        }
        let link = &mut self.parts.board;
        let wanted = orders.settings.board_config();
        let mut reading = link.read(&self.stop);
        if link.state() != HelperState::Running {
            self.board_sent = None;
        } else if self.board_sent.as_ref() != Some(&wanted) && link.configure(&wanted, &self.stop) {
            self.board_on = wanted.enabled;
            self.board_sent = Some(wanted);
            reading = link.read(&self.stop).or(reading);
        }
        self.board_state = link.state();
        // A helper that doesn't answer keeps its config and follows it again once it runs, so it still has to hear that
        // control was turned off; one that is gone doesn't.
        if self.board_state == HelperState::NotInstalled {
            self.board_on = control;
        }
        for problem in reading.iter().flat_map(|reading| &reading.problems) {
            if reading.as_ref().is_some_and(|reading| reading.full_speed) { problems.critical(problem) } else { problems.caution(problem) }
        }
        if control && self.board_state == HelperState::NotAnswering {
            problems.caution("The cooling helper isn't answering. When it stops, the motherboard fans go back to the BIOS curve.");
        }
        BoardView { state: self.board_state, reading }
    }

    /// Leaves the case fans safe and closes everything.
    pub fn close_devices(&mut self) {
        if let Some(fans) = self.fans.as_mut().filter(|fans| fans.driven) {
            fans.leave(self.closed_duty);
        }
        self.fans = None;
        self.kraken = None;
        self.discovered_at = None;
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.close_devices();
    }
}

impl Cooler {
    fn new(device: Kraken) -> Self {
        Self { device, started: false, stored: None, drift: 0, restores: VecDeque::new(), gave_up: false, failure: None }
    }

    /// Stores the curves when they aren't the ones the cooler has. `status` is what it reports while its sensor and pump
    /// are fine: a duty that stays away from the stored curve means something else changed it.
    fn follow(&mut self, wanted: [StoredCurve; 2], status: Option<KrakenStatus>, now: Duration) {
        let mut store = self.stored.is_none_or(|(have, _)| have != wanted);
        let settled = self.stored.is_some_and(|(_, at)| now.saturating_sub(at) >= SETTLE_TIME);
        if let Some(status) = status.filter(|_| !store && settled && !self.gave_up) {
            let coolant = status.coolant.unwrap_or_default();
            let near = near(status.pump_duty, &wanted[0], coolant) && near(status.fan_duty, &wanted[1], coolant);
            self.drift = if near { 0 } else { self.drift + 1 };
            if self.drift >= DRIFT_STEPS {
                self.drift = 0;
                self.restores.retain(|at| now.saturating_sub(*at) <= RESTORE_WINDOW);
                if self.restores.len() >= MAXIMUM_RESTORES {
                    self.gave_up = true;
                } else {
                    self.restores.push_back(now);
                    store = true;
                }
            }
        }
        if store {
            self.failure = self.device.store(&wanted[0], &wanted[1]).err();
            self.stored = self.failure.is_none().then_some((wanted, now));
        }
    }
}

/// True when a reported duty matches the stored curve near this coolant temperature (the cooler rounds on its own).
fn near(duty: i32, stored: &StoredCurve, coolant: f64) -> bool {
    let (a, b) = (stored_duty_at(stored, coolant - 0.6), stored_duty_at(stored, coolant + 0.6));
    (a.min(b) - DRIFT_TOLERANCE..=a.max(b) + DRIFT_TOLERANCE).contains(&duty)
}

impl CaseFans {
    fn new(device: FanController) -> Self {
        Self {
            device,
            searched: false,
            driven: false,
            written: None,
            mismatches: 0,
            follower: DutyFollower::default(),
            failure: None,
            stopped_since: [None; CHANNELS],
        }
    }

    /// Writes a duty when it is new, or when a fan has run at another one for two steps.
    fn set(&mut self, duty: i32) {
        let differs = self
            .device
            .link
            .fresh()
            .is_some_and(|status| (0..CHANNELS).any(|i| status.kinds[i] != FanKind::None && Some(status.duty[i]) != self.written));
        self.mismatches = if differs { self.mismatches + 1 } else { 0 };
        if self.written != Some(duty) || self.mismatches >= 2 {
            self.failure = self.device.set_duty(duty).err();
            if self.failure.is_none() {
                self.written = Some(duty);
                self.mismatches = 0;
            }
        }
        self.driven = true;
    }

    /// Leaves the fans at the duty for when Soltex isn't driving them.
    fn leave(&mut self, duty: i32) {
        // Tried once: a controller that doesn't take it is gone, and is opened anew when it is back.
        let _ = self.device.set_duty(duty);
        self.driven = false;
        self.written = None;
        self.follower.reset();
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
