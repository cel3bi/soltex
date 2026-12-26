//! What the lock's own thread and its watch thread share, and what the watch thread does. Handing over to the Windows lock is here,
//! so it works even if the lock's own thread is stuck.

use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use crate::alerts::Alerts;
use crate::clock::tick_ms;
use crate::config::VigilConfig;
use crate::cover::{Cover, Wish};
use crate::crew;
use crate::guard::{Link, State};
use crate::input::Input;
use crate::panels::Panels;
use crate::remote::{self, Remote};
use crate::secret::PinCheck;
use crate::sentinel::Watcher;
use crate::win::Event;
use crate::window;
use crate::world::World;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Arming,
    Dark,
    Awake,
    Countdown,
    Final,
    WindowsLocked,
    Unlocking,
}

/// Something for the lock's own thread to deal with.
#[derive(Debug)]
pub(crate) enum News {
    Input(Input),
    /// Take the keyboard back from whatever has come to the front.
    TakeFront,
    /// The cover kept what somebody typed from an admin window.
    Typed,
    /// Someone started or stopped using the PC over RustDesk.
    RemoteSession(bool),
    Checked {
        result: PinCheck,
        second: bool,
        /// The settings as they are now, if the PIN in them can be read.
        current: Box<Option<VigilConfig>>,
    },
    /// This PC has had it plugged in before, or hasn't.
    PluggedIn(bool),
    /// Windows has the screen now.
    HandedOver,
    Unlock(String),
    /// Whoever asked for the prompt over RustDesk should be able to type at it by now.
    InFrontByNow,
    /// What the alarm says is ready, for the owner who's only trying it.
    SpeechReady,
    /// Everything that has to happen before the end has.
    ReadyToEnd,
    /// Windows was told to shut down or sign out a while ago.
    StillHere,
    /// The countdown is over, and what it recorded has been sent.
    PutAway,
    #[cfg(test)]
    Drive(String),
}

/// Reaches the lock's own thread from any other.
#[derive(Clone)]
pub(crate) struct Post {
    pub(crate) sender: Sender<News>,
    pub(crate) wake: Arc<Event>,
}

impl Post {
    pub(crate) fn send(&self, news: News) {
        let _ = self.sender.send(news);
        self.wake.set();
    }

    pub(crate) fn send_after(&self, delay: Duration, news: News) {
        let me = self.clone();
        let _ = crew::call(move || {
            std::thread::sleep(delay);
            me.send(news);
        });
    }
}

pub(crate) struct Shared {
    pub(crate) world: World,
    pub(crate) post: Post,
    stage: Mutex<Moment>,
    pub(crate) link: Link,
    pub(crate) cover: OnceLock<Cover>,
    pub(crate) panels: Panels,
    pub(crate) remote: Arc<Remote>,
    pub(crate) alerts: Alerts,
    pub(crate) guard: Mutex<Option<Child>>,
    /// There has been an alarm, and nobody has got in since.
    pub(crate) counting: AtomicBool,
    /// Its countdown is over.
    pub(crate) expired: AtomicBool,
    /// The cover should take the front from an admin window.
    pub(crate) take_front: AtomicBool,
    /// The monitors are free again.
    pub(crate) gone: AtomicBool,
}

struct Moment {
    phase: Phase,
    /// Windows' own lock has been up since it was handed over to.
    saw_windows_locked: bool,
}

const SWITCHED: &str = "Win+L or a user switch.";

impl Shared {
    pub(crate) fn new(world: World, post: Post, link: Link, panels: Panels, remote: Arc<Remote>, alerts: Alerts) -> Self {
        Self {
            world,
            post,
            stage: Mutex::new(Moment { phase: Phase::Arming, saw_windows_locked: false }),
            link,
            cover: OnceLock::new(),
            panels,
            remote,
            alerts,
            guard: Mutex::new(None),
            counting: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            take_front: AtomicBool::new(false),
            gone: AtomicBool::new(false),
        }
    }

    fn moment(&self) -> MutexGuard<'_, Moment> {
        self.stage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn phase(&self) -> Phase {
        self.moment().phase
    }

    /// The next phase, unless Windows has taken over or it's on its way out: neither is left for another. False then.
    pub(crate) fn enter(&self, phase: Phase) -> bool {
        let mut now = self.moment();
        let open = !matches!(now.phase, Phase::WindowsLocked | Phase::Unlocking);
        if open {
            now.phase = phase;
        }
        open
    }

