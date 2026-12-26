//! The motherboard's fan headers: what the elevated helper reads, what it is asked to do, and its control loop.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::clock::Clock;
use crate::curve::{CurveRange, CurveSource, DutyFollower, FAN_MINIMUM, FanCurve, PUMP_MINIMUM, STALE_AFTER};
use crate::settings::{CoolingPreset, CoolingTarget, preset_curve};

/// One motherboard fan header.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BoardHeader {
    pub id: String,
    pub name: String,
    pub rpm: i32,
    /// Percent; `None` when the board doesn't report it.
    pub duty: Option<i32>,
    pub controllable: bool,
    pub is_pump: bool,
    /// The helper drives this header now.
    pub managed: bool,
}

/// What the cooling helper reads from the motherboard and the processor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BoardSample {
    pub board: String,
    pub chip: Option<String>,
    pub cpu_temperature: Option<f64>,
    #[serde(deserialize_with = "crate::json::list")]
    pub headers: Vec<BoardHeader>,
}

/// What the cooling helper reports to Soltex.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BoardReading {
    pub sample: BoardSample,
    /// At least one header follows the curve.
    pub following: bool,
    /// The headers run at 100% because the processor temperature is missing.
    pub full_speed: bool,
    pub helper_version: String,
    #[serde(deserialize_with = "crate::json::list")]
    pub problems: Vec<String>,
}

/// What Soltex asks the helper to do. With `enabled` off, every header is left to the board (the BIOS curve).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BoardConfig {
    pub enabled: bool,
    pub curve: FanCurve,
    /// The headers to drive; empty means every controllable header that has a fan turning.
    #[serde(deserialize_with = "crate::json::list")]
    pub headers: Vec<String>,
    /// With no `headers` named, also drive headers without a speed, for fans on a hub that doesn't report theirs.
    pub include_silent: bool,
}

impl Default for BoardConfig {
    fn default() -> Self {
        let curve = preset_curve(CoolingPreset::Quiet, CoolingTarget::BoardFans, CurveSource::Processor);
        Self { enabled: false, curve, headers: Vec::new(), include_silent: false }
    }
}

impl BoardConfig {
    /// A config read from a file or a pipe, made valid: a safe curve for the processor range, sane header ids.
    #[must_use]
    pub fn normalize(mut self) -> Self {
        self.curve = self.curve.sanitize(FAN_MINIMUM, CurveRange::PROCESSOR);
        let mut seen = HashSet::new();
        self.headers.retain(|id| !id.trim().is_empty() && id.chars().count() <= 200 && seen.insert(id.clone()));
        self.headers.truncate(32);
        self
    }
}

/// The motherboard and processor as the elevated helper reaches them. Problems are short sentences for the user.
pub trait BoardHardware: Send {
    /// Reads every sensor now.
    fn read(&mut self) -> Result<BoardSample, String>;

    /// Drives a header at a fixed duty (percent).
    fn set_duty(&mut self, id: &str, duty: i32) -> Result<(), String>;

    /// Gives a header back to the board's own (BIOS) control. Fine for a header that was never driven.
    fn set_auto(&mut self, id: &str) -> Result<(), String>;
}

/// The helper's control loop for the motherboard headers, run every two seconds. It follows one curve on the processor
/// temperature (averaged over the last three readings, with the processor range's hysteresis), never below 25% (30% for
/// a header named as a pump), and at 100% when the temperature is missing or nonsense for ten seconds. Headers it stops
/// driving, and every header when it is dropped, go back to the board's own control.
pub struct BoardController {
    version: String,
    config: Mutex<BoardConfig>,
    reading: Mutex<BoardReading>,
    engine: Mutex<Engine>,
}

