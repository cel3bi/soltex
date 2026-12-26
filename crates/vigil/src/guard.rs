//! The guard: a second Vigil process that watches the first. If the lock is killed, crashes or hangs while it's up, the guard
//! switches the monitors back on, hands over to the real Windows lock, tells the owner, and still sees a running countdown
//! through. It ends once the lock says it's done, or the owner signs back in to Windows.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE};

use crate::clock::tick_ms;
use crate::config::ExpiryAction;
use crate::crypto;
use crate::panels::Panels;
use crate::power;
use crate::win::{self, Handle, Process};
use crate::world::World;

/// How the lock is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum State {
    Armed = 0,
    /// It's over: the guard has nothing left to do.
    Disarmed = 1,
    /// Windows has the screen.
    WindowsLocked = 2,
}

#[repr(C)]
struct Shared {
    state: AtomicU32,
    /// The thread that owns the lock's windows.
    thread: AtomicU32,
    /// When the countdown ends, or 0. In milliseconds since the PC started, so setting the clock changes nothing.
    deadline: AtomicI64,
    beat: AtomicI64,
}

/// What the lock and its guard share.
pub(crate) struct Link {
    memory: win::Shared,
    token: String,
}

const SIZE: usize = 64;
const _: () = assert!(size_of::<Shared>() <= SIZE);

impl Link {
    /// Armed from the start. For the thread that the lock's windows will be on.
    pub(crate) fn create() -> Result<Self, String> {
        let mut token = [0; 16];
        crypto::random(&mut token).map_err(|error| error.message())?;
        let token = crypto::hex(&token);
        let memory = win::Shared::create(&name(&token), SIZE).map_err(|error| error.message())?;
        let link = Self { memory, token };
        link.shared().thread.store(win::this_thread(), Relaxed);
        link.beat();
        Ok(link)
    }

    fn open(token: &str) -> Option<Self> {
        if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self { memory: win::Shared::open(&name(token), SIZE).ok()?, token: token.to_owned() })
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    fn shared(&self) -> &Shared {
        // Zeroed when new, at least this big, and made of nothing but atomics.
        unsafe { &*self.memory.address().cast() }
    }

    pub(crate) fn state(&self) -> State {
        match self.shared().state.load(Relaxed) {
            0 => State::Armed,
            1 => State::Disarmed,
            _ => State::WindowsLocked,
        }
    }

    pub(crate) fn set(&self, state: State) {
        self.shared().state.store(state as u32, Relaxed);
    }

    /// See [`tick_ms`]. `None` when nothing is counting down.
    pub(crate) fn set_deadline(&self, deadline: Option<i64>) {
        self.shared().deadline.store(deadline.unwrap_or(0), Relaxed);
    }

    fn deadline(&self) -> Option<i64> {
        Some(self.shared().deadline.load(Relaxed)).filter(|&at| at > 0)
    }

    pub(crate) fn beat(&self) {
        self.shared().beat.store(tick_ms(), Relaxed);
    }
}

fn name(token: &str) -> String {
    format!("Local\\Vigil-{token}")
}

const LOOK_EVERY: u32 = 250;
/// Looks without a beat in between before the lock counts as frozen: ten seconds. Counted in looks rather than on a clock, so that
/// a PC that slept in between, or is too busy to give anyone a turn, doesn't look like a lock that hangs.
const FROZEN_LOOKS: u32 = 10_000 / LOOK_EVERY;

/// The guard process: `--guard <the lock's process> <token>`.
pub(crate) fn run(world: &World, arguments: &[String]) -> i32 {
    let [_, lock, token, ..] = arguments else { return 2 };
    let Ok(lock) = lock.parse::<u32>() else { return 2 };
    world.home.log(format!("Guard started for {lock}."));
    let Some(process) = Process::open(lock, PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE) else { return 3 };
    let Some(link) = Link::open(token) else { return 3 };
    let thread = win::thread_of(lock, link.shared().thread.load(Relaxed));
    watch(world, &process, thread.as_ref(), &link);
    0
}

