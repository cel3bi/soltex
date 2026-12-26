//! How the lock is started, and what happens when it can't be. Each lock is a process of its own, and so is the guard that
//! watches it, so whatever goes wrong in one, the other or Windows is still there.
//!
//! ```text
//! --vigil --lock                 locks now
//! --vigil --startup              the same when Windows starts: quietly does nothing if there's no PIN yet
//! --vigil --try                  the lock to look at, for 20 seconds: nothing gets locked or shut down
//! --vigil --try-alarm            the same with the alarm, for 12 seconds or until Esc
//! --vigil --guard <pid> <token>  the lock's guard, which only the lock starts
//! ```

use std::io;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, NORMAL_PRIORITY_CLASS, SetPriorityClass};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use crate::guard;
use crate::home::Home;
use crate::lock::{self, LEAVING, OPENED_AGAIN};
use crate::panels::{self, Panels};
use crate::win::{Event, OnlyOne, end_now};
#[cfg(not(test))]
use crate::world::Mode;
use crate::world::World;

/// What every command line for [`run_lock`] starts with.
pub const VIGIL_ARGUMENT: &str = "--vigil";
pub(crate) const LOCK: &str = "--lock";
pub(crate) const STARTUP: &str = "--startup";
const TRY: &str = "--try";
const TRY_ALARM: &str = "--try-alarm";
const GUARD: &str = "--guard";

/// It's over, or there was nothing to do.
pub const DONE: i32 = 0;
/// It couldn't be started. The owner has been told, and Windows' own lock is up instead.
pub const FAILED: i32 = 1;
/// There's no PIN yet, or a new one is needed: open Vigil's settings.
pub const NEEDS_SETUP: i32 = 2;

/// There while something is locked.
const LOCKED: &str = "Vigil-lock-3b0c5d17";

/// Is this command line for [`run_lock`]?
pub fn is_lock_request(arguments: &[String]) -> bool {
    arguments.first().is_some_and(|first| first == VIGIL_ARGUMENT)
}

/// Is Vigil's lock up?
pub fn is_locked(home: &Home) -> bool {
    OnlyOne::is_taken(&home.name(LOCKED))
}

/// The lock, its guard, or a try, for a process that does nothing else. Ends the process with [`DONE`] or [`FAILED`] when it's over.
/// It only returns with [`NEEDS_SETUP`], when nothing was locked and the settings should open.
#[cfg(not(test))]
pub fn run_lock(arguments: &[String]) -> i32 {
    let Some(home) = Home::real() else {
        real::message("Vigil couldn't lock this PC", "Windows did not say where your app data folder is.");
        return FAILED;
    };
    let log = home.clone();
    std::panic::set_hook(Box::new(move |panic| log.log(format!("Unhandled error: {}", panic.to_string().replace('\n', " ")))));
    leave(run(real::world(&home, mode(arguments)), arguments, &real::Boxes))
}

/// There's nothing left to do for a process that has locked, and nothing may keep it.
pub(crate) fn leave(code: i32) -> i32 {
    if code != NEEDS_SETUP {
        end_now(code);
    }
    // The settings open in this same process, and they aren't in a hurry.
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS) };
    code
}

/// What it says when it can't lock.
pub(crate) trait Tell {
    fn failed(&self, problem: &str);
    /// Does the owner want to set a new PIN now?
    fn wants_new_secret(&self) -> bool;
}

#[cfg(not(test))]
fn mode(arguments: &[String]) -> Mode {
    match arguments.get(1).map(String::as_str) {
        Some(TRY) => Mode::Try,
        Some(TRY_ALARM) => Mode::TryAlarm,
        _ => Mode::Real,
    }
}

pub(crate) fn run(world: World, arguments: &[String], tell: &dyn Tell) -> i32 {
    // The monitors' real pixels, whatever the program was built with.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // It hardly does anything, but when there's something to do, it doesn't wait for a PC that's busy with other things.
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) };
    match arguments.get(1).map(String::as_str) {
        Some(GUARD) => guard::run(&world, &arguments[1..]),
        Some(LOCK | TRY | TRY_ALARM) => lock_now(world, false, tell),
        Some(STARTUP) => lock_now(world, true, tell),
        _ => FAILED,
    }
}

fn lock_now(world: World, startup: bool, tell: &dyn Tell) -> i32 {
    let home = world.home.clone();
    let Some(only_one) = claim(&home) else {
        // Locked already. Only someone on RustDesk can get here, and opening Vigil is how they ask for the PIN prompt.
        if !startup && let Some(opened) = Event::open(&home.name(OPENED_AGAIN)) {
            let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) }; // just opened, so this process may hand the front to the lock
            opened.set();
            std::thread::sleep(Duration::from_millis(1500)); // which lasts as long as this process
        }
        return DONE;
    };
    if !world.trying() && !panels::switched_off(&home).is_empty() {
        home.log("Recovering panels left off by a previous run.");
        Panels::new(&home, world.ddc.clone(), world.monitors.clone()).wake_all(Duration::from_secs(6));
    }
    world.recover_volume();

    let config = home.load();
    if !config.has_pin() {
        return if startup { DONE } else { NEEDS_SETUP };
    }
    if startup {
        home.log("Started at sign-in.");
    }
    if !config.pin_readable(&home) {
        // Never lock with a PIN that can't be checked: the owner would have no way back in.
        home.log("Not locking: the saved PIN can't be read.");
        if world.trying() {
            tell.failed("Vigil can't read the PIN or password it saved. Set a new one.");
            return FAILED;
        }
        // The owner may be walking away already, so the PC isn't left open either.
        world.power.lock_windows("the saved PIN can't be read");
        return if tell.wants_new_secret() { NEEDS_SETUP } else { DONE };
    }
    let (power, trying) = (world.power.clone(), world.trying());
    match lock::run(world, config, only_one) {
        Ok(()) => DONE,
        Err(problem) => {
            home.log(format!("Lock failed to start: {problem}"));
            if !trying {
                power.lock_windows("Vigil couldn't start");
            }
            tell.failed(&problem);
            FAILED
        }
    }
}