    /// The way out, once. False if it has been taken already.
    pub(crate) fn leave(&self) -> bool {
        std::mem::replace(&mut self.moment().phase, Phase::Unlocking) != Phase::Unlocking
    }

    pub(crate) fn log(&self, message: impl AsRef<str>) {
        self.world.home.log(message);
    }

    pub(crate) fn cover(&self, wish: Wish) {
        if let Some(cover) = self.cover.get() {
            cover.set(wish);
        }
    }

    /// Hands over to the real Windows lock. From any thread, whatever state the lock's own is in.
    pub(crate) fn hand_over(self: &Arc<Self>, reason: &str, already_locked: bool, title: &str) {
        if self.world.trying() {
            self.post.send(News::Unlock(format!("just a try: {}", reason.trim_end_matches('.'))));
            return;
        }
        {
            let mut now = self.moment();
            if matches!(now.phase, Phase::WindowsLocked | Phase::Unlocking) {
                return;
            }
            *now = Moment { phase: Phase::WindowsLocked, saw_windows_locked: already_locked };
        }
        self.link.set(State::WindowsLocked);
        if !already_locked {
            self.world.power.lock_windows(reason);
        }
        self.cover(Wish::default());
        self.log(format!("Tamper: {reason}"));
        self.post.send(News::HandedOver);
        let counting = self.counting.load(Relaxed) && !self.expired.load(Relaxed);
        let tail = if counting { " The countdown is still running." } else { "" };
        self.alerts.send(title, &format!("{reason} Windows lock is up.{tail}"), true);
        if !already_locked && !self.world.pretend() {
            let (me, reason) = (Arc::clone(self), reason.to_owned());
            let _ = crew::call(move || {
                std::thread::sleep(Duration::from_secs(5));
                if me.phase() == Phase::WindowsLocked && me.world.power.session_locked() != Some(true) {
                    me.world.power.lock_windows(&format!("retry: {reason}"));
                }
            });
        }
    }
}

pub(crate) const BYPASS: &str = "Lock bypass attempt";

/// What the watch thread sees, and what it makes of it.
pub(crate) struct Watch {
    shared: Arc<Shared>,
    eyes: Mutex<Eyes>,
}

/// Kept from one look to the next.
#[derive(Default)]
struct Eyes {
    remote: bool,
    /// A UAC prompt during a RustDesk session may stay up until then.
    uac_until: Option<i64>,
    /// Another window has been in front since then.
    foreign_since: Option<i64>,
    last_reclaim: i64,
    last_physical: i32,
}

const RECLAIM_EVERY: i64 = 400;

