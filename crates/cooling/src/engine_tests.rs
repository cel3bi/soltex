//! The service's steps over a fake Kraken, fan controller, graphics card, conflict list and helper.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::*;
use crate::board::{BoardController, lock};
use crate::curve::{FanCurve, PUMP_MINIMUM};
use crate::fakes::{
    FakeBoard, FakeBus, FakeConflicts, FakeFans, FakeGraphics, FakeHeaders, FakeKraken, FakeLink, ManualClock, fake_fans, fake_kraken,
    task_conflict,
};
use crate::settings::{CoolingPreset, CoolingTarget};

struct Rig {
    engine: Engine,
    orders: Orders,
    kraken: Arc<FakeKraken>,
    fans: Arc<FakeFans>,
    card: Arc<Mutex<Option<f64>>>,
    conflicts: Arc<FakeConflicts>,
    clock: Arc<ManualClock>,
    link: FakeLink,
    board: Arc<Mutex<FakeHeaders>>,
    stop: Event,
    last: CoolingSnapshot,
}

impl Rig {
    fn new(settings: CoolingSettings) -> Self {
        let (kraken, fans) = (fake_kraken(), fake_fans());
        let card = Arc::new(Mutex::new(Some(40.0)));
        let conflicts = Arc::new(FakeConflicts::default());
        let clock = Arc::new(ManualClock::default());
        let (hardware, board) = FakeBoard::new();
        let link = FakeLink::new(BoardController::new(Box::new(hardware), "2.0.0", clock.clone()), HelperState::NotInstalled);
        let parts = CoolingParts {
            bus: Box::new(FakeBus::of(&kraken, &fans)),
            graphics: Box::new(FakeGraphics(card.clone())),
            conflicts: conflicts.clone(),
            board: Box::new(link.clone()),
            clock: clock.clone(),
        };
        let stop = Event::new().unwrap();
        let orders = Orders { settings: settings.normalize(), ..Orders::default() };
        let engine = Engine::new(parts, stop.clone());
        Self { engine, orders, kraken, fans, card, conflicts, clock, link, board, stop, last: CoolingSnapshot::default() }
    }

    fn watching() -> Self {
        let mut rig = Self::new(CoolingSettings::default());
        rig.orders.watching = true;
        rig
    }

    /// Steps two seconds apart, as the loop does while the page is closed.
    fn steps(&mut self, count: u32) {
        for _ in 0..count {
            self.clock.advance(2);
            self.kraken.settle();
            self.fans.settle();
            if self.engine.active(&self.orders) {
                self.last = self.engine.step(&self.orders).expect("not stopped");
            }
            (self.orders.look_for_conflicts, self.orders.refresh_board, self.orders.try_again) = (false, false, false);
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut CoolingSettings)) {
        change(&mut self.orders.settings);
        self.orders.try_again = true;
    }

    fn kraken_state(&self) -> ControlState {
        self.last.kraken.as_ref().unwrap().state
    }

    fn says(&self, text: &str) -> bool {
        self.last.problems.iter().any(|p| p.message.contains(text))
    }

    fn duties(&self) -> [u8; 3] {
        self.fans.state().model.duty
    }

    fn stored(&self) -> [StoredCurve; 2] {
        let state = self.kraken.state();
        [state.model.pump, state.model.fans]
    }

    fn wanted(&self) -> [StoredCurve; 2] {
        [Channel::Pump.stored(&self.orders.settings.pump_curve), Channel::Fans.stored(&self.orders.settings.radiator_curve)]
    }
}

/// No unsafe or malformed report may ever reach a device, whatever a test does.
impl Drop for Rig {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert_eq!(self.kraken.state().violations, [""; 0]);
            assert_eq!(self.fans.state().violations, [""; 0]);
            assert_eq!(lock(&self.board).violations, [""; 0]);
        }
    }
}

fn controlled() -> CoolingSettings {
    CoolingSettings { control_kraken: true, control_case_fans: true, ..CoolingSettings::default() }
}

