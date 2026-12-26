//! The whole lock, start to finish, as a separate process on a desktop nobody sees. It never locks Windows, signs out or shuts
//! down: it logs that it would have.

use std::path::Path;

use super::*;
use crate::config::{AlarmScreens, AlarmVoice, CountSound, MonitorSetting};
use crate::home::scratch::Scratch;
use crate::sentinel::Watcher;
use crate::testing::Script;
use crate::testing::desktop::{self, Hidden};
use crate::testing::hidden_program::Program;
use crate::world::{SpawnGuard, pretend};
use crate::{displays, picture, preview, start};

impl Lock {
    /// One line of a test's script.
    pub(super) fn drive(&mut self, line: &str) {
        let (what, about) = line.split_once(' ').unwrap_or((line, ""));
        match what {
            "type" => {
                for key in about.chars() {
                    self.input(if key.is_ascii_digit() && !self.words { Input::Digit(key) } else { Input::Char(key) });
                }
            }
            "key" => self.input(match about {
                "Backspace" => Input::Backspace,
                "Enter" => Input::Enter,
                "Escape" => Input::Escape,
                "Key" => Input::Key,
                "Quiet" => Input::Quiet,
                "Pointer" => Input::Pointer,
                other => panic!("no such key: {other}"),
            }),
            "monitors" => {
                self.shared.world.script.as_ref().unwrap().monitors.set(about);
                self.monitors_changed();
            }
            "secure" => self.watch.secure_desktop(),
            "signin" => {
                self.watch.session_lock(true);
                self.watch.session_lock(false);
            }
            "usb" => self.react(self.config.on_usb, "USB plugged in", "Someone plugged something in to your PC while it was locked."),
            "unplugged" => {
                self.react(self.config.on_unplugged, "Charger unplugged", "Someone unplugged your PC's charger while it was locked.");
            }
            "covers" => {
                let mut covers: Vec<String> = self.screens.iter().map(|screen| self.describe(screen)).collect();
                covers.sort();
                self.home.log(format!("Covers: {}", covers.join("; ")));
            }
            "phase" => self.home.log(format!("Phase: {:?}.", self.shared.phase())),
            "shot" => self.shot(&self.prompt, about),
            "monitor-shot" => {
                let (monitor, file) = about.split_once(' ').unwrap();
                self.shot(monitor, file);
            }
            "stall" => crate::drawer::STALL.store(about.parse().unwrap(), Relaxed),
            "hold-loader" => crate::testing::hold_the_loader(Duration::from_millis(about.parse().unwrap())),
            "panic" => panic!("on purpose"),
            // All its windows go with it, and the process stays.
            "end-thread" => unsafe { windows::Win32::System::Threading::ExitThread(0) },
            other => panic!("no such line: {other}"),
        }
    }

    fn describe(&self, screen: &Screen) -> String {
        let mut text = screen.monitor.id.clone();
        if screen.monitor.id == self.prompt {
            text.push('*');
        } else if screen.window.is_see_through() {
            text.push('~');
        }
        if screen.idle.is_some() {
            text.push('+');
        }
        if screen.alarm.is_some() {
            text.push('!');
        }
        text
    }

    fn shot(&self, monitor: &str, file: &str) {
        let screen = self.screens.iter().find(|screen| screen.monitor.id == monitor).unwrap();
        let size = (screen.monitor.area.width as u32, screen.monitor.area.height as u32);
        let now = self.now();
        let view = screen.view((monitor == self.prompt && self.stage.is_showing(now)).then_some(&self.stage));
        let mut image = preview::on_bitmap(size, |paint| view.draw(paint, now)).unwrap();
        image.rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
        picture::save(file.as_ref(), picture::Kind::Png, image.width, image.height, &image.rgba).unwrap();
    }
}

// ---- the process under test ----

/// Not a test: what the others start on their hidden desktop. Does nothing when it's run any other way.
#[test]
#[ignore = "started by the other tests"]
fn the_lock_itself() {
    let Some(folder) = std::env::var_os(FOLDER) else { return };
    assert!(desktop::is_hidden(), "never on a desktop someone is using");
    let given = |name| std::env::var(name).ok().filter(|text| !text.is_empty());
    let arguments: Vec<String> = given(ARGUMENTS).unwrap().split(' ').map(str::to_owned).collect();
    let home = Home::at(PathBuf::from(folder));
    let config = home.load();
    let places = [Some(recordings::kept(&home, &config)), config.copy_dir.map(PathBuf::from)];
    assert!(places.iter().flatten().all(|place| place.starts_with(home.folder())), "recordings stay in the test's own folder");
    let log = home.clone();
    std::panic::set_hook(Box::new(move |panic| log.log(format!("Unhandled error: {}", panic.to_string().replace('\n', " ")))));

    let monitors = Arc::new(displays::pretend::Pretend::new(&given(MONITORS).unwrap()));
    let mode = match arguments[1].as_str() {
        "--try" => Mode::Try,
        "--try-alarm" => Mode::TryAlarm,
        _ => Mode::Test,
    };
    let guarded = home.clone();
    let world = World {
        mode,
        monitors: monitors.clone(),
        webcams: given(CAMERA).map(|_| Arc::new(camera::pretend::Pretend { names: &["Lamp"], problem: None }) as _),
        guard: (mode == Mode::Test).then(|| {
            Arc::new(move |token: &str| {
                std::process::Command::new(std::env::current_exe()?)
                    .args(ITSELF)
                    .env(ARGUMENTS, format!("--vigil --guard {} {token}", std::process::id()))
                    .env(FOLDER, guarded.folder())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
            }) as SpawnGuard
        }),
        max_seconds: given(LASTS).map_or(mode.lasts(), |text| text.parse().ok()),
        countdown_seconds: given(COUNTDOWN).map(|text| text.parse().unwrap()),
        script: Some(Script { file: home.folder().join("drive.txt"), monitors }),
        ..pretend::in_folder(home)
    };
    std::process::exit(start::leave(start::run(world, &arguments, &Nobody)));
}