struct Engine {
    hardware: Box<dyn BoardHardware>,
    clock: Arc<dyn Clock>,
    follower: DutyFollower,
    recent: VecDeque<f64>,
    good_at: Option<Duration>,
    /// Headers this controller took over, with the duty they accepted (`None` after a write that failed).
    driven: BTreeMap<String, Option<i32>>,
    stopped_since: HashMap<String, Duration>,
    last: BoardSample,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl BoardController {
    pub fn new(hardware: Box<dyn BoardHardware>, version: &str, clock: Arc<dyn Clock>) -> Self {
        Self {
            version: version.to_owned(),
            config: Mutex::default(),
            reading: Mutex::new(BoardReading { helper_version: version.to_owned(), ..BoardReading::default() }),
            engine: Mutex::new(Engine {
                hardware,
                clock,
                follower: DutyFollower::default(),
                recent: VecDeque::new(),
                good_at: None,
                driven: BTreeMap::new(),
                stopped_since: HashMap::new(),
                last: BoardSample::default(),
            }),
        }
    }

    pub fn config(&self) -> BoardConfig {
        lock(&self.config).clone()
    }

    /// The latest reading; never touches the hardware (the loop does).
    pub fn reading(&self) -> BoardReading {
        lock(&self.reading).clone()
    }

    /// Followed from the next step on.
    pub fn configure(&self, next: BoardConfig) {
        *lock(&self.config) = next.normalize();
    }

    /// One step: read, decide, write.
    pub fn step(&self) {
        let config = self.config();
        let mut reading = lock(&self.engine).step(&config);
        reading.helper_version.clone_from(&self.version);
        *lock(&self.reading) = reading;
    }

    /// Gives every header this controller drove back to the board. Returns the problems, if any header is still held.
    pub fn release_all(&self) -> Vec<String> {
        lock(&self.engine).release_all()
    }
}

impl Drop for BoardController {
    fn drop(&mut self) {
        self.release_all();
    }
}

impl Engine {
    fn step(&mut self, config: &BoardConfig) -> BoardReading {
        let now = self.clock.now();
        let mut problems = Vec::new();
        let answered = match self.hardware.read() {
            Ok(sample) => {
                self.last = sample;
                true
            }
            // The headers keep what they were told, so a board that stays silent counts as a missing temperature.
            Err(problem) => {
                self.last.cpu_temperature = None;
                problems.push(problem);
                false
            }
        };
        let temperature = self.smoothed(self.last.cpu_temperature, now);
        let mut full = false;
        let mut drive = HashSet::new();
        if config.enabled {
            for header in self.last.headers.iter().filter(|h| h.controllable) {
                let wanted = if config.headers.is_empty() {
                    config.include_silent || header.rpm > 0 || self.driven.contains_key(&header.id)
                } else {
                    config.headers.contains(&header.id)
                };
                if wanted {
                    drive.insert(header.id.clone());
                }
            }
            let duty = self.follower.next(temperature, &config.curve, CurveRange::PROCESSOR, FAN_MINIMUM);
            full = temperature.is_none();
            if full && !drive.is_empty() {
                problems.push("The processor temperature isn't available, so the motherboard fans run at full speed.".into());
            }
            for header in self.last.headers.iter().filter(|h| drive.contains(&h.id)) {
                let target = duty.max(if header.is_pump { PUMP_MINIMUM } else { FAN_MINIMUM });
                let settled = header.duty.is_some_and(|reported| (reported - target).abs() <= 2);
                if settled && self.driven.get(&header.id) == Some(&Some(target)) {
                    continue;
                }
                let accepted = match self.hardware.set_duty(&header.id, target) {
                    Ok(()) => Some(target),
                    Err(problem) => {
                        problems.push(format!("{} didn't take its new speed: {problem}", header.name));
                        None
                    }
                };
                // Kept even after a failed write: the header may already be in manual mode and has to be given back.
                self.driven.insert(header.id.clone(), accepted);
            }
        } else {
            self.follower.reset();
        }
        for id in self.driven.keys().filter(|id| !drive.contains(*id)).cloned().collect::<Vec<_>>() {
            problems.extend(self.give_back(&id));
        }
        for header in self.last.headers.iter().filter(|_| answered) {
            if header.rpm == 0 && !config.include_silent && self.driven.contains_key(&header.id) {
                let since = *self.stopped_since.entry(header.id.clone()).or_insert(now);
                if now.saturating_sub(since) >= Duration::from_secs(10) {
                    problems.push(format!("{} isn't turning.", header.name));
                }
            } else {
                self.stopped_since.remove(&header.id);
            }
        }
        let mut sample = self.last.clone();
        for header in &mut sample.headers {
            header.managed = self.driven.contains_key(&header.id);
        }
        BoardReading {
            sample,
            following: !drive.is_empty(),
            full_speed: full && !drive.is_empty(),
            helper_version: String::new(),
            problems,
        }
    }

    /// Returns the problem when the header didn't go back; it stays on the list and is tried again.
    fn give_back(&mut self, id: &str) -> Option<String> {
        match self.hardware.set_auto(id) {
            Ok(()) => {
                self.driven.remove(id);
                None
            }
            Err(problem) => {
                self.driven.insert(id.to_owned(), None);
                let name = self.last.headers.iter().find(|h| h.id == id).map_or(id, |h| h.name.as_str());
                Some(format!("{name} didn't go back to the BIOS curve yet: {problem}"))
            }
        }
    }

    fn release_all(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
            problems = self.driven.keys().cloned().collect::<Vec<_>>().iter().filter_map(|id| self.give_back(id)).collect();
            if problems.is_empty() {
                break;
            }
        }
        problems
    }