impl Watch {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self { shared, eyes: Mutex::default() }
    }

    /// Somebody has done something to get past. What, or `None`.
    fn look(&self, eyes: &mut Eyes, now: i64) -> Option<(String, bool, &'static str)> {
        let shared = &self.shared;
        let world = &shared.world;
        if shared.link.state() == State::Armed {
            let mut guard = shared.guard.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.as_mut().is_some_and(|guard| matches!(guard.try_wait(), Ok(Some(_)))) {
                return Some(("Vigil's guard process got killed.".into(), false, BYPASS));
            }
        }

        if let Some(until) = eyes.uac_until {
            if world.power.secure_desktop().is_none() {
                eyes.uac_until = None;
            } else if now > until {
                eyes.uac_until = None;
                let locked = world.power.session_locked() == Some(true);
                return Some(((if locked { SWITCHED } else { "The secure screen stayed up." }).into(), locked, BYPASS));
            } else {
                // The prompt gone but the secure screen still up is Ctrl+Alt+Del, or just closing: that gets a second and a half.
                if !world.power.uac_prompt() {
                    eyes.uac_until = Some(until.min(now + 1500));
                }
                return None;
            }
        }

        let cover = shared.cover.get();
        let physical = cover.map_or(0, Cover::physical);
        if std::mem::replace(&mut eyes.last_physical, physical) != physical && physical != 0 {
            shared.post.send(News::Typed);
        }

        let remote = shared.remote.active();
        if std::mem::replace(&mut eyes.remote, remote) != remote {
            eyes.foreign_since = None;
            shared.log(if remote {
                "RustDesk session: its input goes to the desktop, screens stay black."
            } else {
                "RustDesk session over."
            });
            shared.post.send(News::RemoteSession(remote));
        }

        shared.take_front.store(false, Relaxed);
        let process = window::front_process();
        if process == 0 {
            return None;
        }
        if process == std::process::id() {
            eyes.foreign_since = None;
            return None;
        }
        let elevated = remote::is_elevated(process);
        // The owner is using other windows over RustDesk. An admin window is the exception: Windows hides physical keys from Vigil
        // while one has focus, so it only counts while the owner is actively at it.
        if remote && !shared.counting.load(Relaxed) && (!elevated || shared.remote.since_input() < 60_000) {
            eyes.foreign_since = None;
            return None;
        }
        let mut take_back = || {
            if now - eyes.last_reclaim > RECLAIM_EVERY {
                eyes.last_reclaim = now;
                shared.post.send(News::TakeFront);
            }
        };
        if remote::is_rustdesk(process) {
            take_back();
            return None;
        }
        let since = *eyes.foreign_since.get_or_insert_with(|| {
            shared.log(format!("Focus: {} came to the front; taking it back.", remote::name_of(process)));
            now
        });
        if cover.is_some_and(Cover::alive) {
            // It's above everything and keeps physical input from admin windows, so what's in front is no way in. And it can take
            // the front from one of those, which Vigil can't: it's asked each time this turns true.
            shared.take_front.store((now - since) / 500 % 2 == 1, Relaxed);
        } else if now - since > if elevated { 3_000 } else { 15_000 } {
            // An admin window hides physical keys from Vigil, so there's no waiting. Any other gets none of them, focus or not.
            let reason = format!("{} came to the front and wouldn't go.", remote::name_of(process));
            return Some((reason, false, "A window got in the way"));
        }
        take_back();
        None
    }
}

impl Watcher for Watch {
    fn input(&self, input: Input) {
        self.shared.post.send(News::Input(input));
    }

    fn secure_desktop(&self) {
        let shared = &self.shared;
        if matches!(shared.phase(), Phase::WindowsLocked | Phase::Unlocking) {
            return;
        }
        if shared.world.power.session_locked() == Some(true) {
            shared.hand_over(SWITCHED, true, BYPASS);
            return;
        }
        let uac = shared.world.power.uac_prompt();
        if uac && shared.remote.since_input() < 60_000 && !shared.counting.load(Relaxed) {
            // The owner is on RustDesk and something asked for admin: let them answer it.
            shared.log("UAC prompt during a RustDesk session; waiting for an answer.");
            self.eyes.lock().unwrap_or_else(PoisonError::into_inner).uac_until = Some(tick_ms() + 45_000);
            return;
        }
        let reason = if uac { "A UAC prompt popped up (probably a background installer)." } else { "Ctrl+Alt+Del pressed." };
        shared.hand_over(reason, false, BYPASS);
    }

    fn session_lock(&self, locked: bool) {
        let shared = &self.shared;
        if locked {
            shared.moment().saw_windows_locked = true;
            shared.hand_over(SWITCHED, true, BYPASS);
            return;
        }
        let signed_in = {
            let now = shared.moment();
            now.phase == Phase::WindowsLocked && now.saw_windows_locked
        };
        if !signed_in {
            return;
        }
        shared.log("Owner signed in to Windows.");
        shared.post.send(News::Unlock("Windows sign-in".into()));
        let me = Arc::clone(shared);
        let _ = crew::call(move || {
            // If the lock's own thread is stuck, still finish: panels on, then gone.
            std::thread::sleep(Duration::from_secs(9));
            if !me.gone.load(Relaxed) {
                me.log("Still not unlocked; ending.");
                me.panels.wake_all(Duration::from_secs(5));
                me.link.set(State::Disarmed);
                crate::win::end_now(0);
            }
        });
    }

    fn tick(&self) {
        if matches!(self.shared.phase(), Phase::WindowsLocked | Phase::Unlocking | Phase::Final) {
            return;
        }
        let found = self.look(&mut self.eyes.lock().unwrap_or_else(PoisonError::into_inner), tick_ms());
        if let Some((reason, already_locked, title)) = found {
            self.shared.hand_over(&reason, already_locked, title);
        }
    }
}