#[test]
fn with_control_off_nothing_is_written() {
    let mut rig = Rig::watching();
    rig.steps(4);
    assert_eq!((rig.kraken.state().changes(), rig.fans.state().changes()), (0, 0));
    let kraken = rig.last.kraken.clone().unwrap();
    assert_eq!((kraken.state, kraken.pump_duty, kraken.firmware.as_str()), (ControlState::Off, 70, "2.0"));
    assert!((kraken.coolant.unwrap() - 30.8).abs() < 0.01);
    let fans = rig.last.fan_controller.clone().unwrap();
    assert_eq!((fans.state, fans.firmware.as_str()), (ControlState::Off, "1.7"));
}

#[test]
fn nothing_happens_while_nothing_is_controlled_and_the_page_is_closed() {
    let mut rig = Rig::new(CoolingSettings::default());
    rig.steps(3);
    assert_eq!(rig.last, CoolingSnapshot::default());
    assert_eq!(rig.conflicts.searches.load(Ordering::SeqCst), 0);
}

#[test]
fn kraken_control_stores_the_chosen_curves_once() {
    let mut rig = Rig::new(CoolingSettings { control_kraken: true, ..CoolingSettings::default() });
    rig.steps(2);
    assert_eq!(rig.stored(), rig.wanted());
    assert_eq!(rig.kraken.state().writes_of(0x70).iter().filter(|w| w[1] == 0x02).count(), 1);
    assert_eq!(rig.kraken_state(), ControlState::Following);
    assert_eq!(rig.last.kraken.as_ref().unwrap().pump_duty, PUMP_MINIMUM); // Quiet at 30.8 °C
    let stores = rig.kraken.state().writes_of(0x72).len();
    rig.steps(3);
    assert_eq!(rig.kraken.state().writes_of(0x72).len(), stores);
    assert_eq!(rig.fans.state().changes(), 0);
}

#[test]
fn a_new_curve_is_stored_at_the_next_step() {
    let mut rig = Rig::new(controlled());
    rig.steps(2);
    rig.change(|s| *s = s.clone().with_preset(CoolingPreset::Performance));
    rig.steps(1);
    assert_eq!(rig.stored(), rig.wanted());
}

#[test]
fn while_another_program_sets_the_coolers_soltex_only_reads_them() {
    let mut rig = Rig::new(controlled());
    lock(&rig.conflicts.items).push(task_conflict());
    rig.fans.state().streams = false; // even a silent controller isn't set up
    rig.steps(3);
    assert_eq!((rig.kraken.state().changes(), rig.fans.state().changes()), (0, 0));
    assert_eq!(rig.kraken_state(), ControlState::Waiting);
    assert_eq!(rig.last.conflicts.len(), 1);
}

#[test]
fn soltex_takes_over_once_the_other_program_is_off() {
    let mut rig = Rig::new(controlled());
    lock(&rig.conflicts.items).push(task_conflict());
    rig.steps(2);
    lock(&rig.conflicts.items).clear();
    rig.orders.look_for_conflicts = true;
    rig.steps(2);
    assert!(rig.last.conflicts.is_empty());
    assert_eq!(rig.stored(), rig.wanted());
    assert_eq!(rig.last.fan_controller.as_ref().unwrap().state, ControlState::Following);
}

#[test]
fn soltex_lets_go_when_another_program_appears() {
    let mut rig = Rig::new(controlled());
    rig.steps(2);
    lock(&rig.conflicts.items).push(task_conflict());
    rig.orders.look_for_conflicts = true;
    rig.steps(1);
    assert_eq!(rig.duties(), [40; 3]); // handed over at the closed speed, not at a low live one
    let writes = (rig.kraken.state().changes(), rig.fans.state().changes());
    rig.kraken.state().model.coolant = 55.0;
    rig.steps(4);
    assert_eq!((rig.kraken.state().changes(), rig.fans.state().changes()), writes);
}

