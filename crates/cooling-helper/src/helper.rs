//! The service's work: a step every two seconds, and Soltex's requests on the pipe.

use std::sync::Arc;
use std::time::Duration;

use soltex_cooling::{BoardController, BoardPipeServer, Clock, SystemClock};

use crate::files::Files;
use crate::hardware::{Board, Log, Machine, ThisPc};
use crate::installer;
use crate::journal::Journal;
use crate::service::{ServiceManager, Signal};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const STEP: Duration = Duration::from_secs(2);
const SOLTEX_CHECK: Duration = Duration::from_secs(5 * 60);
const PIPE_RETRY: Duration = Duration::from_secs(10);

/// Runs until Windows stops the service. However it ends, the headers go back to the BIOS.
pub fn serve(signal: &Signal) {
    let Ok(files) = Files::installed() else { return };
    // The version before left the folder above open to everyone, which keeps Soltex's other administrator parts out of it.
    if let Err(error) = files.protect_data() {
        files.log(&format!("The settings folder couldn't be protected: {error}"));
    }
    let start_pipe = {
        let (files, signal) = (files.clone(), signal.clone());
        move |controller: &Arc<BoardController>| {
            let (files, signal) = (files.clone(), signal.clone());
            let save = Arc::new(move |config: &_| {
                if let Err(error) = files.save_config(config) {
                    files.log(&format!("The settings couldn't be saved: {error}"));
                }
                signal.wake();
            });
            BoardPipeServer::start(controller.clone(), save)
        }
    };
    let remove = || installer::remove_self(&files, &ServiceManager);
    let wait = |time| signal.wait(time);
    run(&files, Box::new(ThisPc), &(Arc::new(SystemClock::default()) as Arc<dyn Clock>), &start_pipe, &remove, &wait);
}