/// Nobody to show a message to.
struct Nobody;

impl start::Tell for Nobody {
    fn failed(&self, problem: &str) {
        panic!("{problem}");
    }
    fn wants_new_secret(&self) -> bool {
        true
    }
}

const ITSELF: [&str; 4] = ["--exact", "lock::tests::the_lock_itself", "--ignored", "--nocapture"];
const FOLDER: &str = "VIGIL_TEST_FOLDER";
const ARGUMENTS: &str = "VIGIL_TEST_ARGUMENTS";
const MONITORS: &str = "VIGIL_TEST_MONITORS";
const COUNTDOWN: &str = "VIGIL_TEST_COUNTDOWN";
const LASTS: &str = "VIGIL_TEST_LASTS";
const CAMERA: &str = "VIGIL_TEST_CAMERA";

// ---- how ----

const PIN: &str = "246810";
const PASSWORD: &str = "Correct horse 9!";
const THREE: &str = "MAIN 0 0 1920 1080;LEFT -1280 0 1280 1024;TV 1920 0 3840 2160";

#[derive(Clone, Copy)]
struct How {
    arguments: &'static str,
    countdown: Option<i32>,
    monitors: &'static str,
    lasts: Option<u64>,
    camera: bool,
}

const USUAL: How = How { arguments: "--vigil --lock", countdown: Some(4), monitors: "MAIN 0 0 1600 900", lasts: None, camera: false };

/// Only so many at once, or they'd slow each other down.
static TURNS: (Mutex<u32>, std::sync::Condvar) = (Mutex::new(5), std::sync::Condvar::new());

struct Turn;

impl Turn {
    fn take() -> Self {
        let mut left = TURNS.0.lock().unwrap_or_else(PoisonError::into_inner);
        while *left == 0 {
            left = TURNS.1.wait(left).unwrap_or_else(PoisonError::into_inner);
        }
        *left -= 1;
        Self
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *TURNS.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        TURNS.1.notify_one();
    }
}

/// A lock of its own, with a data folder and a desktop of its own.
struct Vigil {
    // In the order they go: the programs, then what they were using.
    program: Option<Program>,
    desktop: Hidden,
    home: Scratch,
    how: How,
    _turn: Turn,
}

fn pin(home: &Home, change: impl FnOnce(&mut VigilConfig)) -> VigilConfig {
    with(home, Credential::Pin, PIN, change)
}

fn with(home: &Home, kind: Credential, secret: &str, change: impl FnOnce(&mut VigilConfig)) -> VigilConfig {
    let mut config = VigilConfig { onboarded: true, alarm_sound: false, ..Default::default() };
    config.set_secret(home, kind, secret, None).unwrap();
    change(&mut config);
    config
}

/// With somewhere to send alerts, which a test never does.
fn alerting(config: &mut VigilConfig) {
    config.set_alert_url(Some("https://example.com/hook")).unwrap();
}

/// A guard that has taken over waits for the owner, who won't come.
impl Drop for Vigil {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::{PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
        self.program = None;
        for line in self.log().lines().filter(|line| line.contains("] Locked: ")) {
            let id = line.rsplit_once("guard pid ").and_then(|(_, id)| id.trim_end_matches('.').parse().ok());
            let guard = id.and_then(|id| crate::win::Process::open(id, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE));
            if let Some(guard) = guard.filter(|guard| guard.exe() == std::env::current_exe().ok()) {
                guard.end();
            }
        }
    }
}

impl Vigil {
    fn new(how: How) -> Self {
        Self { program: None, _turn: Turn::take(), desktop: Hidden::new(), home: Scratch::new(), how }
    }

    /// Locked with a PIN.
    fn locked(how: How, change: impl FnOnce(&mut VigilConfig)) -> Self {
        let mut vigil = Self::new(how);
        let config = pin(&vigil.home, change);
        vigil.lock(config);
        vigil
    }

    fn lock(&mut self, config: VigilConfig) {
        self.start(config);
        self.expect_within("Locked:", 20);
    }

    fn start(&mut self, config: VigilConfig) {
        self.save(config);
        self.program = Some(self.again());
    }

    fn save(&self, mut config: VigilConfig) {
        self.home.save(&mut config).unwrap();
    }