#[test]
fn other_programs_are_looked_for_more_often_while_the_page_is_open() {
    let mut rig = Rig::new(controlled());
    rig.steps(30);
    assert_eq!(rig.conflicts.searches.load(Ordering::SeqCst), 1);
    rig.orders.watching = true;
    rig.steps(15);
    assert_eq!(rig.conflicts.searches.load(Ordering::SeqCst), 2);
}

#[test]
fn a_failed_coolant_sensor_sends_everything_to_full_speed() {
    let mut rig = Rig::new(controlled());
    rig.steps(2);
    rig.kraken.state().model.sensor_broken = true;
    rig.steps(2);
    assert_eq!(rig.stored(), [FULL_SPEED; 2]);
    assert_eq!(rig.kraken_state(), ControlState::FullSpeed);
    assert!(rig.last.problems.iter().any(|p| p.severity == ProblemSeverity::Critical));
    rig.steps(6);
    assert_eq!(rig.duties(), [100; 3]); // they follow the coolant
    rig.kraken.state().model.sensor_broken = false;
    rig.steps(2);
    assert_eq!(rig.stored(), rig.wanted());
}

#[test]
fn a_silent_kraken_counts_as_a_failed_sensor() {
    let mut rig = Rig::new(controlled());
    rig.steps(2);
    let mut state = rig.kraken.state();
    (state.streams, state.model.cold) = (false, true); // it reports and answers nothing any more
    drop(state);
    rig.steps(6);
    assert!(rig.says("The Kraken stopped reporting its status."));
    assert_eq!(rig.kraken_state(), ControlState::FullSpeed);
    assert_eq!(rig.duties(), [100; 3]);
}

#[test]
fn a_stopped_pump_sends_every_fan_to_full_speed() {
    let mut rig = Rig::new(controlled());
    rig.steps(2);
    rig.kraken.state().model.pump_stopped = true;
    rig.steps(5); // past the five seconds
    assert_eq!(rig.stored(), [FULL_SPEED; 2]);
    assert_eq!(rig.duties(), [100; 3]);
    assert!(rig.says("pump isn't turning"));
}

#[test]
fn case_fans_follow_the_coolant_with_hysteresis_and_run_full_at_50_degrees() {
    let curve = FanCurve::new(&[(30, 30), (40, 50)]);
    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, ..Default::default() }.with_curve(CoolingTarget::CaseFans, &curve));
    rig.kraken.state().model.coolant = 35.0;
    rig.steps(2);
    assert_eq!(rig.duties(), [40; 3]);
    rig.kraken.state().model.coolant = 34.0;
    rig.steps(2);
    assert_eq!(rig.duties(), [40; 3]);
    rig.kraken.state().model.coolant = 50.0;
    rig.steps(1);
    assert_eq!(rig.duties(), [100; 3]);
    assert_eq!(rig.kraken.state().changes(), 0); // its control is off
}

#[test]
fn hot_coolant_runs_the_case_fans_full_whatever_they_follow() {
    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, ..Default::default() }.with_case_source(CurveSource::GraphicsCard));
    rig.steps(2);
    assert_eq!(rig.duties(), [25; 3]);
    rig.kraken.state().model.coolant = 50.0;
    rig.steps(1);
    assert_eq!(rig.duties(), [100; 3]);
}

#[test]
fn case_fans_keep_a_briefly_missing_source_and_run_full_when_it_stays_away() {
    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, ..Default::default() }.with_case_source(CurveSource::GraphicsCard));
    rig.steps(2);
    *lock(&rig.card) = None;
    rig.steps(2);
    assert_eq!(rig.duties(), [25; 3]);
    rig.steps(4);
    assert_eq!(rig.duties(), [100; 3]);
    assert_eq!(rig.last.fan_controller.as_ref().unwrap().state, ControlState::FullSpeed);
    assert!(rig.says("The graphics card temperature isn't available, so the case fans run at full speed."));
}

