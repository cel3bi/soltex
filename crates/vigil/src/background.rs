//! What Vigil does while the PC isn't locked: it locks it when nobody has been there for a while, when the lock's keys are pressed,
//! or when Discord says so. Nothing of it runs for an owner without a PIN.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::UI::WindowsAndMessaging::{
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, WM_HOTKEY,
};

use crate::config::VigilConfig;
use crate::discord::{self, Commands, Discord};
use crate::home::Home;
use crate::hotkey::Hotkey;
use crate::win::Event;

/// How the background part is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackgroundState {
    /// The keys that lock, if they do.
    pub hotkey: Option<Hotkey>,
    /// Another program has those keys.
    pub hotkey_taken: bool,
    /// It locks after this many minutes with nobody here. 0: it doesn't.
    pub auto_lock_minutes: i32,
    /// `/lock` works, as far as Discord can be reached.
    pub discord: bool,
    /// The separate Vigil app is running, and does all of this. Nothing happens here until it's gone.
    pub elsewhere: bool,
}

impl BackgroundState {
    /// What it does by itself, in a line, for the notification area. `None` if that's nothing.
    pub fn describe(&self) -> Option<String> {
        let minutes = self.auto_lock_minutes;
        let after = format!("after {minutes} minute{} with nobody here", if minutes == 1 { "" } else { "s" });
        match (minutes > 0, self.discord) {
            (true, true) => Some(format!("Vigil locks {after}, or with /lock in Discord")),
            (true, false) => Some(format!("Vigil locks {after}")),
            (false, true) => Some("Vigil locks with /lock in Discord".into()),
            (false, false) => None,
        }
    }
}

/// The PC, as far as this is concerned.
pub(crate) trait Desk: Send + Sync {
    /// How long since anyone touched a key or the mouse.
    fn idle(&self) -> Duration;
    /// Vigil's lock is up.
    fn locked(&self) -> bool;
    fn windows_locked(&self) -> bool;
    /// The separate Vigil app is running.
    fn elsewhere(&self) -> bool;
    /// Something's on that nobody would be touching anything for: a game, a presentation, a film.
    fn busy(&self) -> bool;
    fn lock(&self);
    /// Takes these keys for the calling thread, instead of the ones before. False if another program has them.
    fn take_keys(&self, keys: Option<Hotkey>) -> bool;
    /// Listens to Discord until told to stop. `None`: not here.
    fn discord(&self) -> Option<Discord>;
}

/// Runs for as long as this lives.
pub struct Background {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    home: Home,
    desk: Arc<dyn Desk>,
    changed: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<BackgroundState>,
    wake: Event,
    over: AtomicBool,
    reload: AtomicBool,
    keys_rest: AtomicBool,
}

impl Background {
    /// `changed` is told, from another thread, when [`Self::snapshot`] gives something new.
    #[cfg(not(test))]
    pub fn start(home: &Home, changed: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        home.must_be_real()?;
        Self::with(home, Arc::new(real::ThisPc { home: home.clone() }), changed)
    }

    fn with(home: &Home, desk: Arc<dyn Desk>, changed: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        let shared = Arc::new(Shared {
            home: home.clone(),
            desk,
            changed,
            state: Mutex::default(),
            wake: Event::new().map_err(|error| error.message())?,
            over: AtomicBool::new(false),
            reload: AtomicBool::new(true),
            keys_rest: AtomicBool::new(false),
        });
        let theirs = shared.clone();
        let thread = std::thread::Builder::new()
            .name("Vigil background".into())
            .spawn(move || theirs.run())
            .map_err(|_| "Vigil couldn't be started.".to_owned())?;
        Ok(Self { shared, thread: Some(thread) })
    }