    /// Another copy, while one is running.
    fn again(&self) -> Program {
        let text = |number: Option<String>| number.unwrap_or_default();
        let variables = [
            (FOLDER, self.home.folder().display().to_string()),
            (ARGUMENTS, self.how.arguments.to_owned()),
            (MONITORS, self.how.monitors.to_owned()),
            (COUNTDOWN, text(self.how.countdown.map(|seconds| seconds.to_string()))),
            (LASTS, text(self.how.lasts.map(|seconds| seconds.to_string()))),
            (CAMERA, if self.how.camera { "1".to_owned() } else { String::new() }),
        ];
        Program::start(&std::env::current_exe().unwrap(), &ITSELF.join(" "), &variables, &self.desktop.name)
    }

    fn log(&self) -> String {
        self.home.log_text()
    }

    fn drive(&self, line: &str) {
        use std::io::Write;
        let file = self.home.folder().join("drive.txt");
        let mut script = std::fs::OpenOptions::new().create(true).append(true).open(file).unwrap();
        script.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    fn enter(&self, text: &str) {
        self.drive(&format!("type {text}"));
        self.drive("key Enter");
    }

    /// The nth wrong try.
    fn wrong(&self, nth: u32) {
        self.enter("999999");
        self.expect(&format!("Wrong PIN entered ({nth})."));
    }

    /// Nothing is checked for a moment after a wrong try.
    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(1300));
    }

    fn unlock(&self) {
        self.enter(PIN);
        self.expect("Unlocking: correct PIN");
    }

    fn until_dark(&self) {
        let started = Instant::now();
        while !self.log().contains("Phase: Dark.") {
            assert!(started.elapsed() < Duration::from_secs(15), "Never went dark. The log:\n{}", self.log());
            self.drive("phase");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn covers(&self, expected: &str) {
        self.drive("covers");
        self.expect(&format!("Covers: {expected}\r\n"));
    }

    fn expect(&self, text: &str) {
        self.expect_within(text, 10);
    }

    #[track_caller]
    fn expect_within(&self, text: &str, seconds: u64) {
        let started = Instant::now();
        while !self.log().contains(text) {
            assert!(started.elapsed() < Duration::from_secs(seconds), "Never logged \"{text}\". The log:\n{}", self.log());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[track_caller]
    fn never(&self, text: &str) {
        assert!(!self.log().contains(text), "Logged \"{text}\":\n{}", self.log());
    }

    fn times(&self, text: &str) -> usize {
        self.log().matches(text).count()
    }

    /// It has ended, properly.
    #[track_caller]
    fn gone(&self) {
        self.ended_with(start::DONE);
        self.never("Unhandled");
    }

    #[track_caller]
    fn ended_with(&self, code: i32) {
        let ended = self.program.as_ref().unwrap().ended(25_000);
        assert_eq!(ended, Some(code as u32), "The log:\n{}", self.log());
    }

    /// Puts one of the owner's own files where Vigil keeps them.
    fn file(&self, folder: &Path, name: &str, content: &[u8]) {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(name), content).unwrap();
    }
}

// ---- unlocking ----

#[test]
fn the_right_pin_unlocks() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.unlock();
    vigil.gone();
    vigil.expect("Every monitor covered ");
    vigil.expect("Guard: lock ended cleanly.");
}

#[test]
fn the_right_password_unlocks_and_a_wrong_one_does_not() {
    let mut vigil = Vigil::new(USUAL);
    vigil.lock(with(&vigil.home, Credential::Password, PASSWORD, |_| ()));
    vigil.enter(&PASSWORD.to_lowercase());
    vigil.expect("Wrong PIN entered (1).");
    vigil.settle();
    vigil.enter(PASSWORD);
    vigil.expect("Unlocking: correct PIN");
    vigil.gone();
}

#[test]
fn mistakes_that_are_not_a_pin_never_count() {
    let vigil = Vigil::locked(USUAL, |config| config.attempts = 1);
    vigil.enter("12345"); // too short
    vigil.drive("key Key");
    vigil.enter("999999"); // a letter in it
    vigil.drive("key Enter"); // nothing at all
    vigil.drive("type 999999");
    vigil.drive("key Escape"); // cleared
    vigil.drive("type 2468109");
    for key in ["Backspace", "Quiet", "Enter"] {
        vigil.drive(&format!("key {key}")); // corrected
    }
    vigil.expect("Unlocking: correct PIN");
    vigil.never("Wrong PIN");
    vigil.never("Countdown");
    vigil.gone();
}

/// Whoever sees that it was wrong types it again at once. That one waits for its turn; none of it is lost.
#[test]
fn the_next_one_can_be_typed_right_after_a_wrong_one() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.wrong(1);
    std::thread::sleep(Duration::from_millis(500));
    vigil.unlock();
    vigil.gone();
    vigil.never("Wrong PIN entered (2).");
}

/// More was typed than needed. The rest of it isn't the start of the next one.
#[test]
fn the_end_of_a_wrong_one_is_left_out() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.wrong(1);
    vigil.drive("type 99");
    vigil.settle();
    vigil.unlock();
    vigil.gone();
    vigil.never("Wrong PIN entered (2).");
}

#[test]
fn far_too_much_typing_is_harmless() {
    let mut vigil = Vigil::new(USUAL);
    vigil.lock(with(&vigil.home, Credential::Password, PASSWORD, |_| ()));
    vigil.enter(&"x".repeat(500));
    vigil.expect("Wrong PIN entered (1).");
    vigil.settle();
    vigil.enter(PASSWORD);
    vigil.expect("Unlocking: correct PIN");
}