#[test]
fn case_fans_are_left_at_their_closed_speed() {
    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, ..Default::default() });
    rig.steps(2);
    assert_eq!(rig.duties(), [25; 3]);
    rig.change(|s| s.control_case_fans = false);
    assert!(rig.engine.active(&rig.orders));
    rig.steps(1);
    assert_eq!(rig.duties(), [40; 3]);
    assert!(!rig.engine.active(&rig.orders));
    let writes = rig.fans.state().changes();
    rig.steps(2);
    assert_eq!(rig.fans.state().changes(), writes);
}

#[test]
fn stopping_leaves_the_case_fans_at_their_closed_speed() {
    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, case_fans_when_closed: 55, ..Default::default() });
    rig.steps(2);
    rig.stop.set();
    assert!(rig.engine.step(&rig.orders).is_none());
    assert_eq!(rig.duties(), [25; 3]);
    rig.engine.close_devices();
    assert_eq!(rig.duties(), [55; 3]);
}

#[test]
fn a_stopped_case_fan_is_reported() {
    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, ..Default::default() });
    rig.steps(2);
    rig.fans.state().model.stopped = [false, true, true]; // the third channel has no fan
    rig.steps(4);
    assert!(!rig.says("isn't turning"));
    rig.steps(2);
    assert!(rig.says("Case fan 2 isn't turning.") && !rig.says("Case fan 3"));
}

#[test]
fn curves_changed_by_something_else_are_restored_three_times() {
    let mut rig = Rig::new(CoolingSettings { control_kraken: true, ..Default::default() });
    rig.steps(3);
    for _ in 0..3 {
        rig.kraken.state().model.pump = [80; 40];
        rig.steps(4);
        assert_eq!(rig.stored(), rig.wanted());
    }
    rig.kraken.state().model.pump = [80; 40];
    rig.steps(5);
    assert_eq!(rig.stored()[0], [80; 40]);
    assert_eq!(rig.kraken_state(), ControlState::Failed);
    assert!(rig.says("Something else keeps changing the Kraken's speeds"));
    rig.change(|s| *s = s.clone().with_preset(CoolingPreset::Balanced));
    rig.steps(1);
    assert_eq!(rig.stored(), rig.wanted());
    assert_eq!(rig.kraken_state(), ControlState::Following);
}

#[test]
fn an_unplugged_kraken_is_found_again_and_gets_its_curves_back() {
    let mut rig = Rig::new(CoolingSettings { control_kraken: true, ..Default::default() });
    rig.steps(2);
    rig.kraken.state().unplugged = true;
    while !rig.engine.kraken.as_ref().unwrap().device.link.lost() {
        std::thread::yield_now();
    }
    rig.steps(2);
    assert_eq!(rig.last.kraken, None);
    // It lost power, so its curves are the ones it ships with.
    rig.kraken.state().model.pump = [70; 40];
    rig.kraken.state().unplugged = false;
    rig.steps(6);
    assert_eq!(rig.stored(), rig.wanted());
    assert_eq!(rig.kraken.state().writes_of(0x70).iter().filter(|w| w[1] == 0x02).count(), 2);
}

#[test]
fn a_silent_controller_is_set_up_only_when_soltex_may_write() {
    let mut reading = Rig::watching();
    reading.fans.state().streams = false;
    reading.steps(1);
    assert_eq!(reading.fans.state().changes(), 0);

    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, ..Default::default() });
    rig.fans.state().streams = false;
    rig.steps(2);
    let asked = |kind: u8| rig.fans.state().writes_of(0x60).iter().filter(|w| w[1] == kind).count();
    // Once to make it report, once more with the search for fans.
    assert_eq!((asked(0x02), asked(0x03)), (2, 1));
    assert_eq!(rig.duties(), [25; 3]);
}

#[test]
fn a_kraken_that_lost_power_is_started_before_its_sensor_is_judged() {
    let cold = |rig: &Rig| {
        let mut state = rig.kraken.state();
        (state.streams, state.model.cold) = (false, true);
    };
    let mut reading = Rig::watching();
    cold(&reading);
    reading.steps(2);
    assert_eq!(reading.kraken.state().changes(), 0); // only asked, never started

    let mut rig = Rig::new(CoolingSettings { control_kraken: true, ..Default::default() });
    cold(&rig);
    rig.steps(2);
    assert_eq!(rig.stored(), rig.wanted());
    assert_eq!(rig.kraken.state().writes_of(0x72).len(), 2, "A cold Kraken was sent to full speed instead of being started.");
    assert_eq!(rig.kraken_state(), ControlState::Following);
}