    pub fn snapshot(&self) -> BackgroundState {
        self.shared.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The settings have changed. Without this it takes up to half a minute to notice.
    pub fn refresh(&self) {
        self.shared.reload.store(true, Relaxed);
        self.shared.wake.set();
    }

    /// While the owner is choosing other keys, the ones they have do nothing: pressing them again must not lock the PC.
    pub fn rest_keys(&self, rest: bool) {
        if self.shared.keys_rest.swap(rest, Relaxed) != rest {
            self.refresh();
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.shared.over.store(true, Relaxed);
        self.shared.wake.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Listening to Discord, until this goes.
struct Listening {
    token: String,
    stop: Arc<Event>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.stop.set();
        crate::crypto::wipe_text(&mut self.token);
    }
}

const LOOK_EVERY: Duration = Duration::from_secs(5);
/// With nothing to look at but the settings.
const RARELY: Duration = Duration::from_secs(30);

impl Shared {
    fn run(self: Arc<Self>) {
        let mut config = VigilConfig::default();
        let mut read: Option<SystemTime> = None;
        let mut listening: Option<Listening> = None;
        let (mut away, mut elsewhere) = (false, false);
        while !self.over.load(Relaxed) {
            if self.desk.elsewhere() != elsewhere {
                elsewhere = !elsewhere;
                self.reload.store(true, Relaxed);
            }
            let saved = std::fs::metadata(self.home.config_file()).and_then(|about| about.modified()).ok();
            if self.reload.swap(false, Relaxed) || saved != read {
                let now = self.home.load();
                // A file that couldn't be read just now is no reason to stop: perhaps the next time.
                if now.has_pin() || saved.is_none() {
                    (config, read) = (now, saved);
                    self.apply(&config, elsewhere, &mut listening);
                }
            }
            if config.has_pin() && config.auto_lock_minutes > 0 && !elsewhere {
                away = self.look(config.auto_lock_minutes, away);
            }
            if self.wait(if config.auto_lock_minutes > 0 || elsewhere { LOOK_EVERY } else { RARELY }) {
                self.lock();
            }
        }
        drop(listening);
        self.desk.take_keys(None);
    }

    /// Does what the settings say from now on.
    fn apply(self: &Arc<Self>, config: &VigilConfig, elsewhere: bool, listening: &mut Option<Listening>) {
        let ready = config.has_pin() && !elsewhere;
        let keys = Hotkey::parse(&config.hotkey).filter(|_| ready && !self.keys_rest.load(Relaxed));
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if keys != state.hotkey || state.hotkey_taken {
            state.hotkey_taken = !self.desk.take_keys(keys);
            if state.hotkey_taken {
                self.home.log("Shortcut: another program has it.");
            }
        }
        let token = config.bot_token().filter(|_| ready);
        if listening.as_ref().map(|listening| listening.token.as_str()) != token.as_deref() {
            *listening = None;
            *listening = token.and_then(|token| self.listen(token));
        }
        state.hotkey = keys;
        state.auto_lock_minutes = if ready { config.auto_lock_minutes } else { 0 };
        state.discord = listening.is_some();
        state.elsewhere = elsewhere;
        let before = std::mem::replace(&mut *self.state.lock().unwrap_or_else(PoisonError::into_inner), state.clone());
        if before != state {
            (self.changed)();
        }
    }

    fn listen(self: &Arc<Self>, token: String) -> Option<Listening> {
        let discord = self.desk.discord()?;
        let stop = Arc::new(Event::new().ok()?);
        let (me, theirs, there) = (self.clone(), token.clone(), stop.clone());
        std::thread::Builder::new()
            .name("Vigil Discord".into())
            .spawn(move || {
                let mut token = theirs;
                let commands: Arc<dyn Commands> = Arc::new(FromDiscord(me.clone()));
                discord::listen(&me.home, &discord, &token, &commands, &there);
                crate::crypto::wipe_text(&mut token);
            })
            .ok()?;
        Some(Listening { token, stop })
    }

    /// Locks if they've been gone long enough. Once for each time they go: if it was unlocked again without a key or the mouse
    /// (over RustDesk, say), it's left at that. True while they're away and that has been seen to.
    fn look(&self, minutes: i32, away: bool) -> bool {
        let idle = self.desk.idle();
        if idle < Duration::from_secs(u64::from(minutes.unsigned_abs()) * 60) {
            return false;
        }
        if away || self.desk.locked() || self.desk.windows_locked() || self.desk.busy() {
            return away;
        }
        self.home.log(format!("Nobody here for {} minutes: locking.", idle.as_secs() / 60));
        self.desk.lock();
        true
    }

    fn lock(&self) {
        if !self.desk.locked() {
            self.desk.lock();
        }
    }

    /// True if the lock's keys were pressed.
    fn wait(&self, limit: Duration) -> bool {
        let woken = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[self.wake.handle().raw()]), limit.as_millis() as u32, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if woken == WAIT_OBJECT_0 {
            return false;
        }
        let (mut message, mut pressed) = (MSG::default(), false);
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            pressed |= message.message == WM_HOTKEY;
        }
        pressed
    }
}

/// What Discord can ask for. Locking is all it can ever do.
struct FromDiscord(Arc<Shared>);

impl Commands for FromDiscord {
    fn lock(&self, who: &str) -> String {
        let desk = &self.0.desk;
        if desk.locked() {
            return "It's locked already.".into();
        }
        if desk.windows_locked() {
            return "Windows is locked already.".into();
        }
        self.0.home.log(format!("Discord: /lock from {who}."));
        desk.lock();
        "Locking it now.".into()
    }