#[test]
fn a_pin_changed_while_locked_works_and_the_old_one_stops() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.save(with(&vigil.home, Credential::Pin, "975311", |_| ()));
    vigil.enter(PIN);
    vigil.expect("Wrong PIN entered (1).");
    vigil.settle();
    vigil.enter("975311");
    vigil.expect("Unlocking: correct PIN");
}

/// The prompt is taking digits: the password couldn't be typed, so the PIN has to keep working.
#[test]
fn switching_to_a_password_while_locked_waits_for_the_next_lock() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.save(with(&vigil.home, Credential::Password, PASSWORD, |_| ()));
    vigil.unlock();
}

#[test]
fn unlocking_without_enter() {
    let vigil = Vigil::locked(USUAL, |config| config.auto_unlock = true);
    vigil.drive(&format!("type {PIN}"));
    vigil.expect("Unlocking: correct PIN");
    vigil.gone();
}

#[test]
fn a_longer_second_pin_is_not_cut_off() {
    let mut vigil = Vigil::new(USUAL);
    let longer = format!("{PIN}1357");
    let mut config = pin(&vigil.home, |config| (config.auto_unlock, config.attempts) = (true, 1));
    alerting(&mut config);
    config.set_second(&vigil.home, Some(&longer)).unwrap();
    vigil.lock(config);
    vigil.enter(&longer);
    vigil.expect("TEST: alert 'Second PIN used' not sent.");
    vigil.gone();
    vigil.never("Wrong PIN");
}

#[test]
fn the_second_pin_unlocks_and_tells_the_owner() {
    let mut vigil = Vigil::new(USUAL);
    let mut config = pin(&vigil.home, alerting);
    config.set_second(&vigil.home, Some("135799")).unwrap();
    vigil.lock(config);
    vigil.enter("135799");
    vigil.expect("Unlocking: correct PIN");
    vigil.expect("TEST: alert 'Second PIN used' not sent.");
    vigil.gone();
    vigil.never("Wrong PIN");
}

#[test]
fn it_can_be_locked_again_right_after_unlocking() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.unlock();
    let again = vigil.again(); // which follows the same script, and unlocks too
    assert_eq!(again.ended(30_000), Some(0), "The log:\n{}", vigil.log());
    assert_eq!(vigil.times("Locked:"), 2, "The log:\n{}", vigil.log());
    vigil.gone();
}

#[test]
fn a_second_one_leaves_the_first_alone() {
    let vigil = Vigil::locked(USUAL, |_| ());
    assert!(start::is_locked(&vigil.home));
    let again = vigil.again();
    assert_eq!(again.ended(15_000), Some(0));
    vigil.unlock();
    vigil.gone();
    assert_eq!(vigil.times("Lock starting."), 1);
    vigil.never("Opened over RustDesk");
    assert!(!start::is_locked(&vigil.home));
}

// ---- wrong tries ----

#[test]
fn the_countdown_waits_for_as_many_wrong_tries_as_chosen() {
    let vigil = Vigil::locked(USUAL, |config| config.attempts = 3);
    for nth in 1..3 {
        vigil.wrong(nth);
        vigil.settle();
    }
    vigil.never("Countdown started");
    vigil.wrong(3);
    vigil.expect("Countdown started");
}

#[test]
fn the_right_pin_stops_the_countdown() {
    let how = How { countdown: Some(8), ..USUAL };
    let vigil = Vigil::locked(how, |config| (config.attempts, config.expiry) = (1, ExpiryAction::ShutDown));
    vigil.wrong(1);
    vigil.expect("Countdown started (8 s");
    vigil.settle();
    vigil.unlock();
    vigil.gone();
    vigil.never("Countdown expired");
    vigil.never("Shutdown requested");
}

#[test]
fn the_countdown_lasts_as_long_as_chosen() {
    let how = How { countdown: None, ..USUAL };
    let vigil = Vigil::locked(how, |config| (config.attempts, config.countdown_seconds) = (1, 75));
    vigil.wrong(1);
    vigil.expect("Countdown started (75 s, then LockWindows)");
    vigil.expect("Count 74");
}

// ---- zero ----

fn at_zero(expiry: ExpiryAction) -> Vigil {
    let vigil = Vigil::locked(USUAL, |config| (config.attempts, config.expiry) = (1, expiry));
    vigil.wrong(1);
    vigil.expect_within("Countdown expired.", 15);
    vigil
}

#[test]
fn at_zero_windows_locks() {
    let vigil = at_zero(ExpiryAction::LockWindows);
    vigil.expect("TEST: LockWorkStation skipped");
    vigil.gone();
    vigil.never("Shutdown requested");
    vigil.never("Sign-out requested");
}

#[test]
fn at_zero_it_signs_out() {
    let vigil = at_zero(ExpiryAction::SignOut);
    vigil.expect_within("TEST: sign-out skipped", 25);
    vigil.gone();
    vigil.never("Shutdown requested");
}

#[test]
fn at_zero_it_shuts_down() {
    let vigil = at_zero(ExpiryAction::ShutDown);
    vigil.expect_within("TEST: shutdown skipped", 25);
    vigil.gone();
    vigil.never("Sign-out requested");
}

