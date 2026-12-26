//! The service's thread. What a step does is tested in `engine_tests`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use super::*;
use crate::board::BoardController;
use crate::fakes::{
    FakeBoard, FakeBus, FakeConflicts, FakeFans, FakeGraphics, FakeKraken, FakeLink, fake_fans, fake_kraken, task_conflict,
};

struct Rig {
    service: CoolingService,
    kraken: Arc<FakeKraken>,
    fans: Arc<FakeFans>,
    conflicts: Arc<FakeConflicts>,
    changes: Arc<AtomicU32>,
}

fn start(settings: CoolingSettings, conflicts: FakeConflicts) -> Rig {
    let (kraken, fans, conflicts) = (fake_kraken(), fake_fans(), Arc::new(conflicts));
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let (board, _) = FakeBoard::new();
    let link = FakeLink::new(BoardController::new(Box::new(board), "2.0.0", clock.clone()), HelperState::NotInstalled);
    let parts = CoolingParts {
        bus: Box::new(FakeBus::of(&kraken, &fans)),
        graphics: Box::new(FakeGraphics(Arc::new(Mutex::new(Some(40.0))))),
        conflicts: conflicts.clone(),
        board: Box::new(link),
        clock,
    };
    let changes = Arc::new(AtomicU32::new(0));
    let changed = {
        let changes = changes.clone();
        Arc::new(move || {
            changes.fetch_add(1, Ordering::SeqCst);
        })
    };
    let service = CoolingService::start(parts, settings, changed).unwrap();
    Rig { service, kraken, fans, conflicts, changes }
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn it_sleeps_until_the_page_opens_and_closes_the_devices_after() {
    let rig = start(CoolingSettings::default(), FakeConflicts::default());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(rig.changes.load(Ordering::SeqCst), 0);
    assert_eq!(rig.service.snapshot(), CoolingSnapshot::default());
    rig.service.set_watching(true);
    wait("The devices were not read.", || rig.service.snapshot().kraken.is_some_and(|k| k.coolant.is_some()));
    assert!(rig.changes.load(Ordering::SeqCst) > 0);
    rig.service.set_watching(false);
    wait("The devices were not closed.", || !rig.kraken.is_open() && !rig.fans.is_open());
    assert_eq!((rig.kraken.state().changes(), rig.fans.state().changes()), (0, 0));
}

#[test]
fn new_settings_are_followed_and_dropping_it_leaves_the_case_fans_safe() {
    let rig = start(CoolingSettings::default(), FakeConflicts::default());
    let settings = CoolingSettings { control_case_fans: true, case_fans_when_closed: 3, ..Default::default() };
    rig.service.apply(settings);
    assert_eq!(rig.service.settings().case_fans_when_closed, 25, "The settings weren't made safe.");
    wait("The case fans were not driven.", || rig.service.snapshot().fan_controller.is_some_and(|f| f.state == ControlState::Following));
    rig.service.apply(CoolingSettings { control_case_fans: true, case_fans_when_closed: 45, ..Default::default() });
    let steps = rig.changes.load(Ordering::SeqCst);
    wait("The new settings were not followed.", || rig.changes.load(Ordering::SeqCst) > steps);
    let begin = Instant::now();
    drop(rig.service);
    assert!(begin.elapsed() < Duration::from_secs(10));
    assert_eq!(rig.fans.state().model.duty, [45; 3]);
    assert!(rig.fans.state().violations.is_empty() && !rig.fans.is_open());
}

#[test]
fn a_second_copy_reads_and_leaves_the_helper_alone() {
    let all = CoolingSettings { control_kraken: true, control_case_fans: true, control_board_fans: true, ..Default::default() }.only_read();
    assert_eq!(all, CoolingSettings::default());
    let (board, _) = FakeBoard::new();
    let link = FakeLink::new(BoardController::new(Box::new(board), "2.0.0", Arc::new(SystemClock::default())), HelperState::Running);
    let (controller, configures) = (Arc::clone(&link.controller), Arc::clone(&link.configures));
    controller.configure(CoolingSettings { control_board_fans: true, ..Default::default() }.board_config());
    let (mut looks, stop) = (OnlyLooks(Box::new(link)), Event::new().unwrap());
    assert!(looks.read(&stop).is_some() && looks.configure(&all.board_config(), &stop));
    assert_eq!(configures.load(Ordering::SeqCst), 0);
    assert!(controller.config().enabled, "the other copy still drives them");
}

#[test]
fn turning_a_task_off_lets_soltex_take_over() {
    let conflicts = FakeConflicts::default();
    lock(&conflicts.items).push(task_conflict());
    let rig = start(CoolingSettings { control_kraken: true, ..Default::default() }, conflicts);
    wait("The task was not found.", || !rig.service.snapshot().conflicts.is_empty());
    rig.service.turn_off(&task_conflict()).unwrap();
    wait("The curves were not stored.", || rig.kraken.state().writes_of(0x72).len() == 2);
    assert!(rig.conflicts.searches.load(Ordering::SeqCst) >= 2);
}
