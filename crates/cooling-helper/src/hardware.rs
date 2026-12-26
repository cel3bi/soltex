//! The motherboard's fan headers and the processor's temperature, put together for the control loop.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use soltex_cooling::{BoardHardware, BoardHeader, BoardSample, Clock, FAN_MINIMUM, FULL};
use soltex_win::registry::{self, Hive};

use crate::chip::{Chip, Setting, detect};
use crate::cpu::{Kind, Processor, Sensor};
use crate::journal::{Entry, Journal};
use crate::names::{BoardName, Name, is_pump};
use crate::pawnio::{LPC_IO, PawnIoModule};
use crate::ports::{LpcPorts, Ports};

/// PawnIO may start after the helper, or be installed later.
const RETRY: Duration = Duration::from_secs(10);

/// What the PC gives access to.
pub struct Parts {
    /// The places to look for a fan chip.
    pub slots: Vec<Box<dyn Ports>>,
    pub processor: Option<Box<dyn Processor>>,
}

pub trait Machine: Send {
    fn board(&self) -> BoardName;
    fn open(&self) -> Result<Parts, String>;
}

/// This PC, through PawnIO.
pub struct ThisPc;

impl Machine for ThisPc {
    fn board(&self) -> BoardName {
        let text = |name| registry::read_text(Hive::LocalMachine, r"HARDWARE\DESCRIPTION\System\BIOS", name).unwrap_or_default();
        BoardName { maker: text("BaseBoardManufacturer"), product: text("BaseBoardProduct") }
    }

    fn open(&self) -> Result<Parts, String> {
        let mut slots: Vec<Box<dyn Ports>> = Vec::new();
        for slot in 0..LpcPorts::SLOTS.len() {
            slots.push(Box::new(LpcPorts::open(Box::new(PawnIoModule::load(LPC_IO)?), slot)?));
        }
        // Without a temperature the fans can still be shown, and run at full speed when they are driven.
        let sensor = |kind: Kind| Sensor::new(kind, Box::new(PawnIoModule::load(kind.module())?));
        let processor = Kind::detect().and_then(|kind| sensor(kind).ok());
        Ok(Parts { slots, processor: processor.map(|sensor| Box::new(sensor) as Box<dyn Processor>) })
    }
}

struct Fitted {
    chip: Box<dyn Chip>,
    /// Counts chips of the same kind.
    index: usize,
    names: Vec<Name>,
    /// How each driven header was set before.
    taken: BTreeMap<usize, Setting>,
}

struct Opened {
    chips: Vec<Fitted>,
    processor: Option<Box<dyn Processor>>,
}

/// Where the helper tells what happened.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Board {
    machine: Box<dyn Machine>,
    clock: Arc<dyn Clock>,
    journal: Option<Journal>,
    log: Log,
    name: BoardName,
    opened: Result<Opened, String>,
    tried: Option<Duration>,
    journal_failed: bool,
}

impl Board {
    /// Without a `journal`, headers left driven by a helper that was cut off stay as they are.
    pub fn new(machine: Box<dyn Machine>, clock: Arc<dyn Clock>, journal: Option<Journal>, log: Log) -> Self {
        let name = machine.board();
        Self { machine, clock, journal, log, name, opened: Err(String::new()), tried: None, journal_failed: false }
    }

    fn open(&mut self) -> Result<&mut Opened, String> {
        let now = self.clock.now();
        if self.opened.is_err() && self.tried.is_none_or(|at| now.saturating_sub(at) >= RETRY) {
            self.tried = Some(now);
            self.opened = self.look();
            if self.opened.is_ok() {
                self.give_back_left_over();
            }
        }
        self.opened.as_mut().map_err(|problem| problem.clone())
    }

    fn look(&self) -> Result<Opened, String> {
        let parts = self.machine.open()?;
        let mut chips: Vec<Fitted> = Vec::new();
        for ports in parts.slots {
            let Some(chip) = detect(ports)? else { continue };
            let index = chips.iter().filter(|other| other.chip.key() == chip.key()).count();
            chips.push(Fitted { chip, index, names: Vec::new(), taken: BTreeMap::new() });
        }
        Ok(Opened { chips, processor: parts.processor })
    }