/// The countdown goes on, and the right PIN still gets in, while a graphics driver doesn't answer.
#[test]
fn nothing_waits_for_the_drawing() {
    let vigil = Vigil::locked(How { countdown: Some(12), ..USUAL }, |config| config.attempts = 1);
    vigil.drive("stall 60000");
    vigil.wrong(1);
    for second in (3..12).rev() {
        vigil.expect_within(&format!("Count {second} "), 3);
    }
    vigil.expect("Drawing is stuck; now with plain drawing.");
    vigil.unlock();
    vigil.gone(); // without waiting for it either
}

/// Nor does the PIN wait for a driver that takes long to load, which no new thread gets past.
#[test]
fn a_pin_is_checked_while_no_thread_can_start() {
    let vigil = Vigil::locked(USUAL, |config| config.attempts = 3);
    vigil.wrong(1);
    vigil.settle();
    vigil.drive("hold-loader 15000");
    vigil.wrong(2);
    vigil.settle();
    vigil.unlock();
    vigil.gone();
}

#[test]
fn at_zero_it_can_just_keep_going() {
    let vigil = at_zero(ExpiryAction::KeepAlarm);
    std::thread::sleep(Duration::from_secs(3));
    vigil.never("requested"); // no shutdown, sign-out or Windows lock
    assert_eq!(vigil.times("Countdown expired."), 1);
    assert!(vigil.program.as_ref().unwrap().ended(0).is_none());
    vigil.unlock();
    vigil.gone();
}

#[test]
fn ctrl_alt_del_at_zero_does_not_start_zero_again() {
    let vigil = at_zero(ExpiryAction::ShutDown);
    vigil.drive("secure");
    vigil.expect("Tamper: ");
    vigil.expect_within("TEST: shutdown skipped", 25);
    vigil.gone();
    assert_eq!((vigil.times("Countdown expired."), vigil.times("Shutdown requested")), (1, 1));
}

#[test]
fn signing_in_to_windows_at_zero_stops_what_was_coming() {
    for expiry in [ExpiryAction::ShutDown, ExpiryAction::SignOut] {
        let vigil = at_zero(expiry);
        vigil.drive("secure");
        vigil.drive("signin");
        vigil.expect("Unlocking: Windows sign-in");
        vigil.gone();
        vigil.never("requested: wrong PIN"); // neither a shutdown nor a sign-out
    }
}

// ---- the way out ----

#[test]
fn ctrl_alt_del_and_a_windows_sign_in_always_end_it() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.drive("secure");
    vigil.expect("TEST: LockWorkStation skipped");
    vigil.drive("signin");
    vigil.expect("Unlocking: Windows sign-in");
    vigil.gone();
}

#[test]
fn and_during_the_countdown() {
    let how = How { countdown: Some(60), ..USUAL };
    let vigil = Vigil::locked(how, |config| (config.attempts, config.expiry) = (1, ExpiryAction::ShutDown));
    vigil.wrong(1);
    vigil.expect("Countdown started");
    vigil.drive("secure");
    vigil.drive("signin");
    vigil.expect("Unlocking: Windows sign-in");
    vigil.gone();
    vigil.never("Countdown expired");
    vigil.never("Shutdown requested");
}

#[test]
fn any_key_wakes_it_without_counting() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.drive("key Key"); // a letter, or Space
    vigil.expect("Woken by input.");
    vigil.unlock();
    vigil.gone();
}

#[test]
fn killing_the_lock_hands_over_to_windows() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.expect("Guard started for");
    std::thread::sleep(Duration::from_millis(300));
    vigil.program.as_ref().unwrap().kill();
    vigil.expect_within("Guard taking over: Vigil got killed or crashed.", 12);
    vigil.expect("TEST: LockWorkStation skipped");
}

/// A process that was killed can take long to go, with a thread of it stuck in a driver. Its windows are gone at once.
#[test]
fn it_hands_over_as_soon_as_the_windows_are_gone() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.expect("Guard started for");
    std::thread::sleep(Duration::from_millis(300));
    vigil.drive("end-thread");
    vigil.expect_within("Guard taking over: Vigil got killed or crashed.", 8);
    vigil.expect("TEST: LockWorkStation skipped");
}

/// Whatever goes wrong in the lock itself, Windows has the screen then, and signing in there still ends it.
#[test]
fn an_error_in_the_lock_hands_over_to_windows() {
    let vigil = Vigil::locked(USUAL, |_| ());
    vigil.drive("panic");
    vigil.expect("Unhandled error: ");
    vigil.expect("TEST: LockWorkStation skipped");
    vigil.expect("Tamper: Vigil hit an error.");
    vigil.drive("signin");
    vigil.expect("Unlocking: Windows sign-in");
    vigil.ended_with(start::DONE);
}

// ---- other things that set it off, and who hears of it ----

#[test]
fn something_else_can_set_off_the_alarm() {
    for (what, alert) in [("usb", "USB plugged in"), ("unplugged", "Charger unplugged")] {
        let how = How { countdown: Some(20), ..USUAL };
        let vigil = Vigil::locked(how, |config| {
            alerting(config);
            (config.on_usb, config.on_unplugged) = (TriggerAction::Alarm, TriggerAction::Alarm);
        });
        vigil.drive(what);
        vigil.expect("Countdown started");
        vigil.expect(&format!("TEST: alert '{alert}'"));
        vigil.unlock();
    }
}