    fn status(&self) -> String {
        let desk = &self.0.desk;
        if desk.locked() {
            return "Locked.".into();
        }
        if desk.windows_locked() {
            return "Windows is locked, but Vigil isn't up.".into();
        }
        let minutes = desk.idle().as_secs() / 60;
        if minutes < 1 {
            return "Not locked, and someone's using it now.".into();
        }
        let (number, unit) = if minutes >= 60 { (minutes / 60, "hour") } else { (minutes, "minute") };
        format!("Not locked. Nobody's touched it for {number} {unit}{}.", if number == 1 { "" } else { "s" })
    }
}

#[cfg(not(test))]
mod real {
    use super::*;
    use std::cell::Cell;

    use windows::Win32::System::Power::{CallNtPowerInformation, ES_DISPLAY_REQUIRED, SystemExecutionState};
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetLastInputInfo, HOT_KEY_MODIFIERS, LASTINPUTINFO, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};

    use crate::power::{Power, Windows};
    use crate::win::OnlyOne;

    pub(super) struct ThisPc {
        pub(super) home: Home,
    }

    const KEYS: i32 = 1;

    thread_local! {
        static HELD: Cell<bool> = const { Cell::new(false) };
    }

    impl Desk for ThisPc {
        fn idle(&self) -> Duration {
            let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
            let known = unsafe { GetLastInputInfo(&mut last) }.as_bool();
            Duration::from_millis(if known { u64::from(unsafe { GetTickCount() }.wrapping_sub(last.dwTime)) } else { 0 })
        }

        fn locked(&self) -> bool {
            crate::start::is_locked(&self.home)
        }

        fn elsewhere(&self) -> bool {
            OnlyOne::is_taken("Local\\Vigil-tray-3b0c5d17")
        }

        fn windows_locked(&self) -> bool {
            Windows(self.home.clone()).session_locked() == Some(true)
        }

        fn busy(&self) -> bool {
            let full_screen = unsafe { SHQueryUserNotificationState() }
                .is_ok_and(|state| [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE].contains(&state));
            let mut kept_on = 0u32;
            let asked = unsafe { CallNtPowerInformation(SystemExecutionState, None, 0, Some((&raw mut kept_on).cast()), 4) };
            full_screen || asked.is_ok() && kept_on & ES_DISPLAY_REQUIRED.0 != 0
        }

        fn lock(&self) {
            let _ = crate::start::start_lock(&self.home); // which has logged what went wrong
        }