/// `start_pipe` opens the pipe, `remove` uninstalls the helper, and `wait` passes the time between steps, returning false
/// once the service has to stop.
fn run<P>(
    files: &Files,
    machine: Box<dyn Machine>,
    clock: &Arc<dyn Clock>,
    start_pipe: &dyn Fn(&Arc<BoardController>) -> std::io::Result<P>,
    remove: &dyn Fn(),
    wait: &dyn Fn(Duration) -> bool,
) {
    files.log(&format!("Started {VERSION}."));
    let log: Log = {
        let files = files.clone();
        Arc::new(move |line: &str| files.log(line))
    };
    let board = Board::new(machine, clock.clone(), Some(Journal::new(files.journal())), log);
    // Declared before the pipe, so the pipe closes first. Dropping it gives the headers back, also when a step panics.
    let controller = Arc::new(BoardController::new(Box::new(board), VERSION, clock.clone()));
    controller.configure(files.load_config());
    let mut pipe = None;
    let mut pipe_failed = false;
    let mut next_pipe = clock.now();
    let mut next_check = clock.now();
    let mut missing = 0;
    let mut problems: Vec<String> = Vec::new();
    loop {
        let now = clock.now();
        if pipe.is_none() && now >= next_pipe {
            next_pipe = now + PIPE_RETRY;
            match start_pipe(&controller) {
                Ok(started) => pipe = Some(started),
                // Another program has the name, or a helper that is just stopping. The fans don't need it.
                Err(error) if !pipe_failed => {
                    pipe_failed = true;
                    files.log(&format!("Soltex can't reach the helper yet: {error}"));
                }
                Err(_) => {}
            }
        }
        controller.step();
        let found = controller.reading().problems;
        if found != problems {
            found.iter().filter(|problem| !problems.contains(problem)).for_each(|problem| files.log(problem));
            problems = found;
        }
        if now >= next_check {
            next_check = now + SOLTEX_CHECK;
            // Twice, so an update that is replacing Soltex.exe doesn't count.
            missing = if files.soltex_installed() { 0 } else { missing + 1 };
            if missing >= 2 {
                files.log("Soltex is no longer installed; removing the helper.");
                let left = controller.release_all();
                left.iter().for_each(|problem| files.log(problem));
                drop(pipe);
                remove();
                return;
            }
        }
        if !wait(STEP) {
            break;
        }
    }
    let left = controller.release_all();
    left.iter().for_each(|problem| files.log(problem));
    drop(pipe);
    files.log(if left.is_empty() { "Stopped; the BIOS controls the fans." } else { "Stopped." });
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Mutex;

    use soltex_cooling::{BoardConfig, FanCurve};

    use super::*;
    use crate::chip::fakes::{FakeNuvoton, Shared};
    use crate::cpu::Processor;
    use crate::files::tests::Temporary;
    use crate::hardware::Parts;
    use crate::names::BoardName;

    #[derive(Default)]
    struct ManualClock(Mutex<Duration>);

    impl Clock for ManualClock {
        fn now(&self) -> Duration {
            *self.0.lock().unwrap()
        }
    }

    struct Warm;

    impl Processor for Warm {
        fn temperature(&mut self) -> Result<f64, String> {
            Ok(50.0)
        }
    }

    struct Pc(Shared<FakeNuvoton>);

    impl Machine for Pc {
        fn board(&self) -> BoardName {
            BoardName::default()
        }
        fn open(&self) -> Result<Parts, String> {
            Ok(Parts { slots: vec![Box::new(self.0.clone())], processor: Some(Box::new(Warm)) })
        }
    }

    struct Rig {
        folder: Temporary,
        chip: Shared<FakeNuvoton>,
        clock: Arc<ManualClock>,
        removed: Cell<bool>,
        pipes: RefCell<Vec<bool>>,
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let folder = Temporary::new(name);
            let config = BoardConfig { enabled: true, curve: FanCurve::new(&[(20, 50), (89, 50)]), ..BoardConfig::default() };
            folder.1.save_config(&config).unwrap();
            let mut chip = FakeNuvoton::new(0xD42B, 0x290);
            chip.registers.insert(0x102, 0x40);
            chip.registers.insert(0x4C0, 4);
            Self { folder, chip: Shared::new(chip), clock: Arc::default(), removed: Cell::new(false), pipes: RefCell::default() }
        }

        /// Runs the service's work for `steps`; `each` sees every wait.
        fn run(&self, steps: u32, each: &dyn Fn(u32)) {
            let done = Cell::new(0);
            let wait = |time| {
                *self.clock.0.lock().unwrap() += time;
                done.set(done.get() + 1);
                each(done.get());
                done.get() < steps
            };
            let pipe = |_: &Arc<BoardController>| {
                let taken = self.pipes.borrow_mut().pop().unwrap_or_default();
                if taken { Err(io::Error::from(io::ErrorKind::PermissionDenied)) } else { Ok(()) }
            };
            let clock: Arc<dyn Clock> = self.clock.clone();
            run(&self.folder.1, Box::new(Pc(self.chip.clone())), &clock, &pipe, &|| self.removed.set(true), &wait);
        }

        fn mode(&self) -> u8 {
            self.chip.lock().registers[&0x102]
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.folder.1.data.join("helper.log")).unwrap()
        }
    }

    #[test]
    fn the_saved_config_is_followed_until_the_service_stops() {
        let rig = Rig::new("serve");
        rig.run(5, &|_| assert_eq!(rig.mode(), 0x00));
        assert_eq!(rig.mode(), 0x40);
        let log = rig.log();
        let lines: Vec<&str> = log.lines().filter_map(|line| line.split_once("  ").map(|(_, text)| text)).collect();
        assert_eq!(lines, ["Started 2.0.0.", "Stopped; the BIOS controls the fans."]);
        assert!(!rig.removed.get());
    }

    #[test]
    fn a_panic_gives_the_headers_back_too() {
        let rig = Rig::new("panic");
        let run = || {
            rig.run(5, &|step| {
                if step == 2 {
                    assert_eq!(rig.mode(), 0x00);
                    std::panic::resume_unwind(Box::new("test"));
                }
            });
        };
        assert!(catch_unwind(AssertUnwindSafe(run)).is_err());
        assert_eq!(rig.mode(), 0x40);
    }

    #[test]
    fn the_helper_goes_once_soltex_is_gone_twice() {
        let rig = Rig::new("gone");
        rig.folder.1.save_install(&rig.folder.0.join("Soltex.exe")).unwrap();
        let steps = Cell::new(0);
        rig.run(1000, &|step| {
            steps.set(step);
            assert!(!rig.removed.get());
        });
        assert!(rig.removed.get());
        assert_eq!(steps.get(), 150, "five minutes of steps between the two looks");
        assert_eq!(rig.mode(), 0x40, "the headers go back before the helper is removed");
        assert!(rig.log().contains("Soltex is no longer installed; removing the helper."));
    }

    #[test]
    fn an_update_that_replaces_soltex_does_not_count() {
        let rig = Rig::new("update");
        let app = rig.folder.0.join("Soltex.exe");
        rig.folder.1.save_install(&app).unwrap();
        rig.run(400, &|step| {
            if step == 3 {
                std::fs::write(&app, "").unwrap();
            }
        });
        assert!(!rig.removed.get());
    }

    #[test]
    fn problems_are_logged_once_and_a_taken_pipe_is_tried_again() {
        let rig = Rig::new("problems");
        *rig.pipes.borrow_mut() = vec![true, true];
        rig.run(30, &|step| {
            if step == 5 {
                rig.chip.lock().gone = true;
            }
        });
        let log = rig.log();
        let lines: Vec<&str> = log.lines().filter_map(|line| line.split_once("  ").map(|(_, text)| text)).collect();
        let silent = "The fan chip isn't answering.";
        assert_eq!(lines[0], "Started 2.0.0.");
        assert!(lines[1].starts_with("Soltex can't reach the helper yet: "));
        // Every problem once, however long it lasts, and no claim that the BIOS has the fans.
        let expected = [
            silent.to_owned(),
            "The processor temperature isn't available, so the motherboard fans run at full speed.".into(),
            format!("Fan #1 didn't take its new speed: {silent}"),
            format!("Fan #1 didn't go back to the BIOS curve yet: {silent}"),
            "Stopped.".into(),
            format!("A fan header didn't go back to the BIOS curve: {silent}"),
        ];
        assert_eq!(lines[2..], expected);
        assert!(rig.pipes.borrow().is_empty());
        assert!(rig.folder.1.journal().exists(), "the next helper has to know what to put back");
    }
}