fn watch(world: &World, lock: &Process, thread: Option<&Handle>, link: &Link) {
    let home = &world.home;
    if home.load().keep_awake {
        power::keep_awake(false);
    }
    let started = Instant::now();
    let too_long = || world.max_seconds.is_some_and(|limit| started.elapsed() > Duration::from_secs(limit + 30));

    // Its windows go with their thread. The process can stay for long after it was killed, while a driver holds on to another thread.
    let gone: Vec<&Handle> = std::iter::once(lock.handle()).chain(thread).collect();
    let (mut last_beat, mut looks) = (link.shared().beat.load(Relaxed), 0);
    let hung = loop {
        if win::any_signaled(&gone, LOOK_EVERY) {
            if link.state() == State::Disarmed {
                home.log("Guard: lock ended cleanly.");
                return;
            }
            break false;
        }
        let beat = link.shared().beat.load(Relaxed);
        if beat != last_beat || link.state() != State::Armed {
            (last_beat, looks) = (beat, 0);
        } else {
            looks += 1;
            if looks > FROZEN_LOOKS {
                break true;
            }
        }
        if too_long() {
            return;
        }
    };

    let reason = if hung { "Vigil froze." } else { "Vigil got killed or crashed." };
    home.log(format!("Guard taking over: {reason}"));
    // The Windows lock first: until it's up, whoever is there may have the desktop.
    let was_locked = link.state() == State::WindowsLocked;
    if !was_locked {
        world.power.lock_windows(reason);
    }
    if !hung {
        lock.end(); // whatever is left of it
        world.recover_volume(); // one that's only frozen may still be making a noise
    }
    let config = home.load();
    let alerts = world.alerts(&config);
    let tail = if link.deadline().is_some() { " The countdown is still running." } else { "" };
    let message = alerts.send("Lock bypass attempt", &format!("{reason} Windows lock is up.{tail}"), true);
    Panels::new(home, world.ddc.clone(), Arc::clone(&world.monitors)).wake_all(Duration::from_secs(6));
    message.wait(Duration::from_secs(9));

    let mut saw_locked = false;
    let mut asked = Instant::now();
    while !too_long() {
        std::thread::sleep(Duration::from_millis(u64::from(LOOK_EVERY)));
        match world.power.session_locked() {
            Some(true) => saw_locked = true,
            Some(false) if saw_locked => {
                home.log("Guard: owner signed in to Windows.");
                if hung {
                    lock.end();
                    world.recover_volume();
                }
                return;
            }
            _ => {}
        }
        if !saw_locked && !world.pretend() && asked.elapsed() > Duration::from_secs(5) {
            world.power.lock_windows(&format!("retry: {reason}"));
            asked = Instant::now();
        }
        if link.deadline().is_some_and(|deadline| tick_ms() >= deadline) && (!hung || lock.has_ended()) {
            // Windows is locked already, which is all some owners want at zero.
            let (title, end): (_, &dyn Fn(&str)) = match config.expiry {
                ExpiryAction::ShutDown => ("Shutting down", &|reason| world.power.shut_down(reason)),
                ExpiryAction::SignOut => ("Signing out", &|reason| world.power.sign_out(reason)),
                ExpiryAction::KeepAlarm | ExpiryAction::LockWindows => return,
            };
            alerts.send(title, "The countdown ran out.", true).wait(Duration::from_secs(6));
            end("countdown expired (guard)");
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_sees_what_the_lock_says() {
        let link = Link::create().unwrap();
        let theirs = Link::open(link.token()).unwrap();
        assert_eq!((theirs.state(), theirs.deadline()), (State::Armed, None));
        link.set_deadline(Some(5));
        link.set(State::WindowsLocked);
        assert_eq!((theirs.state(), theirs.deadline()), (State::WindowsLocked, Some(5)));
        link.set_deadline(None);
        link.set(State::Disarmed);
        assert_eq!((theirs.state(), theirs.deadline()), (State::Disarmed, None));
        assert!(Link::open("nonsense").is_none() && Link::open(&"0".repeat(32)).is_none());
    }

    #[test]
    fn it_needs_to_know_whom_to_guard() {
        let world = crate::world::pretend::world();
        let run = |arguments: &[&str]| run(&world, &arguments.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>());
        assert_eq!(run(&["--guard"]), 2);
        assert_eq!(run(&["--guard", "x", "y"]), 2);
        assert_eq!(run(&["--guard", "0", "y"]), 3);
        assert_eq!(run(&["--guard", &std::process::id().to_string(), "y"]), 3);
    }
}