#[test]
fn or_only_send_an_alert() {
    let vigil = Vigil::locked(USUAL, |config| {
        alerting(config);
        config.on_usb = TriggerAction::Alert;
    });
    vigil.drive("unplugged"); // nothing was asked for about this one
    vigil.drive("usb");
    vigil.expect("TEST: alert 'USB plugged in' not sent.");
    vigil.never("Countdown started");
    vigil.never("Charger");
}

#[test]
fn the_owner_hears_what_they_asked_to() {
    let vigil = Vigil::locked(USUAL, |config| {
        alerting(config);
        (config.tell_locked, config.tell_unlocked, config.tell_wrong_try, config.tell_touched) = (true, true, true, true);
    });
    vigil.expect("TEST: alert 'Locked' not sent.");
    vigil.until_dark(); // so touching it is something
    vigil.wrong(1);
    vigil.expect("TEST: alert 'Someone's there' not sent.");
    vigil.expect("TEST: alert 'Wrong PIN' not sent.");
    vigil.settle();
    vigil.unlock();
    vigil.expect("TEST: alert 'Unlocked' not sent.");
    vigil.gone();
}

#[test]
fn and_nothing_they_did_not() {
    let vigil = Vigil::locked(USUAL, alerting);
    vigil.wrong(1);
    vigil.settle();
    vigil.unlock();
    vigil.gone();
    vigil.never("TEST: alert");
}

// ---- monitors ----

#[test]
fn every_monitor_is_covered() {
    let vigil = Vigil::locked(How { monitors: THREE, ..USUAL }, |_| ());
    vigil.expect("Locked: 3 displays covered; guard pid ");
    vigil.covers("LEFT; MAIN*; TV");
}

fn modes(of: &[(&str, MonitorMode)]) -> Vec<MonitorSetting> {
    of.iter().map(|(id, mode)| MonitorSetting { id: (*id).into(), name: String::new(), mode: *mode }).collect()
}

#[test]
fn a_monitor_can_be_left_alone_and_the_prompt_moved() {
    let vigil = Vigil::locked(How { monitors: THREE, ..USUAL }, |config| {
        config.prompt_monitor = Some("TV".into());
        config.monitors = modes(&[("LEFT", MonitorMode::Leave)]);
    });
    vigil.expect("Locked: 2 displays covered, 1 left visible; guard");
    vigil.covers("LEFT~; MAIN; TV*"); // left visible, but touches don't get through
}

#[test]
fn the_prompts_monitor_is_covered_whatever_was_chosen() {
    let vigil = Vigil::locked(How { monitors: THREE, ..USUAL }, |config| {
        config.monitors = modes(&[("MAIN", MonitorMode::Leave), ("LEFT", MonitorMode::Leave), ("TV", MonitorMode::Leave)]);
    });
    vigil.covers("LEFT~; MAIN*; TV~");
    vigil.unlock();
}

#[test]
fn a_monitor_can_show_a_clock_or_a_picture() {
    let mut vigil = Vigil::new(How { monitors: THREE, countdown: Some(30), ..USUAL });
    let _com = crate::mf::Com::start();
    std::fs::create_dir_all(vigil.home.pictures()).unwrap();
    picture::save(&vigil.home.pictures().join("dot.png"), picture::Kind::Png, 1, 1, &[1, 2, 3, 255]).unwrap();
    vigil.lock(pin(&vigil.home, |config| {
        config.idle_picture = Some("dot.png".into());
        config.note = Some("Back at 3".into());
        config.monitors = modes(&[("LEFT", MonitorMode::Clock), ("MAIN", MonitorMode::Clock), ("TV", MonitorMode::Picture)]);
        config.attempts = 1;
    }));
    vigil.expect("Locked: 3 displays covered; guard");
    vigil.covers("LEFT+; MAIN*+; TV+");
    vigil.wrong(1);
    vigil.expect("Countdown started");
    vigil.covers("LEFT+!; MAIN*+; TV+!");
    vigil.settle();
    vigil.unlock();
}

#[test]
fn a_picture_that_is_gone_leaves_it_black() {
    let vigil = Vigil::locked(How { monitors: THREE, ..USUAL }, |config| {
        (config.idle_picture, config.backdrop) = (Some("gone.png".into()), Some("gone.png".into()));
        config.monitors = modes(&[("TV", MonitorMode::Picture)]);
    });
    vigil.covers("LEFT; MAIN*; TV");
    vigil.unlock();
}

#[test]
fn monitors_can_come_and_go() {
    let vigil = Vigil::locked(How { monitors: THREE, ..USUAL }, |config| config.prompt_monitor = Some("TV".into()));
    vigil.covers("LEFT; MAIN; TV*");
    vigil.drive("monitors MAIN 0 0 1920 1080"); // the one with the prompt goes, so the prompt moves
    vigil.covers("MAIN*");
    vigil.drive("monitors MAIN 0 0 1920 1080;NEW 1920 0 2560 1440;TV 0 1080 3840 2160");
    vigil.covers("MAIN; NEW; TV*");
    vigil.unlock();
    vigil.gone();
}