    /// A helper that was cut off left its headers at their last duty.
    fn give_back_left_over(&mut self) {
        let left = self.journal.as_ref().map(Journal::left_over).unwrap_or_default();
        let Ok(opened) = &mut self.opened else { return };
        if left.is_empty() {
            return;
        }
        for Entry { chip, index, header, before } in left {
            let Some(fitted) = opened.chips.iter_mut().find(|f| f.chip.key() == chip && f.index == index) else { continue };
            // One on the board's own curve was set up afresh since, for example while the PC slept.
            let result = fitted
                .chip
                .setting(header)
                .and_then(|now| if fitted.chip.is_manual(now) && now != before { fitted.chip.restore(header, before) } else { Ok(()) });
            match result {
                Ok(()) => (self.log)("A fan header the helper had left driven is back on the BIOS curve."),
                Err(problem) => {
                    (self.log)(&format!("A fan header the helper had left driven isn't back on the BIOS curve yet: {problem}"));
                    fitted.taken.insert(header, before);
                }
            }
        }
        self.save_journal();
    }

    fn save_journal(&mut self) {
        let (Some(journal), Ok(opened)) = (&self.journal, &self.opened) else { return };
        let headers = opened.chips.iter().flat_map(|fitted| {
            let (chip, index) = (fitted.chip.key(), fitted.index);
            fitted.taken.iter().map(move |(header, before)| Entry { chip: chip.into(), index, header: *header, before: *before })
        });
        let result = journal.save(headers.collect());
        // Fans are worth more than the journal, so this doesn't stop anything.
        if let Err(error) = &result
            && !self.journal_failed
        {
            (self.log)(&format!("How the fan headers were set before couldn't be saved: {error}"));
        }
        self.journal_failed = result.is_err();
    }

    fn find(&mut self, id: &str) -> Option<(&mut Fitted, usize)> {
        let opened = self.opened.as_mut().ok()?;
        opened.chips.iter_mut().find_map(|fitted| {
            let start = format!("/lpc/{}/{}/control/", fitted.chip.key(), fitted.index);
            let header: usize = id.strip_prefix(&start)?.parse().ok()?;
            Some((fitted, header))
        })
    }

    fn give_back(&mut self, id: &str) -> Result<(), String> {
        let Some((fitted, header)) = self.find(id) else { return Ok(()) };
        let Some(before) = fitted.taken.get(&header).copied() else { return Ok(()) };
        // One that isn't in manual mode any more was set up afresh by the board, so there is nothing to put back.
        let now = fitted.chip.setting(header)?;
        if now != before && fitted.chip.is_manual(now) {
            fitted.chip.restore(header, before)?;
        }
        fitted.taken.remove(&header);
        self.save_journal();
        Ok(())
    }
}

impl BoardHardware for Board {
    fn read(&mut self) -> Result<BoardSample, String> {
        let name = self.name.clone();
        let opened = self.open()?;
        let mut sample = BoardSample { board: name.title(), ..BoardSample::default() };
        for fitted in &mut opened.chips {
            let (key, index) = (fitted.chip.key(), fitted.index);
            sample.chip.get_or_insert_with(|| fitted.chip.name().into());
            let headers = fitted.chip.read()?;
            if fitted.names.len() != headers.len() {
                fitted.names = name.headers(key, index, headers.len());
            }
            for (number, (header, name)) in headers.into_iter().zip(&fitted.names).enumerate().filter(|(_, (_, name))| name.present) {
                let controllable = name.controllable && header.duty.is_some();
                // A driven header that is back on the board's curve has no duty of ours, so it is set again.
                let lost = fitted.taken.contains_key(&number) && !header.manual;
                sample.headers.push(BoardHeader {
                    id: format!("/lpc/{key}/{index}/{}/{number}", if controllable { "control" } else { "fan" }),
                    name: name.text.clone(),
                    rpm: header.rpm,
                    duty: header.duty.filter(|_| !lost),
                    controllable,
                    is_pump: is_pump(&name.text),
                    managed: false,
                });
            }
        }
        sample.cpu_temperature = opened.processor.as_mut().and_then(|processor| processor.temperature().ok());
        Ok(sample)
    }