    /// The temperature averaged over the last three sane readings; `None` once none came for ten seconds.
    fn smoothed(&mut self, value: Option<f64>, now: Duration) -> Option<f64> {
        if let Some(value) = value.filter(|v| CurveRange::PROCESSOR.is_sane(*v)) {
            self.recent.push_back(value);
            if self.recent.len() > 3 {
                self.recent.pop_front();
            }
            self.good_at = Some(now);
        }
        if self.good_at.is_none_or(|at| now.saturating_sub(at) >= STALE_AFTER) {
            self.recent.clear();
            return None;
        }
        Some(self.recent.iter().sum::<f64>() / self.recent.len() as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeBoard, FakeHeaders, ManualClock};

    struct Rig {
        controller: BoardController,
        board: Arc<Mutex<FakeHeaders>>,
        clock: Arc<ManualClock>,
    }

    impl Rig {
        fn new(curve: &[(i32, i32)]) -> Self {
            let clock = Arc::new(ManualClock::default());
            let (hardware, board) = FakeBoard::new();
            let rig = Self { controller: BoardController::new(Box::new(hardware), "2.0.0", clock.clone()), board, clock };
            rig.controller.configure(on(curve));
            rig
        }
        fn board(&self) -> MutexGuard<'_, FakeHeaders> {
            lock(&self.board)
        }
        fn steps(&self, count: u32) {
            for _ in 0..count {
                self.clock.advance(2);
                self.controller.step();
            }
        }
        fn duty(&self, id: &str) -> Option<i32> {
            self.board().duty.get(id).copied()
        }
        fn problems(&self) -> Vec<String> {
            self.controller.reading().problems
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                assert_eq!(self.board().violations, [""; 0]);
            }
        }
    }

    fn on(curve: &[(i32, i32)]) -> BoardConfig {
        BoardConfig { enabled: true, curve: FanCurve::new(curve), ..BoardConfig::default() }
    }

    #[test]
    fn only_headers_with_fans_are_driven_never_below_the_limits() {
        let rig = Rig::new(&[(20, 25), (60, 40), (90, 100)]);
        rig.board().cpu = Some(60.0);
        rig.steps(1);
        assert_eq!(["cpu", "pump", "chassis", "empty", "ec"].map(|id| rig.duty(id)), [Some(40), Some(40), Some(40), None, None]);
        let reading = rig.controller.reading();
        assert!(reading.following && !reading.full_speed && reading.helper_version == "2.0.0");
        assert_eq!(reading.sample.headers.iter().map(|h| h.managed).collect::<Vec<_>>(), [true, true, true, false, false]);
        let writes = rig.board().writes;
        rig.steps(1);
        assert_eq!(rig.board().writes, writes); // nothing changed, nothing written
        rig.controller.configure(on(&[(20, 5), (89, 5)])); // 5% becomes 25%
        rig.steps(1);
        assert_eq!(rig.duty("cpu"), Some(38)); // slows down 2% a step
        rig.steps(10);
        assert_eq!((rig.duty("cpu"), rig.duty("pump")), (Some(25), Some(PUMP_MINIMUM)));
    }

    #[test]
    fn a_missing_temperature_runs_the_fans_full_after_ten_seconds() {
        let rig = Rig::new(&[(20, 25), (90, 100)]);
        rig.steps(1);
        rig.board().cpu = None;
        rig.steps(4);
        assert!(rig.duty("cpu").unwrap() < 100);
        rig.steps(1);
        assert!(rig.board().duty.values().all(|d| *d == 100));
        assert!(rig.controller.reading().full_speed);
        assert_eq!(rig.problems(), ["The processor temperature isn't available, so the motherboard fans run at full speed."]);
        rig.board().cpu = Some(50.0);
        rig.steps(1);
        assert_eq!(rig.duty("cpu"), Some(98));
        rig.board().cpu = Some(250.0); // nonsense
        rig.steps(5);
        assert!(rig.board().duty.values().all(|d| *d == 100));
    }

    #[test]
    fn a_board_that_never_answered_does_not_claim_to_run_fans() {
        let rig = Rig::new(&[(20, 25), (90, 100)]);
        rig.board().silent = Some("PawnIO isn't running.");
        rig.steps(8);
        assert_eq!(rig.problems(), ["PawnIO isn't running."]);
        let reading = rig.controller.reading();
        assert!(!reading.following && !reading.full_speed && rig.board().writes == 0);
    }

    /// The headers would keep a low duty for as long as the chip can't be read.
    #[test]
    fn a_board_that_cannot_be_read_counts_as_a_missing_temperature() {
        let rig = Rig::new(&[(20, 25), (90, 100)]);
        rig.steps(1);
        rig.board().silent = Some("The fan chip isn't answering.");
        rig.steps(4);
        assert!(rig.duty("cpu").unwrap() < 100);
        assert_eq!(rig.problems(), ["The fan chip isn't answering."]);
        rig.steps(1);
        assert!(rig.board().duty.values().all(|d| *d == 100));
        assert!(rig.controller.reading().full_speed);
        rig.board().silent = None;
        rig.steps(1);
        assert_eq!(rig.duty("cpu"), Some(98));
    }

    #[test]
    fn headers_go_back_to_the_bios_when_left_out_turned_off_or_dropped() {
        let curve = [(20, 30), (90, 100)];
        let rig = Rig::new(&curve);
        rig.steps(1);
        assert_eq!(rig.board().duty.len(), 3);
        rig.controller.configure(BoardConfig { headers: vec!["chassis".into()], ..on(&curve) });
        rig.steps(1);
        assert!(rig.board().duty.keys().eq(["chassis"]) && rig.board().auto.iter().eq(["cpu", "pump"]));
        rig.controller.configure(BoardConfig::default());
        rig.steps(1);
        assert!(rig.board().duty.is_empty() && rig.board().auto.contains("chassis"));
        assert!(!rig.controller.reading().following);
        rig.controller.configure(on(&curve));
        rig.steps(1);
        let board = rig.board.clone();
        assert_eq!(lock(&board).duty.len(), 3);
        drop(rig);
        assert!(lock(&board).duty.is_empty(), "Stopping left headers driven.");
    }

    #[test]
    fn headers_without_a_speed_are_driven_only_when_asked() {
        let rig = Rig::new(&[(20, 30), (90, 100)]);
        rig.steps(1);
        assert_eq!(rig.duty("empty"), None);
        rig.controller.configure(BoardConfig { include_silent: true, ..on(&[(20, 30), (90, 100)]) });
        rig.steps(8);
        assert!(rig.duty("empty").is_some() && rig.duty("ec").is_none());
        assert!(rig.problems().is_empty(), "A hub that reports no speed was called a stopped fan.");
    }

    #[test]
    fn a_fan_that_stops_is_reported_and_stays_driven() {
        let rig = Rig::new(&[(20, 30), (90, 100)]);
        rig.steps(1);
        rig.board().headers[2].2 = 0;
        rig.steps(5);
        assert!(rig.problems().is_empty());
        rig.steps(1);
        assert_eq!(rig.problems(), ["Chassis Fan #1 isn't turning."]);
        assert!(rig.duty("chassis").is_some());
    }

    #[test]
    fn one_header_that_refuses_does_not_stop_the_others_and_is_given_back_later() {
        let rig = Rig::new(&[(20, 30), (90, 100)]);
        rig.board().stuck = Some("cpu");
        rig.steps(1);
        assert_eq!(rig.problems(), ["CPU Fan didn't take its new speed: The chip is busy."]);
        assert!(rig.duty("pump").is_some() && rig.duty("chassis").is_some());
        rig.controller.configure(BoardConfig::default());
        rig.steps(1);
        assert_eq!(rig.problems(), ["CPU Fan didn't go back to the BIOS curve yet: The chip is busy."]);
        assert_eq!(rig.controller.release_all().len(), 1);
        rig.board().stuck = None;
        rig.steps(1);
        assert!(rig.board().auto.contains("cpu") && rig.problems().is_empty());
    }

    #[test]
    fn a_header_that_left_its_duty_is_set_again() {
        let rig = Rig::new(&[(20, 40), (89, 40)]);
        rig.steps(2);
        rig.board().duty.insert("cpu".into(), 80);
        rig.steps(1);
        assert_eq!(rig.duty("cpu"), Some(40));
    }

    #[test]
    fn a_config_from_outside_is_made_safe() {
        let text = r#"{"Enabled":true,"Curve":{"Points":[{"Temperature":20,"Duty":0}]},"Headers":["a","","a"," ","b"],"Later":1}"#;
        let config = serde_json::from_str::<BoardConfig>(text).unwrap().normalize();
        assert_eq!(config.headers, ["a", "b"]);
        assert_eq!(config.curve.to_string(), "20 °C 25%, 90 °C 100%");
        let many = BoardConfig { headers: (0..100).map(|i| i.to_string()).chain(["x".repeat(201)]).collect(), ..BoardConfig::default() };
        assert_eq!(many.normalize().headers.len(), 32);
        let bare = serde_json::from_str::<BoardConfig>(r#"{"Headers":null}"#).unwrap();
        assert_eq!(bare, BoardConfig::default());
    }
}