// ---- the alarm, customized ----

#[test]
fn the_alarm_shows_where_it_was_told_to() {
    for (screens, expected) in
        [(AlarmScreens::All, "LEFT!; MAIN*; TV!"), (AlarmScreens::Main, "LEFT; MAIN*; TV"), (AlarmScreens::Chosen, "LEFT; MAIN*; TV!")]
    {
        let vigil = Vigil::locked(How { monitors: THREE, countdown: Some(20), ..USUAL }, |config| {
            (config.attempts, config.alarm_screens) = (1, screens);
            config.alarm_monitors = vec!["tv".into()];
        });
        vigil.wrong(1);
        vigil.expect("Countdown started");
        vigil.covers(expected);
    }
}

#[test]
fn nothing_wrong_with_the_owners_files_stops_the_lock() {
    let mut vigil = Vigil::new(How { monitors: THREE, countdown: Some(30), ..USUAL });
    vigil.file(&vigil.home.sounds(), "broken.mp3", b"this isn't a sound");
    vigil.file(&vigil.home.pictures(), "broken.png", b"this isn't a picture");
    vigil.lock(pin(&vigil.home, |config| {
        (config.attempts, config.alarm_sound) = (1, true);
        (config.alarm_clip, config.voice_clip) = (Some("broken.mp3".into()), Some("broken.mp3".into()));
        config.voice = AlarmVoice::Clip;
        (config.count_sound, config.count_clip) = (CountSound::Clip, Some("missing.mp3".into()));
        config.alarm_picture = Some("broken.png".into());
        (config.alarm_big_headline, config.alarm_words_everywhere) = (true, true);
        (config.flashes_per_second, config.flash_color) = (2, Some("#FFEE00".into()));
    }));
    vigil.wrong(1);
    vigil.expect("Countdown started");
    vigil.expect("Alarm sound: "); // it noticed, and plays its own
    vigil.settle();
    vigil.unlock();
    vigil.gone();
    vigil.never("Tamper");
}

/// A WAV file of nothing, this many seconds long.
fn silence(seconds: u32) -> Vec<u8> {
    let size = seconds * 8000 * 2;
    let mut file = Vec::new();
    file.extend(b"RIFF");
    file.extend((36 + size).to_le_bytes());
    file.extend(b"WAVEfmt ");
    for part in [16u32.to_le_bytes(), [1, 0, 1, 0], 8000u32.to_le_bytes(), 16_000u32.to_le_bytes(), [2, 0, 16, 0]] {
        file.extend(part);
    }
    file.extend(b"data");
    file.extend(size.to_le_bytes());
    file.resize(file.len() + size as usize, 0);
    file
}

#[test]
fn a_recording_never_ends_the_countdown_early() {
    let mut vigil = Vigil::new(How { countdown: Some(8), ..USUAL });
    vigil.file(&vigil.home.sounds(), "count.wav", &silence(2));
    vigil.file(&vigil.home.sounds(), "count.json", b"[[13, 0.1], [0, 0.5]]"); // says thirteen to zero in half a second
    vigil.lock(pin(&vigil.home, |config| {
        (config.attempts, config.alarm_sound, config.expiry) = (1, true, ExpiryAction::KeepAlarm);
        (config.count_sound, config.count_clip) = (CountSound::Clip, Some("count.wav".into()));
    }));
    vigil.wrong(1);
    vigil.expect("Countdown started");
    let since = Instant::now();
    vigil.expect_within("Countdown expired.", 16);
    let took = since.elapsed().as_secs_f64();
    assert!((7.0..=11.0).contains(&took), "{took} s\n{}", vigil.log());
}

/// What the camera saw is sent, and kept or not, as the owner chose.
#[test]
fn the_camera_records_and_what_it_saw_is_sent() {
    let how = How { countdown: Some(6), camera: true, ..USUAL };
    let vigil = Vigil::locked(how, |config| {
        alerting(config);
        (config.attempts, config.expiry, config.camera_on) = (1, ExpiryAction::KeepAlarm, true);
        (config.send_photo, config.send_video, config.keep_recordings) = (true, true, true);
        config.photos = 1;
    });
    vigil.wrong(1);
    vigil.expect("Countdown started (6 s, then KeepAlarm). Camera recording.");
    vigil.expect_within("TEST: alert 'Wrong PIN: photo' not sent.", 30); // a camera takes its time on a busy PC
    vigil.expect_within("TEST: alert 'Time ran out' not sent.", 20);
    vigil.unlock();
    vigil.expect("TEST: alert 'All clear' not sent.");
    vigil.gone();
    let kept = recordings::recordings(&vigil.home, &vigil.home.load());
    assert!(kept.len() == 1 && kept[0].video.is_some() && !kept[0].photos.is_empty(), "{kept:?}");
    assert!(kept[0].photos[0].starts_with(vigil.home.folder()));
}

// ---- trying it ----

#[test]
fn trying_the_alarm_is_only_a_try() {
    let how = How { arguments: "--vigil --try-alarm", countdown: None, lasts: Some(6), ..USUAL };
    let vigil = Vigil::locked(how, |config| (config.expiry, config.camera_on) = (ExpiryAction::ShutDown, true));
    vigil.expect("Countdown started");
    vigil.gone();
    vigil.expect("TEST: time limit reached.");
    vigil.never("Guard started");
    vigil.never("requested");
}