#[test]
fn a_fan_plugged_into_a_free_port_is_found_when_soltex_starts_driving() {
    let mut reading = Rig::watching();
    reading.fans.state().model.after_search = Some([2; 3]);
    reading.steps(2);
    assert!(reading.fans.state().writes_of(0x60).is_empty());
    assert_eq!(reading.last.fan_controller.as_ref().unwrap().fans[2].kind, FanKind::None);

    let mut rig = Rig::new(CoolingSettings { control_case_fans: true, ..Default::default() });
    rig.fans.state().model.after_search = Some([2; 3]);
    rig.steps(3);
    assert_eq!(rig.fans.state().writes_of(0x60).iter().filter(|w| w[1] == 0x03).count(), 1); // once per connection
    assert_eq!(rig.last.fan_controller.as_ref().unwrap().fans[2].kind, FanKind::Pwm);
    assert_eq!(rig.duties(), [25; 3]); // set right after the search reset them
}

#[test]
fn the_helper_gets_its_config_and_gets_it_again_after_it_restarts() {
    let mut rig = Rig::new(CoolingSettings { control_board_fans: true, ..Default::default() });
    let configures = rig.link.configures.clone();
    let configures = || configures.load(Ordering::SeqCst);
    let state = rig.link.state.clone();
    *lock(&state) = HelperState::Running;
    rig.steps(1);
    assert_eq!(configures(), 1);
    assert!(rig.last.board.reading.as_ref().unwrap().following && lock(&rig.board).duty.contains_key("cpu"));
    rig.steps(2);
    assert_eq!(configures(), 1);
    *lock(&state) = HelperState::NotAnswering;
    rig.steps(1);
    assert_eq!(rig.last.board.state, HelperState::NotAnswering);
    assert!(rig.says("The cooling helper isn't answering."));
    *lock(&state) = HelperState::Running;
    rig.steps(1);
    assert_eq!(configures(), 2);
    rig.orders.refresh_board = true;
    rig.steps(1);
    assert_eq!(configures(), 3);
    rig.change(|s| s.control_board_fans = false);
    rig.steps(1);
    assert_eq!(configures(), 4);
    assert!(lock(&rig.board).duty.is_empty() && lock(&rig.board).auto.contains("cpu"));
    assert!(!rig.engine.active(&rig.orders));
}

/// The helper keeps its config, so one that is starting while control is turned off would drive the fans again.
#[test]
fn a_helper_that_was_not_answering_still_hears_that_control_was_turned_off() {
    let mut rig = Rig::new(CoolingSettings { control_board_fans: true, ..Default::default() });
    let state = rig.link.state.clone();
    *lock(&state) = HelperState::Running;
    rig.steps(1);
    *lock(&state) = HelperState::NotAnswering;
    rig.change(|s| s.control_board_fans = false);
    rig.steps(2);
    assert!(rig.engine.active(&rig.orders) && !rig.says("isn't answering"));
    *lock(&state) = HelperState::Running;
    rig.steps(1);
    assert!(!rig.link.controller.config().enabled && !rig.engine.active(&rig.orders));
}

#[test]
fn problems_from_the_helper_are_passed_on() {
    let mut rig = Rig::new(CoolingSettings { control_board_fans: true, ..Default::default() });
    *lock(&rig.link.state) = HelperState::Running;
    lock(&rig.board).cpu = None;
    rig.steps(1);
    let problem = &rig.last.problems[0];
    assert_eq!(problem.severity, ProblemSeverity::Critical);
    assert_eq!(problem.message, "The processor temperature isn't available, so the motherboard fans run at full speed.");
}