/// `None` if something is locked, and stays that way.
fn claim(home: &Home) -> Option<OnlyOne> {
    let name = home.name(LOCKED);
    let started = Instant::now();
    loop {
        if let Some(only_one) = OnlyOne::claim(&name) {
            return Some(only_one);
        }
        // One that has just been unlocked is still closing.
        if Event::open(&home.name(LEAVING)).is_none() || started.elapsed() > Duration::from_secs(20) {
            return OnlyOne::claim(&name);
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// This program again, for something of Vigil's.
fn again(arguments: &[&str]) -> io::Result<Child> {
    spawn(&std::env::current_exe()?, arguments)
}

/// On its own from the start: what starts it may end, or be closed with everything it started, and the lock stays.
fn spawn(exe: &Path, arguments: &[&str]) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;
    const BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let first = ABOVE_NORMAL_PRIORITY_CLASS.0; // see `run`
    let start = |flags| {
        Command::new(exe)
            .arg(VIGIL_ARGUMENT)
            .args(arguments)
            .creation_flags(flags)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    start(first | BREAKAWAY_FROM_JOB).or_else(|_| start(first)) // not every job lets go
}

const NOT_STARTED: &str = "Vigil couldn't be started.";

/// Locks now.
pub fn start_lock(home: &Home) -> Result<(), String> {
    home.must_be_real()?;
    again(&[LOCK]).map(drop).map_err(|error| {
        home.log(format!("Could not start the lock: {error}"));
        NOT_STARTED.to_owned()
    })
}

/// Shows the lock, or with `alarm` the alarm, without any of the consequences, and returns when that's over. Slow: call from a
/// worker thread.
pub fn try_out(home: &Home, alarm: bool) -> Result<(), String> {
    home.must_be_real()?;
    let mut child = again(&[if alarm { TRY_ALARM } else { TRY }]).map_err(|error| {
        home.log(format!("Try: {error}"));
        NOT_STARTED.to_owned()
    })?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60) && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(not(test))]
mod real {
    use super::*;
    use std::sync::Arc;

    use soltex_win::wide;
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
    };
    use windows::core::{PCWSTR, w};

    use crate::panels::NoSwitches;
    use crate::power::Harmless;
    use crate::world::SpawnGuard;
    use crate::{alerts, camera, cover, displays, power, sound, volume};

    pub(super) fn world(home: &Home, mode: Mode) -> World {
        let real = mode == Mode::Real;
        if let Some(limit) = mode.lasts() {
            // Trying it out ends, whatever happens.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(limit + 10));
                end_now(DONE);
            });
        }
        World {
            home: home.clone(),
            mode,
            power: if real { Arc::new(power::Windows(home.clone())) } else { Arc::new(Harmless { home: home.clone(), hidden: false }) },
            ddc: if real { Arc::new(panels::Wire) } else { Arc::new(NoSwitches) },
            monitors: Arc::new(displays::Connected),
            speakers: Arc::new(volume::Real),
            output: Arc::new(|| Box::new(sound::Speakers::new())),
            webcams: real.then(|| Arc::new(camera::Connected) as _),
            web: real.then(alerts::internet),
            guard: real.then(|| Arc::new(|token: &str| again(&[GUARD, &std::process::id().to_string(), token])) as SpawnGuard),
            cover: real.then(cover::installed).flatten(),
            max_seconds: mode.lasts(),
            countdown_seconds: None,
        }
    }

    pub(super) struct Boxes;

    impl Tell for Boxes {
        fn failed(&self, problem: &str) {
            message("Vigil couldn't lock this PC", problem);
        }
        fn wants_new_secret(&self) -> bool {
            let text = "Vigil can't read the PIN or password it saved, so it used the Windows lock instead.\n\nSet a new one now?";
            show(text, MB_YESNO | MB_ICONWARNING) == IDYES
        }
    }

    pub(super) fn message(title: &str, text: &str) {
        show(&format!("{title}\n\n{text}"), MB_OK | MB_ICONWARNING);
    }

    fn show(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
        let text = wide(text);
        unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Vigil"), style | MB_SETFOREGROUND) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    /// The lock that would start uses the owner's PIN and settings, whichever folder this one is about.
    #[test]
    fn only_the_real_vigil_is_started() {
        let home = Scratch::new();
        assert!(start_lock(&home).is_err());
        assert!(try_out(&home, false).is_err() && try_out(&home, true).is_err());
    }
}