#[test]
fn esc_ends_it() {
    let how = How { arguments: "--vigil --try-alarm", countdown: None, ..USUAL };
    let vigil = Vigil::locked(how, |_| ());
    vigil.expect("Countdown started");
    vigil.drive("key Escape");
    vigil.expect("Unlocking: just a try");
    vigil.gone();
}

#[test]
fn a_try_ends_by_itself_and_never_counts_down() {
    let how = How { arguments: "--vigil --try", lasts: Some(6), ..USUAL };
    let vigil = Vigil::locked(how, |config| config.attempts = 1);
    vigil.wrong(1);
    vigil.never("Guard started");
    vigil.gone();
    vigil.expect("TEST: time limit reached.");
    vigil.never("Countdown started");
}

#[test]
fn how_long_a_try_lasts() {
    assert_eq!([Mode::Real, Mode::Try, Mode::TryAlarm].map(Mode::lasts), [None, Some(20), Some(12)]);
}

// ---- the rest ----

#[test]
fn the_prompt_goes_dark_again_by_itself() {
    let vigil = Vigil::locked(USUAL, |config| config.idle_seconds = 5);
    std::thread::sleep(Duration::from_secs(1));
    vigil.drive("key Pointer");
    vigil.expect("Woken by input.");
    vigil.expect_within("No input for 5 s; back to black.", 12);
    vigil.unlock();
}

#[test]
fn without_a_pin_nothing_locks() {
    for (arguments, code) in [("--vigil --startup", start::DONE), ("--vigil --lock", start::NEEDS_SETUP)] {
        let mut vigil = Vigil::new(How { arguments, ..USUAL });
        vigil.start(VigilConfig::default());
        vigil.ended_with(code);
        vigil.never("Locked:");
        vigil.never("requested");
    }
}

#[test]
fn a_pin_that_can_not_be_read_never_locks_anyone_out() {
    let mut vigil = Vigil::new(USUAL);
    let mut config = pin(&vigil.home, |_| ());
    config.pin.as_mut().unwrap().hash = crate::crypto::to_base64(&[0; 230]);
    vigil.start(config);
    vigil.expect("Not locking: the saved PIN can't be read.");
    vigil.expect("TEST: LockWorkStation skipped"); // the Windows lock instead
    vigil.ended_with(start::NEEDS_SETUP);
    vigil.never("Locked:");
}

/// Before replacing a Vigil that's in use: its own settings file, named by `VIGIL_CHECK_CONFIG`, has to lock and let its owner back
/// in. The file is only read, and nobody hears of it.
#[test]
#[ignore = "needs somebody's settings"]
fn someones_own_settings_still_lock() {
    let Some(file) = std::env::var_os("VIGIL_CHECK_CONFIG") else { return };
    let mut vigil = Vigil::new(USUAL);
    let mut config = VigilConfig::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert!(config.pin_readable(&vigil.home));
    config.set_alert_url(None).unwrap();
    (config.alarm_sound, config.remote_control) = (false, false);
    // Their recordings are none of its business: nothing is added there, copied or cleared away.
    (config.camera_on, config.capture_dir, config.copy_dir, config.keep_days) = (false, None, None, 0);
    vigil.lock(config);
    vigil.drive("secure");
    vigil.drive("signin");
    vigil.expect("Unlocking: Windows sign-in");
    vigil.gone();
}

/// Run by hand, in a release build: `cargo test --release -p soltex-vigil --lib how_fast -- --ignored --nocapture`.
#[test]
#[ignore = "measures"]
fn how_fast_it_covers_and_what_it_costs_after_that() {
    let covered = |vigil: &Vigil| {
        let log = vigil.log();
        let line = log.lines().find_map(|line| line.split_once("Every monitor covered ")).unwrap().1.to_owned();
        line.split(' ').next().unwrap().parse::<u32>().unwrap()
    };
    let mut took: Vec<u32> = (0..15)
        .map(|_| {
            let vigil = Vigil::locked(How { monitors: THREE, ..USUAL }, |_| ());
            let took = covered(&vigil);
            vigil.unlock();
            vigil.gone();
            took
        })
        .collect();
    took.sort_unstable();
    println!("Three monitors covered, in ms after the process started: {took:?}");
    for (what, mode) in [("black", MonitorMode::Black), ("a clock", MonitorMode::Clock)] {
        let vigil = Vigil::locked(How { monitors: THREE, ..USUAL }, |config| config.monitors = modes(&[("LEFT", mode), ("TV", mode)]));
        std::thread::sleep(Duration::from_secs(12));
        let program = vigil.program.as_ref().unwrap();
        let before = program.worked_ms();
        std::thread::sleep(Duration::from_secs(20));
        println!("With {what} on the monitors: {:.1} ms of processor time a second", (program.worked_ms() - before) / 20.0);
        vigil.unlock();
        vigil.gone();
    }
}

/// What the real one asks before it covers anything. It only reads.
#[test]
#[ignore = "measures"]
fn how_long_finding_the_monitors_takes() {
    for _ in 0..5 {
        let started = Instant::now();
        let found = crate::displays::monitors().len();
        println!("{found} monitors in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
    }
}