    fn set_duty(&mut self, id: &str, duty: i32) -> Result<(), String> {
        let Some((fitted, header)) = self.find(id) else { return Err("The header is gone.".into()) };
        let now = fitted.chip.setting(header)?;
        // The board set it up afresh, for example while the PC slept: that is what it gets back.
        if !fitted.taken.contains_key(&header) || !fitted.chip.is_manual(now) {
            fitted.taken.insert(header, now);
            // On disk before the first write to the chip.
            self.save_journal();
        }
        let Some((fitted, header)) = self.find(id) else { return Err("The header is gone.".into()) };
        fitted.chip.drive(header, duty.clamp(FAN_MINIMUM, FULL))
    }

    fn set_auto(&mut self, id: &str) -> Result<(), String> {
        self.give_back(id)
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        let Ok(opened) = &self.opened else { return };
        let held = opened.chips.iter().flat_map(|fitted| {
            let (key, index) = (fitted.chip.key(), fitted.index);
            fitted.taken.keys().map(move |header| format!("/lpc/{key}/{index}/control/{header}"))
        });
        for id in held.collect::<Vec<_>>() {
            if let Err(problem) = self.give_back(&id) {
                (self.log)(&format!("A fan header didn't go back to the BIOS curve: {problem}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use soltex_cooling::{BoardConfig, BoardController, FanCurve};

    use super::*;
    use crate::chip::fakes::{Empty, FakeIte, FakeNuvoton, Shared};

    #[derive(Default)]
    struct ManualClock(Mutex<Duration>);

    impl Clock for ManualClock {
        fn now(&self) -> Duration {
            *self.0.lock().unwrap()
        }
    }

    impl ManualClock {
        fn advance(&self, seconds: u64) {
            *self.0.lock().unwrap() += Duration::from_secs(seconds);
        }
    }

    struct FakeProcessor(Arc<Mutex<Option<f64>>>);

    impl Processor for FakeProcessor {
        fn temperature(&mut self) -> Result<f64, String> {
            self.0.lock().unwrap().ok_or_else(|| "No reading.".into())
        }
    }

    /// A PC with one fan chip whose helper can be killed and started again.
    #[derive(Clone)]
    struct FakePc {
        chip: Shared<FakeNuvoton>,
        cpu: Arc<Mutex<Option<f64>>>,
        driver: Arc<Mutex<bool>>,
        clock: Arc<ManualClock>,
        folder: PathBuf,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Machine for FakePc {
        fn board(&self) -> BoardName {
            BoardName { maker: "ASUSTeK COMPUTER INC.".into(), product: "Test Board".into() }
        }
        fn open(&self) -> Result<Parts, String> {
            if !*self.driver.lock().unwrap() {
                return Err("PawnIO isn't running.".into());
            }
            let slots: Vec<Box<dyn Ports>> = vec![Box::new(self.chip.clone()), Box::new(Empty(0x4E))];
            Ok(Parts { slots, processor: Some(Box::new(FakeProcessor(self.cpu.clone()))) })
        }
    }

    impl FakePc {
        fn new(name: &str) -> Self {
            let mut chip = FakeNuvoton::new(0xD42B, 0x290);
            // Two fans turn; the first is on a BIOS curve, the second fixed at 80% by the BIOS.
            for (register, value) in [(0x102, 0x41), (0x001, 100), (0x4C0, 4), (0x302, 0x02), (0x309, 204), (0x011, 204), (0x4C4, 3)] {
                chip.registers.insert(register, value);
            }
            let folder = std::env::temp_dir().join(format!("soltex-board-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Self {
                chip: Shared::new(chip),
                cpu: Arc::new(Mutex::new(Some(40.0))),
                driver: Arc::new(Mutex::new(true)),
                clock: Arc::default(),
                folder,
                log: Arc::default(),
            }
        }
        fn start(&self) -> Board {
            let log = self.log.clone();
            let journal = Journal::new(self.folder.join("headers.json"));
            Board::new(
                Box::new(self.clone()),
                self.clock.clone(),
                Some(journal),
                Arc::new(move |line| log.lock().unwrap().push(line.into())),
            )
        }
        fn controlled(&self) -> BoardController {
            let controller = BoardController::new(Box::new(self.start()), "2.0.0", self.clock.clone());
            controller.configure(BoardConfig {
                enabled: true,
                curve: FanCurve::new(&[(20, 25), (60, 45), (90, 100)]),
                ..BoardConfig::default()
            });
            controller
        }
        fn step(&self, controller: &BoardController, count: usize) {
            for _ in 0..count {
                self.clock.advance(2);
                controller.step();
            }
        }
        fn register(&self, register: u16) -> u8 {
            self.chip.lock().registers.get(&register).copied().unwrap_or_default()
        }
        fn writes(&self) -> Vec<(u16, u8)> {
            std::mem::take(&mut self.chip.lock().writes)
        }
        fn journaled(&self) -> bool {
            self.folder.join("headers.json").exists()
        }
    }

    impl Drop for FakePc {
        fn drop(&mut self) {
            if Arc::strong_count(&self.clock) <= 1 {
                let _ = std::fs::remove_dir_all(&self.folder);
            }
        }
    }

    const FIRST: &str = "/lpc/nct6798d/0/control/0";
    const THIRD: &str = "/lpc/nct6798d/0/control/2";

    #[test]
    fn headers_keep_the_ids_and_names_they_always_had() {
        let pc = FakePc::new("ids");
        let sample = pc.start().read().unwrap();
        assert_eq!(
            (sample.board.as_str(), sample.chip.as_deref(), sample.cpu_temperature),
            ("ASUS Test Board", Some("Nuvoton NCT6798D"), Some(40.0))
        );
        assert_eq!(sample.headers.len(), 7);
        let first = BoardHeader {
            id: FIRST.into(),
            name: "Fan #1".into(),
            rpm: 1024,
            duty: Some(39),
            controllable: true,
            ..BoardHeader::default()
        };
        assert_eq!(sample.headers[0], first);
        assert_eq!(sample.headers[2].id, THIRD);
        assert!(pc.writes().is_empty() && !pc.journaled(), "Reading changed something.");
    }

    /// The whole way: the control loop, the journal and the chip's registers.
    #[test]
    fn headers_follow_the_curve_and_go_back_exactly() {
        let pc = FakePc::new("whole");
        let controller = pc.controlled();
        pc.step(&controller, 1);
        // 40 °C asks for 35%: manual mode, then the duty. The third header is in manual mode already.
        assert_eq!(pc.writes(), [(0x102, 0x01), (0x109, 90), (0x309, 90)]);
        assert!(pc.journaled());
        pc.step(&controller, 3);
        assert!(pc.writes().is_empty(), "Nothing changed, but something was written.");
        drop(controller);
        assert_eq!(pc.writes(), [(0x102, 0x41), (0x309, 204), (0x302, 0x02)]);
        assert!(!pc.journaled());
    }

    #[test]
    fn a_missing_temperature_runs_every_driven_header_full() {
        let pc = FakePc::new("full");
        let controller = pc.controlled();
        pc.step(&controller, 1);
        *pc.cpu.lock().unwrap() = None;
        pc.step(&controller, 6);
        assert_eq!((pc.register(0x109), pc.register(0x309)), (255, 255));
        assert!(controller.reading().full_speed);
    }

    #[test]
    fn a_header_the_board_took_back_is_driven_again_and_returned_to_its_new_setting() {
        let pc = FakePc::new("sleep");
        let controller = pc.controlled();
        pc.step(&controller, 1);
        // Waking up, the BIOS set the first header up afresh, now on another curve.
        pc.chip.lock().registers.insert(0x102, 0x20);
        pc.writes();
        pc.step(&controller, 1);
        assert_eq!(pc.writes(), [(0x102, 0x00), (0x109, 90)]);
        drop(controller);
        assert_eq!(pc.register(0x102), 0x20);
    }

    #[test]
    fn a_header_the_board_took_back_is_left_alone_when_control_ends() {
        let pc = FakePc::new("taken-back");
        let mut board = pc.start();
        board.read().unwrap();
        board.set_duty(FIRST, 50).unwrap();
        pc.chip.lock().registers.insert(0x102, 0x20);
        pc.writes();
        board.set_auto(FIRST).unwrap();
        assert!(pc.writes().is_empty());
        assert_eq!(pc.register(0x102), 0x20);
    }

    #[test]
    fn duties_have_a_floor_whoever_asks() {
        let pc = FakePc::new("floor");
        let mut board = pc.start();
        board.read().unwrap();
        board.set_duty(FIRST, 0).unwrap();
        assert_eq!(pc.register(0x109), 64); // 25%
        assert!(board.set_duty("/lpc/nct6798d/0/control/9", 50).is_err());
        assert!(board.set_duty("/lpc/nct6798d/1/control/0", 50).is_err() && board.set_duty("nonsense", 50).is_err());
        assert_eq!(board.set_auto("nonsense"), Ok(()));
    }

    #[test]
    fn a_helper_that_was_killed_is_cleaned_up_after() {
        let pc = FakePc::new("killed");
        let mut board = pc.start();
        board.read().unwrap();
        board.set_duty(FIRST, 30).unwrap();
        board.set_duty(THIRD, 30).unwrap();
        std::mem::forget(board); // killed: nothing on the way out runs
        assert_eq!((pc.register(0x102), pc.register(0x109)), (0x01, 77));
        pc.writes();
        let mut board = pc.start();
        board.read().unwrap();
        assert_eq!(pc.writes(), [(0x102, 0x41), (0x309, 204), (0x302, 0x02)]);
        assert!(!pc.journaled());
        assert_eq!(pc.log.lock().unwrap().len(), 2);
        // What the next helper takes and gives back is the BIOS setting, not the last helper's.
        board.set_duty(FIRST, 60).unwrap();
        drop(board);
        assert_eq!(pc.register(0x102), 0x41);
    }

    #[test]
    fn a_header_that_could_not_be_cleaned_up_keeps_its_journal() {
        let pc = FakePc::new("stuck");
        let mut board = pc.start();
        board.read().unwrap();
        board.set_duty(FIRST, 30).unwrap();
        std::mem::forget(board);
        pc.chip.lock().stuck = Some(0x102);
        let mut board = pc.start();
        board.read().unwrap();
        assert!(pc.journaled());
        // It is taken over with the setting from before the first helper.
        pc.chip.lock().stuck = None;
        board.set_duty(FIRST, 60).unwrap();
        board.set_auto(FIRST).unwrap();
        assert_eq!(pc.register(0x102), 0x41);
        assert!(!pc.journaled());
    }

    #[test]
    fn a_driver_that_comes_later_is_found() {
        let pc = FakePc::new("driver");
        *pc.driver.lock().unwrap() = false;
        let mut board = pc.start();
        assert_eq!(board.read().unwrap_err(), "PawnIO isn't running.");
        *pc.driver.lock().unwrap() = true;
        pc.clock.advance(5);
        assert!(board.read().is_err(), "It is asked again too often.");
        pc.clock.advance(5);
        assert_eq!(board.read().unwrap().headers.len(), 7);
    }

    #[test]
    fn a_busy_bus_at_the_start_is_waited_out() {
        let pc = FakePc::new("busy");
        pc.chip.lock().busy = true;
        let mut board = pc.start();
        assert!(board.read().is_err());
        pc.chip.lock().busy = false;
        pc.clock.advance(10);
        assert!(board.read().is_ok());
        pc.chip.lock().busy = true;
        assert!(board.read().is_err() && board.set_duty(FIRST, 50).is_err());
        pc.chip.lock().busy = false;
        assert!(pc.writes().is_empty());
    }

    /// Boards with two ITE chips: each keeps its own place in the ids.
    #[test]
    fn two_chips_are_told_apart() {
        struct TwoChips(Shared<FakeIte>, Shared<FakeIte>);
        impl Machine for TwoChips {
            fn board(&self) -> BoardName {
                BoardName::default()
            }
            fn open(&self) -> Result<Parts, String> {
                Ok(Parts { slots: vec![Box::new(self.0.clone()), Box::new(self.1.clone())], processor: None })
            }
        }
        let (first, second) = (Shared::new(FakeIte::new(0x8689, 0x2E, 0xA40)), Shared::new(FakeIte::new(0x8695, 0x4E, 0xA60)));
        let machine = TwoChips(first.clone(), second.clone());
        let mut board = Board::new(Box::new(machine), Arc::new(ManualClock::default()), None, Arc::new(|_| {}));
        let sample = board.read().unwrap();
        assert_eq!((sample.board.as_str(), sample.chip.as_deref(), sample.cpu_temperature), ("Unknown", Some("ITE IT8689E"), None));
        assert_eq!(sample.headers.len(), 6 + 3);
        first.lock().writes.clear();
        board.set_duty("/lpc/it87952e/0/control/1", 50).unwrap();
        assert!(first.lock().writes.is_empty());
        assert_eq!(second.lock().writes, [(0x6B, 128)]);
    }
}