        fn take_keys(&self, keys: Option<Hotkey>) -> bool {
            if HELD.replace(false) {
                let _ = unsafe { UnregisterHotKey(None, KEYS) };
            }
            let Some(keys) = keys else { return true };
            let held = HOT_KEY_MODIFIERS(keys.modifiers()) | MOD_NOREPEAT;
            HELD.set(unsafe { RegisterHotKey(None, KEYS, held, keys.key_code()) }.is_ok());
            HELD.get()
        }

        fn discord(&self) -> Option<Discord> {
            Some(Discord::real())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Credential;
    use crate::home::scratch::Scratch;
    use std::sync::atomic::AtomicU32;
    use std::time::Instant;

    #[derive(Default)]
    struct Pretend {
        idle: Mutex<Duration>,
        locked: AtomicBool,
        windows_locked: AtomicBool,
        busy: AtomicBool,
        taken: AtomicBool,
        elsewhere: AtomicBool,
        locks: AtomicU32,
        keys: Mutex<Option<Hotkey>>,
    }

    impl Desk for Pretend {
        fn idle(&self) -> Duration {
            *self.idle.lock().unwrap()
        }
        fn locked(&self) -> bool {
            self.locked.load(Relaxed)
        }
        fn windows_locked(&self) -> bool {
            self.windows_locked.load(Relaxed)
        }
        fn elsewhere(&self) -> bool {
            self.elsewhere.load(Relaxed)
        }
        fn busy(&self) -> bool {
            self.busy.load(Relaxed)
        }
        fn lock(&self) {
            self.locks.fetch_add(1, Relaxed);
        }
        fn take_keys(&self, keys: Option<Hotkey>) -> bool {
            *self.keys.lock().unwrap() = keys;
            !self.taken.load(Relaxed) || keys.is_none()
        }
        fn discord(&self) -> Option<Discord> {
            None
        }
    }

    fn shared(home: &Home, desk: &Arc<Pretend>) -> Arc<Shared> {
        Arc::new(Shared {
            home: home.clone(),
            desk: desk.clone(),
            changed: Arc::new(|| ()),
            state: Mutex::default(),
            wake: Event::new().unwrap(),
            over: AtomicBool::new(false),
            reload: AtomicBool::new(true),
            keys_rest: AtomicBool::new(false),
        })
    }

    fn minutes(number: u64) -> Duration {
        Duration::from_secs(number * 60)
    }

    #[test]
    fn it_locks_once_for_each_time_they_go() {
        let (home, desk) = (Scratch::new(), Arc::new(Pretend::default()));
        let shared = shared(&home, &desk);
        assert!(!shared.look(5, false));
        *desk.idle.lock().unwrap() = minutes(4);
        assert!(!shared.look(5, false));
        *desk.idle.lock().unwrap() = minutes(6);
        assert!(shared.look(5, false));
        assert!(shared.look(5, true), "still away");
        assert_eq!(desk.locks.load(Relaxed), 1);
        *desk.idle.lock().unwrap() = Duration::ZERO;
        assert!(!shared.look(5, true), "back again");
        assert!(home.log_text().contains("Nobody here for 6 minutes: locking."));
    }

    #[test]
    fn it_does_not_lock_over_a_film_or_what_is_locked_already() {
        let (home, desk) = (Scratch::new(), Arc::new(Pretend::default()));
        let shared = shared(&home, &desk);
        *desk.idle.lock().unwrap() = minutes(60);
        for reason in [&desk.busy, &desk.locked, &desk.windows_locked] {
            reason.store(true, Relaxed);
            assert!(!shared.look(5, false), "and it's looked at again when that's over");
            reason.store(false, Relaxed);
        }
        assert_eq!(desk.locks.load(Relaxed), 0);
        assert!(shared.look(5, false));
    }

    #[test]
    fn what_discord_is_told() {
        let (home, desk) = (Scratch::new(), Arc::new(Pretend::default()));
        let bot = FromDiscord(shared(&home, &desk));
        assert_eq!(bot.status(), "Not locked, and someone's using it now.");
        for (idle, says) in [(1, "1 minute"), (59, "59 minutes"), (60, "1 hour"), (150, "2 hours")] {
            *desk.idle.lock().unwrap() = minutes(idle);
            assert_eq!(bot.status(), format!("Not locked. Nobody's touched it for {says}."));
        }
        assert_eq!(bot.lock("someone"), "Locking it now.");
        assert_eq!(desk.locks.load(Relaxed), 1);
        desk.windows_locked.store(true, Relaxed);
        assert_eq!(
            (bot.status().as_str(), bot.lock("x").as_str()),
            ("Windows is locked, but Vigil isn't up.", "Windows is locked already.")
        );
        desk.locked.store(true, Relaxed);
        assert_eq!((bot.status().as_str(), bot.lock("x").as_str()), ("Locked.", "It's locked already."));
        assert_eq!(desk.locks.load(Relaxed), 1);
    }

    #[test]
    fn it_does_what_the_settings_say_and_nothing_without_a_pin() {
        let (home, desk) = (Scratch::new(), Arc::new(Pretend::default()));
        *desk.idle.lock().unwrap() = minutes(10);
        let told = Arc::new(AtomicU32::new(0));
        let mut config = VigilConfig { auto_lock_minutes: 5, ..Default::default() };
        home.save(&mut config).unwrap();
        let count = told.clone();
        let background = Background::with(&home, desk.clone(), Arc::new(move || _ = count.fetch_add(1, Relaxed))).unwrap();
        let until = |what: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !what() {
                assert!(started.elapsed() < Duration::from_secs(10), "{:?}", background.snapshot());
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!((background.snapshot(), desk.locks.load(Relaxed)), (BackgroundState::default(), 0));

        config.set_secret(&home, Credential::Pin, "246810", None).unwrap();
        home.save(&mut config).unwrap();
        background.refresh();
        until(&|| desk.locks.load(Relaxed) == 1);
        let keys = Hotkey::parse("Ctrl+Alt+L");
        assert_eq!((background.snapshot().hotkey, *desk.keys.lock().unwrap(), background.snapshot().auto_lock_minutes), (keys, keys, 5));

        background.rest_keys(true);
        until(&|| desk.keys.lock().unwrap().is_none());
        assert!(!background.snapshot().hotkey_taken);
        background.rest_keys(false);
        until(&|| *desk.keys.lock().unwrap() == keys);

        // The separate app does it all, until it's gone.
        desk.elsewhere.store(true, Relaxed);
        background.refresh();
        until(&|| background.snapshot() == BackgroundState { elsewhere: true, ..Default::default() });
        assert_eq!(*desk.keys.lock().unwrap(), None);
        desk.elsewhere.store(false, Relaxed);
        background.refresh();
        until(&|| *desk.keys.lock().unwrap() == keys && !background.snapshot().elsewhere);

        desk.taken.store(true, Relaxed);
        (config.hotkey, config.auto_lock_minutes) = ("Ctrl+Shift+F9".into(), 0);
        home.save(&mut config).unwrap();
        background.refresh();
        until(&|| background.snapshot().hotkey_taken);
        assert_eq!(background.snapshot().describe(), None);
        assert!(told.load(Relaxed) >= 2);
        drop(background);
        assert_eq!(*desk.keys.lock().unwrap(), None);
    }

    #[test]
    fn the_line_in_the_notification_area() {
        let say = |auto_lock_minutes, discord| BackgroundState { auto_lock_minutes, discord, ..Default::default() }.describe();
        assert_eq!(say(1, false).unwrap(), "Vigil locks after 1 minute with nobody here");
        assert_eq!(say(10, true).unwrap(), "Vigil locks after 10 minutes with nobody here, or with /lock in Discord");
        assert_eq!(say(0, true).unwrap(), "Vigil locks with /lock in Discord");
        assert_eq!(say(0, false), None);
    }
}
