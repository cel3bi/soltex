//! The lock, start to finish.
//!
//! Dark (every covered monitor pure black, some switched off), any input: awake (the prompt's monitor on, the PIN box). A while
//! without input: dark again. The right PIN: everything back on, and it ends. Enough wrong tries: the countdown, which stays on the
//! screen. At zero, what the owner chose: lock Windows, sign out, shut down, or keep going. Ctrl+Alt+Del, UAC, Win+L, lost focus or
//! a killed guard: the real Windows lock, and signing in to Windows ends this one.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
};

use crate::alerts::{Alerts, Sending};
use crate::backdrop::{Backdrop, Idle};
use crate::camera::{self, Camera};
use crate::canvas::Way;
use crate::clock::{Stamp, tick_ms};
use crate::config::{Credential, ExpiryAction, MonitorMode, TriggerAction, VigilConfig};
use crate::cover::{Cover, Wish};
use crate::crew;
use crate::displays::{Monitor, layout, prompt_monitor};
use crate::drawer::{Drawer, View};
use crate::film::Picture;
use crate::guard::{Link, State};
use crate::home::Home;
use crate::input::Input;
use crate::panels::Panels;
use crate::power;
use crate::recordings;
use crate::remote::Remote;
use crate::scene::{Alarm, Stage, sooner};
use crate::secret::{MAX_PASSWORD, MIN_PASSWORD, MIN_PIN, PinCheck};
use crate::sentinel::Sentinel;
use crate::siren::{AlarmParts, Siren};
use crate::speech::prepare_speech;
use crate::triggers::{Charger, Usb};
use crate::watch::{BYPASS, News, Phase, Post, Shared, Watch};
use crate::win::{Event, OnlyOne, guarded};
use crate::window::{self, Used, Window};
use crate::world::{Mode, World};

/// Locks, and returns once it's over. The configuration must have a PIN that can be checked. An error means that it never started,
/// and that everything is as it was.
pub(crate) fn run(world: World, config: VigilConfig, only_one: OnlyOne) -> Result<(), String> {
    let mut lock = Lock::start(world, config)?;
    lock.keep_going();
    lock.finish(only_one);
    Ok(())
}

/// Work on a thread of its own, which someone may wait for but not forever.
struct Apart(Receiver<()>);

impl Apart {
    fn run(work: impl FnOnce() + Send + 'static) -> Self {
        let (working, done) = channel::<()>();
        let _ = crew::call(move || {
            let _working = working; // goes when this does, however it goes
            work();
        });
        Self(done)
    }

    /// False if it isn't done by then.
    fn wait(&self, limit: Duration) -> bool {
        self.0.recv_timeout(limit) != Err(RecvTimeoutError::Timeout)
    }
}

/// What has been typed so far.
struct Typed {
    keys: [char; MAX_PASSWORD],
    count: usize,
    /// A letter was typed: whatever this is, it isn't a PIN, so it's never checked.
    spoiled: bool,
    /// All there, and checked as soon as the pause after a wrong one is over.
    waits: bool,
}

impl Typed {
    fn clear(&mut self) {
        self.keys.fill('\0');
        std::hint::black_box(&self.keys);
        (self.count, self.spoiled, self.waits) = (0, false, false);
    }
}

/// One monitor with one of our windows on it.
struct Screen {
    window: Window,
    monitor: Monitor,
    /// What it shows while nobody's there, if it isn't black.
    idle: Option<Arc<Idle>>,
    alarm: Option<Arc<Backdrop>>,
    /// Something about it has changed.
    redraw: bool,
    /// It was still moving when it was last drawn.
    moving: bool,
    /// There's something on it to take away.
    lit: bool,
}

impl Screen {
    /// `stage`: the prompt or the alarm, if that's here and showing.
    fn view(&self, stage: Option<&Arc<Stage>>) -> View {
        match (stage, &self.alarm, &self.idle) {
            _ if self.window.is_see_through() => View::Black,
            (Some(stage), _, idle) => View::Stage(stage.clone(), idle.clone()),
            (None, Some(alarm), _) => View::Alarm(alarm.clone()),
            (None, None, Some(idle)) => View::Idle(idle.clone()),
            (None, None, None) => View::Black,
        }
    }
}

/// What the camera has recorded, and where it goes.
struct Evidence {
    home: Home,
    config: VigilConfig,
    camera: Camera,
    away: Mutex<bool>,
}

impl Evidence {
    /// The video, if there's a whole one. A camera that hangs doesn't hold anything else up for long.
    fn stop(&self) -> Option<PathBuf> {
        self.camera.stop(Duration::from_secs(9))
    }

    /// Where the owner wants it, once the camera has stopped and everything's been sent.
    fn put_away(&self) {
        let mut away = self.away.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::replace(&mut *away, true) {
            return;
        }
        let files = self.camera.files();
        let copied = recordings::copy(&self.home, &self.config, &files);
        if !self.config.keep_recordings && (copied || self.config.copy_dir.is_none()) {
            recordings::discard(&self.home, &files);
        }
    }

    /// Sends the photos as they come, as many as the owner wants.
    fn send_photos(&self, shared: &Shared, what: &str) {
        let mut last = None;
        for _ in 0..self.config.photos {
            let next = (0..40).find_map(|_| {
                std::thread::sleep(Duration::from_millis(500));
                self.camera.latest_photo().filter(|photo| last.as_ref() != Some(photo) || shared.phase() == Phase::Unlocking)
            });
            let Some(photo) = next.filter(|_| shared.phase() != Phase::Unlocking) else { return };
            let (home, config, copy) = (self.home.clone(), self.config.clone(), photo.clone());
            Apart::run(move || {
                recordings::copy(&home, &config, &[copy]);
            });
            if self.config.send_photo && shared.alerts.on() {
                let more = if self.config.send_video { "This is who. A video follows if the time runs out." } else { "This is who." };
                shared.alerts.send_file(&format!("{what}: photo"), more, &photo, true).wait(Duration::from_secs(120));
            }
            last = Some(photo);
        }
    }
}

/// The last messages, on their way.
enum Told {
    Nothing,
    Message(Sending),
    /// Someone used the second PIN.
    Second(Apart),
}

/// On its way out.
struct Leaving {
    /// The prompt has faded away by then, or doesn't matter any more.
    by: f64,
    alarmed: bool,
    /// Says when the monitors are back on.
    restored: Receiver<bool>,
    told: Told,
    _sign: Option<Event>,
}

struct Lock {
    shared: Arc<Shared>,
    home: Home,
    config: VigilConfig,
    words: bool,
    sentinel: Option<Sentinel>,
    drawer: Drawer,
    /// Whoever draws was let go of, and still drew something.
    late: Arc<AtomicBool>,
    next_frame: f64,
    stage: Arc<Stage>,
    screens: Vec<Screen>,
    /// The monitor with the prompt.
    prompt: String,
    monitors: Vec<Monitor>,
    layout: String,
    /// What the scenes count their time from.
    start: Instant,
    started_at: i64,
    news: Receiver<News>,
    wake: Arc<Event>,
    /// Vigil was opened again while locked.
    opened_again: Option<Event>,
    /// A picture has moved on.
    pictures: Arc<AtomicBool>,
    siren: Option<Siren>,
    evidence: Option<Arc<Evidence>>,
    usb: Option<Usb>,
    charger: Option<Charger>,
    typed: Typed,
    /// Since when a PIN is being checked.
    verifying: Option<i64>,
    wrong_tries: i32,
    /// Someone on RustDesk asked for the prompt.
    remote_prompt: bool,
    side_woken: bool,
    /// When the countdown gets to zero, and how late a recording may make that.
    deadline: Option<i64>,
    latest_zero: i64,
    last_count: Option<i32>,
    last_stretch: bool,
    /// Keys are left out until then, and for this much longer after each: they belong to something typed before.
    discard_until: i64,
    discard_gap: i64,
    /// Nothing is checked before then.
    blocked_until: i64,
    last_input: i64,
    last_wrong: i64,
    last_touched: i64,
    last_plugged: i64,
    last_clock: i64,
    last_second: i64,
    last_pointer: i64,
    pointer_failed: bool,
    next_tick: i64,
    next_upkeep: i64,
    /// The prompt's monitor can be switched off once it has faded.
    prompt_goes_off: bool,
    mistakes: u32,
    leaving: Option<Leaving>,
    /// What was in front before.
    used: Used,
    #[cfg(test)]
    watch: Arc<Watch>,
}

const LONG_AGO: i64 = i64::MIN / 2;
/// Between two frames, in milliseconds.
const FRAME: f64 = 8.0;

impl Lock {
    fn start(world: World, config: VigilConfig) -> Result<Self, String> {
        let home = world.home.clone();
        let used = Used::now();
        home.log(if world.pretend() { "Lock starting. (test mode)" } else { "Lock starting." });
        if config.keep_awake && !power::keep_awake(true) {
            home.log("SetThreadExecutionState failed.");
        }
        crew::stand_by();
        let plain = |error: windows::core::Error| error.message();
        let (sender, news) = channel();
        let wake = Arc::new(Event::new().map_err(plain)?);
        let remote = Remote::new(config.remote_control);
        remote.watch();
        let panels = Panels::new(&home, world.ddc.clone(), world.monitors.clone());
        let alerts = world.alerts(&config);
        let shared = Arc::new(Shared::new(world, Post { sender, wake: wake.clone() }, Link::create()?, panels, remote.clone(), alerts));
        // Input is captured before anything is drawn, so no key can reach another app.
        let words = config.credential == Credential::Password;
        let watch = Arc::new(Watch::new(shared.clone()));
        let sentinel = Sentinel::start(watch.clone(), shared.world.power.clone(), remote, words.then(|| config.keyboard.clone()))?;

        let pictures = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(Stage::new(&home, &config, &opener(&home, &pictures, &wake)));
        let late = Arc::new(AtomicBool::new(false));
        let now = tick_ms();
        let mut lock = Self {
            // The windows don't wait for it: they're black by themselves.
            drawer: Drawer::start(&home, Way::Card, wake.clone(), late.clone()),
            late,
            next_frame: 0.0,
            home,
            words,
            sentinel: Some(sentinel),
            stage,
            screens: Vec::new(),
            prompt: String::new(),
            monitors: Vec::new(),
            layout: String::new(),
            start: Instant::now(),
            started_at: now,
            news,
            wake,
            opened_again: None,
            pictures,
            siren: None,
            evidence: None,
            usb: None,
            charger: None,
            typed: Typed { keys: ['\0'; MAX_PASSWORD], count: 0, spoiled: false, waits: false },
            verifying: None,
            wrong_tries: 0,
            remote_prompt: false,
            side_woken: false,
            deadline: None,
            latest_zero: 0,
            last_count: None,
            last_stretch: false,
            discard_until: LONG_AGO,
            discard_gap: 0,
            blocked_until: LONG_AGO,
            last_input: now,
            last_wrong: LONG_AGO,
            last_touched: LONG_AGO,
            last_plugged: LONG_AGO,
            last_clock: LONG_AGO,
            last_second: LONG_AGO,
            last_pointer: LONG_AGO,
            pointer_failed: false,
            next_tick: now,
            next_upkeep: now,
            prompt_goes_off: false,
            mistakes: 0,
            leaving: None,
            used,
            #[cfg(test)]
            watch,
            config,
            shared,
        };
        if let Err(problem) = lock.cover_everything() {
            lock.undo();
            return Err(problem);
        }
        lock.settle_in();
        Ok(lock)
    }

    /// A window on every monitor.
    fn cover_everything(&mut self) -> Result<(), String> {
        self.monitors = self.shared.world.monitors.now();
        self.layout = layout(&self.monitors);
        self.prompt = prompt_monitor(&self.config, &self.monitors).map(|monitor| monitor.id.clone()).unwrap_or_default();
        for monitor in &self.monitors {
            let screen = self.screen(monitor).map_err(|error| error.message())?;
            self.screens.push(screen);
        }
        if let Some(screen) = self.prompt_screen() {
            let area = screen.monitor.area;
            self.stage().fit(area.width, area.height);
        }
        self.home.log(format!("Every monitor covered {} ms after Vigil started.", crate::win::age_ms()));
        Ok(())
    }

    fn screen(&self, monitor: &Monitor) -> windows::core::Result<Screen> {
        let mode = monitor.mode(&self.config);
        let see_through = mode == MonitorMode::Leave && monitor.id != self.prompt;
        let window = Window::new(monitor.area, see_through)?;
        if self.hides_from_capture() {
            self.hide_from_capture(&window, true);
        }
        Ok(Screen { window, monitor: monitor.clone(), idle: self.idle(mode), alarm: None, redraw: true, moving: false, lit: false })
    }

    fn idle(&self, mode: MonitorMode) -> Option<Arc<Idle>> {
        Idle::new(&self.home, &self.config, mode, &opener(&self.home, &self.pictures, &self.wake)).map(Arc::new)
    }

    /// Everything else, now that nothing can be seen any more.
    fn settle_in(&mut self) {
        let shared = self.shared.clone();
        let trying = shared.world.trying();
        self.hide_pointer();
        if let Some(launch) = shared.world.cover.clone() {
            let stage = self.prompt_screen().map_or(0, |screen| screen.window.handle().0 as isize);
            let _ = shared.cover.set(Cover::start(&self.home, launch, stage, !self.hides_from_capture()));
        }
        shared.link.beat();
        let guard = shared.world.guard.as_ref().and_then(|spawn| match spawn(shared.link.token()) {
            Ok(guard) => Some(guard),
            Err(error) => {
                shared.log(format!("Guard: {error}"));
                None
            }
        });
        let guarded_by = guard.as_ref().map_or_else(|| "missing".to_owned(), |guard| format!("pid {}", guard.id()));
        *shared.guard.lock().unwrap_or_else(PoisonError::into_inner) = guard;
        self.opened_again = Event::named(&self.home.name(OPENED_AGAIN), false).ok();
        let panels = shared.clone();
        window::when_windows_ends(Some(Box::new(move || {
            panels.panels.wake_all(Duration::from_secs(3));
        })));

        if !trying {
            let post = shared.post.clone();
            if self.config.on_usb != TriggerAction::Nothing && shared.world.mode == Mode::Real {
                self.usb = Usb::watch(move |known| post.send(News::PluggedIn(known)));
            }
            if self.config.on_unplugged != TriggerAction::Nothing && shared.world.mode == Mode::Real {
                self.charger = Some(Charger::new());
            }
        }
        let (home, config, post, mode) = (self.home.clone(), self.config.clone(), shared.post.clone(), shared.world.mode);
        Apart::run(move || {
            // Anything the alarm will say, said to a file now.
            guarded((), || prepare_speech(&home, &config));
            if mode == Mode::TryAlarm {
                post.send(News::SpeechReady);
            }
            if !trying {
                recordings::tidy(&home, &config, Stamp::now());
                recordings::sweep(&home, &config, SystemTime::now());
            }
        });
        if mode == Mode::TryAlarm {
            shared.post.send_after(Duration::from_secs(3), News::SpeechReady);
        }
        if self.config.tell_locked {
            shared.alerts.send("Locked", "Your PC is locked.", false);
        }
        for monitor in self.monitors.iter().filter(|monitor| monitor.id != self.prompt) {
            self.panel(monitor, false);
        }
        self.take_front();
        let now = self.now();
        self.stage().lock_in(now);
        let visible = self.screens.iter().filter(|screen| screen.window.is_see_through()).count();
        let left = if visible > 0 { format!(", {visible} left visible") } else { String::new() };
        shared.log(format!("Locked: {} displays covered{left}; guard {guarded_by}.", self.screens.len() - visible));
        #[cfg(test)]
        if let Some(script) = &shared.world.script {
            script.follow(shared.post.clone());
        }
    }

    /// The other way round, after a start that failed halfway: nobody is left behind a cover that can't be opened.
    fn undo(mut self) {
        self.shared.leave();
        self.shared.link.set(State::Disarmed);
        self.sentinel = None;
        self.drawer.close();
        self.screens.clear();
        window::when_windows_ends(None);
        self.shared.world.power.pointer(true);
        self.shared.panels.wake_all(Duration::from_secs(5));
        power::let_sleep();
    }

    // ---- going round ----

    /// To change it. What's being drawn right now stays as it is.
    fn stage(&mut self) -> &mut Stage {
        Arc::make_mut(&mut self.stage)
    }

    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    fn keep_going(&mut self) {
        while !self.leaving.as_ref().is_some_and(|leaving| self.now() >= leaving.by || !self.stage.is_showing(self.now())) {
            let went = guarded(false, || {
                self.step();
                true
            });
            if !went {
                // What it was has been logged. Whatever it leaves undone, Windows' own lock is up from here on.
                self.mistakes += 1;
                self.shared.hand_over("Vigil hit an error.", false, BYPASS);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn step(&mut self) {
        self.wait();
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&message) };
        }
        while self.leaving.is_none()
            && let Ok(news) = self.news.try_recv()
        {
            self.hear(news);
        }
        let seen = window::seen();
        if self.leaving.is_none() {
            if seen.monitors {
                self.monitors_changed();
            }
            if seen.touched {
                self.input(Input::Pointer);
            }
            let now = tick_ms();
            if now >= self.next_tick {
                self.tick(now);
                self.next_tick = now + if self.is_quiet() { 500 } else { 100 };
            }
            if now >= self.next_upkeep && self.leaving.is_none() {
                self.next_upkeep = now + self.upkeep(now);
            }
        }
        if seen.paint {
            self.redraw_all();
        }
        self.draw();
    }

    /// Nothing happens by itself, and nothing changes fast.
    fn is_quiet(&self) -> bool {
        matches!(self.shared.phase(), Phase::Dark | Phase::WindowsLocked)
            && self.deadline.is_none()
            && !(self.config.clock_seconds && self.screens.iter().any(|screen| matches!(screen.idle.as_deref(), Some(Idle::Clock(_)))))
    }

    /// Until there's something to do.
    fn wait(&mut self) {
        let (now, at) = (tick_ms(), self.now());
        let mut limit = (self.next_tick.min(self.next_upkeep) - now).clamp(0, 1000) as u32;
        let alarms = self.screens.iter().filter_map(|screen| screen.alarm.as_ref()?.next(at)).reduce(f64::min);
        let next = sooner(self.stage.next(at), alarms);
        let unfinished = self.leaving.is_some() || self.screens.iter().any(|screen| screen.redraw || screen.moving);
        // Not before the next frame, though. While the last one is still being drawn, being done with it is what wakes this.
        if let Some(next) = sooner(next, unfinished.then_some(at)) {
            limit = limit.min(((next.max(self.next_frame) - at).ceil().max(1.0)) as u32);
        }
        let handles: Vec<_> =
            [Some(&*self.wake), self.opened_again.as_ref()].into_iter().flatten().map(|event| event.handle().raw()).collect();
        let woken = unsafe { MsgWaitForMultipleObjectsEx(Some(&handles), limit, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if self.opened_again.is_some() && woken.0 == WAIT_OBJECT_0.0 + 1 {
            self.show_remote_prompt();
        }
    }

    fn hear(&mut self, news: News) {
        match news {
            News::Input(input) => self.input(input),
            News::TakeFront => self.take_front(),
            News::Typed => {
                // Someone at the desk typed at an admin window, and the cover kept it. Show the prompt, and drop the rest of what
                // they were typing, or the tail of a right PIN would count as a wrong one.
                self.input(Input::Pointer);
                self.clear_typed();
                (self.discard_until, self.discard_gap) = (tick_ms() + 1000, 1000);
            }
            News::RemoteSession(on) => {
                if self.deadline.is_none() && !self.remote_prompt {
                    self.let_through(on);
                }
                self.update_cover();
            }
            News::Checked { result, second, current } => self.checked(result, second, *current),
            News::PluggedIn(known) => self.plugged_in(known),
            News::HandedOver => self.handed_over(),
            News::Unlock(reason) => self.unlock(&reason, false),
            News::InFrontByNow => self.in_front_by_now(),
            News::SpeechReady => {
                if self.deadline.is_none() && matches!(self.shared.phase(), Phase::Arming | Phase::Dark | Phase::Awake) {
                    self.wake_up();
                    self.start_countdown(None);
                }
            }
            News::ReadyToEnd => self.end(),
            News::StillHere => {
                if self.shared.phase() == Phase::Final {
                    let (title, what) = self.ending();
                    self.shared.hand_over(&format!("Windows would not {what}."), false, title);
                }
            }
            News::PutAway => {
                if self.shared.world.mode == Mode::Test && self.config.expiry == ExpiryAction::LockWindows {
                    self.unlock("test: Windows lock simulated", false);
                }
            }
            #[cfg(test)]
            News::Drive(line) => self.drive(&line),
        }
    }

    // ---- the monitors ----

    fn prompt_screen(&self) -> Option<&Screen> {
        self.screens.iter().find(|screen| screen.monitor.id == self.prompt)
    }

    /// Is this one of the other monitors the alarm shows on?
    fn joins(&self, screen: &Screen) -> bool {
        screen.monitor.id != self.prompt && !screen.window.is_see_through() && screen.monitor.has_alarm(&self.config)
    }

    /// Only the ones the owner wants switched off are ever switched.
    fn panel(&self, monitor: &Monitor, on: bool) {
        if monitor.mode(&self.config) == MonitorMode::PowerOff {
            self.shared.panels.request(monitor, on);
        }
    }

    fn prompt_panel(&self, on: bool) {
        if let Some(screen) = self.prompt_screen() {
            self.panel(&screen.monitor, on);
        }
    }

    /// A panel that was switched off needs two or three seconds: they start now, to be there when the alarm is.
    fn wake_side_panels(&mut self) {
        if !std::mem::replace(&mut self.side_woken, true) {
            for screen in self.screens.iter().filter(|screen| self.joins(screen)) {
                self.panel(&screen.monitor, true);
            }
        }
    }

    /// For an owner who allows RustDesk. For everyone else a screenshot of a locked PC is black.
    fn hides_from_capture(&self) -> bool {
        self.shared.remote.enabled() && self.shared.world.mode != Mode::Test
    }

    fn hide_from_capture(&self, window: &Window, hide: bool) {
        if !window.hide_from_capture(hide) {
            self.home.log("Cover capture setting failed.");
        }
    }

    fn let_through(&mut self, on: bool) {
        for screen in &mut self.screens {
            if !screen.window.let_through(on) {
                self.home.log("Cover could not be made click-through.");
            }
            screen.redraw = true;
        }
    }

    /// Whoever is connected sees what's on the monitors, and can click and type at it.
    fn show_to_everyone(&mut self) {
        self.shared.remote.allow(false);
        self.let_through(false);
        for screen in &self.screens {
            self.hide_from_capture(&screen.window, false);
        }
    }

    fn take_front(&self) {
        if let Some(screen) = self.prompt_screen() {
            screen.window.take_front();
        }
    }

    fn hide_pointer(&mut self) {
        self.last_pointer = tick_ms();
        if !self.shared.world.power.pointer(false) && !std::mem::replace(&mut self.pointer_failed, true) {
            self.home.log("Pointer could not be hidden.");
        }
    }

    /// What's covered above everything: every monitor while dark, all but the prompt's while that shows, none in the alarm. When
    /// someone at the desk wakes it during a RustDesk session, only the PIN box shows through.
    fn update_cover(&self) {
        if self.shared.cover.get().is_none() {
            return;
        }
        let phase = self.shared.phase();
        let fading = phase == Phase::Dark && self.stage.is_showing(self.now());
        let beside_session = (phase == Phase::Awake || fading) && !self.remote_prompt && self.shared.remote.active();
        let prompt = self.prompt_screen();
        // It covers every other monitor or none, so one with something to see means none.
        let something = |screen: &Screen| screen.window.is_see_through() || screen.idle.is_some() && screen.monitor.id != self.prompt;
        self.shared.cover(Wish {
            others: matches!(phase, Phase::Arming | Phase::Dark | Phase::Awake) && !self.screens.iter().any(something),
            stage: phase == Phase::Dark && !fading && prompt.is_none_or(|screen| screen.idle.is_none()),
            guard_input: !matches!(phase, Phase::WindowsLocked | Phase::Unlocking),
            hole: prompt.filter(|_| beside_session).map(|screen| Stage::pin_area(screen.monitor.area, &self.config)),
            focus: self.remote_prompt || self.shared.take_front.load(Relaxed),
        });
    }

    fn monitors_changed(&mut self) {
        let monitors = self.shared.world.monitors.now();
        let new = layout(&monitors);
        // None at all is a PC whose monitors are all asleep. They come back.
        if new == self.layout || monitors.is_empty() || self.shared.phase() == Phase::Unlocking {
            return;
        }
        self.home.log(format!("Display layout changed ({} → {}).", self.monitors.len(), monitors.len()));
        self.layout = new;
        let before = std::mem::replace(
            &mut self.prompt,
            prompt_monitor(&self.config, &monitors).map(|monitor| monitor.id.clone()).unwrap_or_default(),
        );
        let mut old = std::mem::take(&mut self.screens);
        for monitor in &monitors {
            let wanted = if monitor.id == self.prompt { &before } else { &monitor.id };
            let there = old.iter().position(|screen| screen.monitor.id == *wanted && (monitor.id == self.prompt || *wanted != before));
            let screen = if let Some(index) = there {
                let mut screen = old.swap_remove(index);
                if screen.monitor.id != monitor.id {
                    screen.idle = self.idle(monitor.mode(&self.config));
                }
                screen.monitor = monitor.clone();
                screen.window.place(monitor.area);
                screen.redraw = true;
                screen
            } else {
                match self.screen(monitor) {
                    Ok(screen) => self.introduce(screen),
                    Err(error) => {
                        self.home.log(format!("{}: {}", monitor.name, error.message()));
                        self.shared.hand_over("A new monitor couldn't be covered.", false, BYPASS);
                        continue;
                    }
                }
            };
            self.screens.push(screen);
        }
        for screen in &old {
            self.drawer.forget(screen.window.handle());
        }
        self.monitors = monitors;
        if let Some(screen) = self.prompt_screen() {
            let area = screen.monitor.area;
            self.stage().fit(area.width, area.height);
        }
        if matches!(self.shared.phase(), Phase::Awake | Phase::Countdown) {
            self.prompt_panel(true); // it may have been one that's switched off
        }
        self.update_cover();
    }

    /// One that has just been plugged in does what the others are doing.
    fn introduce(&self, mut screen: Screen) -> Screen {
        if self.deadline.is_some() {
            self.hide_from_capture(&screen.window, false);
            if self.joins(&screen) {
                screen.alarm = Some(self.alarm_on_the_side());
            }
        } else if self.shared.remote.active() {
            screen.window.let_through(true);
        }
        screen
    }

    fn alarm_on_the_side(&self) -> Arc<Backdrop> {
        let words = self.config.alarm_words_everywhere;
        Arc::new(Backdrop::new(&self.home, &self.config, words, &opener(&self.home, &self.pictures, &self.wake), self.now()))
    }

    // ---- drawing ----

    fn redraw_all(&mut self) {
        for screen in &mut self.screens {
            screen.redraw = true;
        }
    }

    /// The prompt has something new to show.
    fn redraw(&mut self) {
        for screen in &mut self.screens {
            screen.redraw |= screen.monitor.id == self.prompt;
        }
    }

    fn draw(&mut self) {
        let now = self.now();
        let is_due = |next: Option<f64>| next.is_some_and(|at| at <= now);
        let prompt_due = is_due(self.stage.next(now));
        if self.stage().pass(now) && self.shared.phase() == Phase::Arming {
            self.go_dark();
        }
        if self.prompt_goes_off && !self.stage.is_showing(now) {
            self.prompt_goes_off = false;
            self.prompt_panel(false);
            self.update_cover();
        }
        if self.drawer.is_stuck() {
            self.home.log("Drawing is stuck; now with plain drawing.");
            self.drawer = Drawer::start(&self.home, Way::Plain, self.wake.clone(), self.late.clone());
            self.redraw_all();
        }
        if self.late.swap(false, Relaxed) {
            for screen in &mut self.screens {
                (screen.redraw, screen.lit) = (true, true); // whatever that was, it may not be black
            }
        }
        let pictures = self.pictures.swap(false, Relaxed);
        for screen in &mut self.screens {
            let due = if screen.monitor.id == self.prompt {
                prompt_due
            } else if let Some(alarm) = &mut screen.alarm {
                let due = is_due(alarm.next(now));
                if due {
                    Arc::make_mut(alarm).pass(now);
                }
                due
            } else {
                false
            };
            // The last step of something moving still has to be drawn once it has stopped.
            screen.redraw |= due || std::mem::replace(&mut screen.moving, due) || pictures;
        }
        if now < self.next_frame || self.drawer.is_busy() {
            return;
        }
        for screen in self.screens.iter_mut().filter(|screen| screen.redraw) {
            screen.redraw = false;
            let view = screen.view((screen.monitor.id == self.prompt && self.stage.is_showing(now)).then_some(&self.stage));
            let lit = !matches!(view, View::Black);
            if std::mem::replace(&mut screen.lit, lit) || lit {
                let area = screen.monitor.area;
                self.drawer.show(screen.window.handle(), (area.width, area.height), view, now);
                self.next_frame = now + FRAME;
            }
        }
    }

    // ---- input ----

    fn input(&mut self, input: Input) {
        let phase = self.shared.phase();
        if matches!(phase, Phase::WindowsLocked | Phase::Unlocking | Phase::Final) {
            return;
        }
        let now = tick_ms();
        self.last_input = now;
        if matches!(phase, Phase::Dark | Phase::Arming) {
            self.wake_up();
            self.home.log(format!("Wake source: {}.", input.name()));
            if phase == Phase::Dark && self.config.tell_touched && now - self.last_touched > 60_000 {
                self.last_touched = now;
                self.shared.alerts.send("Someone's there", "Something on your PC was touched.", false);
            }
            // Any key wakes it, and only what could be the PIN counts as more than that.
            if !matches!(input, Input::Digit(_) | Input::Char(_)) {
                return;
            }
        }
        if !matches!(input, Input::Pointer | Input::Quiet) && now < self.discard_until {
            self.discard_until = now + self.discard_gap;
            return;
        }
        if self.verifying.is_some() || self.typed.waits {
            return;
        }
        let awake = self.shared.phase() == Phase::Awake;
        match input {
            Input::Digit(key) | Input::Char(key) if self.typed.count < MAX_PASSWORD => {
                self.typed.keys[self.typed.count] = key;
                self.typed.count += 1;
                let count = self.typed.count;
                self.stage().set_entered(count);
                if awake {
                    self.stage().set_hint("");
                }
                if !self.typed.spoiled && self.typed.count == self.config.unlocks_at() {
                    self.submit();
                }
            }
            Input::Backspace if self.typed.spoiled => self.clear_typed(),
            Input::Backspace if self.typed.count > 0 => {
                self.typed.count -= 1;
                self.typed.keys[self.typed.count] = '\0';
                let count = self.typed.count;
                self.stage().set_entered(count);
            }
            Input::Escape if self.shared.world.mode == Mode::TryAlarm => self.unlock("just a try", false),
            // Back to the desktop over RustDesk.
            Input::Escape if self.remote_prompt && self.typed.count == 0 && self.deadline.is_none() => self.go_dark(),
            Input::Escape => self.clear_typed(),
            Input::Key if !self.words => self.typed.spoiled = true,
            Input::Enter if self.typed.spoiled => {
                self.clear_typed();
                if awake {
                    self.stage().set_hint("Digits only");
                }
            }
            Input::Enter => self.submit(),
            _ => {}
        }
        if self.words
            && let Some(sentinel) = &self.sentinel
        {
            Arc::make_mut(&mut self.stage).set_caps(sentinel.caps_lock());
        }
        self.redraw();
    }

    fn clear_typed(&mut self) {
        self.typed.clear();
        self.stage().set_entered(0);
        self.redraw();
    }

    /// Vigil was opened again while locked, which only someone on RustDesk can do: they get the prompt.
    fn show_remote_prompt(&mut self) {
        let phase = self.shared.phase();
        if !matches!(phase, Phase::Dark | Phase::Awake) || !self.shared.remote.active() {
            return;
        }
        self.home.log("Opened over RustDesk: showing the PIN prompt there.");
        self.remote_prompt = true;
        self.clear_typed();
        self.show_to_everyone();
        self.last_input = tick_ms();
        if phase == Phase::Dark {
            self.wake_up();
        }
        self.update_cover();
        self.take_front();
        self.shared.post.send_after(Duration::from_millis(700), News::InFrontByNow);
    }

    /// With an admin window in front Vigil can't see keys, and the PIN would be typed into that window. No front, no prompt.
    fn in_front_by_now(&mut self) {
        if self.remote_prompt
            && self.deadline.is_none()
            && self.shared.phase() == Phase::Awake
            && window::front_process() != std::process::id()
        {
            self.home.log("Could not bring the PIN prompt to the front; going back.");
            self.go_dark();
        }
    }

    fn wake_up(&mut self) {
        if !self.shared.enter(Phase::Awake) {
            return;
        }
        self.prompt_goes_off = false;
        self.update_cover();
        self.prompt_panel(true);
        let now = self.now();
        self.stage().reveal(now);
        self.redraw();
        if !self.shared.remote.active() {
            self.take_front(); // not from someone working over RustDesk; the hooks read the PIN anyway
        }
        self.wake_side_panels();
        self.next_tick = self.next_tick.min(tick_ms() + 100);
        self.home.log("Woken by input.");
    }

    fn go_dark(&mut self) {
        if !self.shared.enter(Phase::Dark) {
            return;
        }
        self.clear_typed();
        if std::mem::take(&mut self.remote_prompt) {
            self.shared.remote.allow(true);
            for screen in &self.screens {
                self.hide_from_capture(&screen.window, self.hides_from_capture());
            }
            self.let_through(self.shared.remote.active());
        }
        if self.deadline.is_none() && std::mem::take(&mut self.side_woken) {
            for monitor in self.monitors.iter().filter(|monitor| monitor.id != self.prompt) {
                self.panel(monitor, false);
            }
        }
        let now = self.now();
        self.stage().conceal(now);
        self.redraw();
        self.prompt_goes_off = true;
    }

    fn submit(&mut self) {
        if self.typed.count == 0 {
            return;
        }
        if self.typed.count < if self.words { MIN_PASSWORD } else { MIN_PIN } {
            self.clear_typed();
            if self.shared.phase() == Phase::Awake {
                let least = if self.words {
                    format!("Passwords have at least {MIN_PASSWORD} characters")
                } else {
                    format!("PIN is at least {MIN_PIN} digits")
                };
                self.stage().set_hint(&least);
            }
            return;
        }
        if tick_ms() < self.blocked_until {
            self.typed.waits = true;
            return;
        }
        let attempt = Attempt(self.typed.keys[..self.typed.count].iter().collect());
        self.clear_typed();
        self.verifying = Some(tick_ms());
        let (home, config, post) = (self.home.clone(), self.config.clone(), self.shared.post.clone());
        Apart::run(move || {
            let (result, second, current) = guarded((PinCheck::Unavailable, false, None), || attempt.check(&home, &config));
            post.send(News::Checked { result, second, current: Box::new(current) });
        });
    }

    fn checked(&mut self, result: PinCheck, second: bool, current: Option<VigilConfig>) {
        if let Some(current) = current {
            (self.config.pin, self.config.second_pin) = (current.pin, current.second_pin);
            (self.config.secret_length, self.config.second_length) = (current.secret_length, current.second_length);
        }
        self.verifying = None;
        if matches!(self.shared.phase(), Phase::WindowsLocked | Phase::Unlocking | Phase::Final) {
            return;
        }
        let now = tick_ms();
        self.redraw();
        match result {
            PinCheck::Correct => self.unlock(CORRECT, second),
            PinCheck::Unavailable => {
                // Not a wrong PIN, so no alarm; the Windows password still gets in.
                self.home.log("PIN check unavailable.");
                (self.blocked_until, self.last_input) = (now + 1200, now);
                let at = self.now();
                self.stage().check_unavailable(at);
            }
            PinCheck::Wrong => self.wrong(now),
        }
    }

    fn wrong(&mut self, now: i64) {
        // Yesterday's typo shouldn't count against today's.
        if self.deadline.is_none() && now - self.last_wrong > 15 * 60_000 {
            self.wrong_tries = 0;
        }
        self.wrong_tries += 1;
        self.home.log(format!("Wrong PIN entered ({}).", self.wrong_tries));
        (self.last_wrong, self.last_input) = (now, now);
        self.blocked_until = now + if self.wrong_tries >= 3 { 4000 } else { 1200 };
        // Nobody has read that it was wrong yet. Keys from now are still the end of it, and mustn't be the start of the next one.
        (self.discard_until, self.discard_gap) = (now + 400, 300);
        if self.deadline.is_some() {
            let at = self.now();
            self.stage().wrong_again(at);
        } else if self.wrong_tries < self.config.attempts {
            let left = self.config.attempts - self.wrong_tries;
            self.stage().wrong(left);
            if self.config.tell_wrong_try {
                self.shared.alerts.send(self.wrong_title(), &format!("Try {} of {}.", self.wrong_tries, self.config.attempts), false);
            }
        } else if self.shared.world.trying() {
            self.stage().set_hint("The countdown would start now");
        } else {
            self.start_countdown(None);
        }
    }

    fn wrong_title(&self) -> &'static str {
        if self.words { "Wrong password" } else { "Wrong PIN" }
    }

    // ---- the alarm ----

    fn plugged_in(&mut self, known: bool) {
        let now = tick_ms();
        if now - self.last_plugged < 5_000 {
            return;
        }
        // The hubs in monitors, and what's plugged into those, come and go when a monitor is switched off or on.
        if known && now - self.started_at.max(self.shared.panels.last_change()) < 12_000 {
            self.home.log("USB: something this PC knows came back with a monitor.");
            return;
        }
        self.last_plugged = now;
        self.react(self.config.on_usb, "USB plugged in", "Someone plugged something in to your PC while it was locked.");
    }

    /// Something was done to the PC itself.
    fn react(&mut self, action: TriggerAction, what: &str, message: &str) {
        let phase = self.shared.phase();
        if action == TriggerAction::Nothing || matches!(phase, Phase::Unlocking | Phase::Final) || self.shared.world.trying() {
            return;
        }
        self.home.log(format!("{what}."));
        if action == TriggerAction::Alarm && self.deadline.is_none() && matches!(phase, Phase::Arming | Phase::Dark | Phase::Awake) {
            if phase != Phase::Awake {
                self.wake_up();
            }
            self.start_countdown(Some((what, message)));
        } else {
            self.shared.alerts.send(what, message, true);
        }
    }

    /// `why`: what set it off, and how to say that, if it wasn't a wrong PIN.
    fn start_countdown(&mut self, why: Option<(&str, &str)>) {
        if !self.shared.enter(Phase::Countdown) {
            return;
        }
        let shared = self.shared.clone();
        let world = &shared.world;
        let seconds = world.countdown_seconds.unwrap_or(self.config.countdown_seconds);
        self.update_cover();
        // Someone connected over RustDesk sees the alarm, and can type the PIN from there.
        self.show_to_everyone();
        let zero = tick_ms() + i64::from(seconds) * 1000;
        (self.deadline, self.latest_zero) = (Some(zero), zero + 2000);
        shared.counting.store(true, Relaxed);
        shared.link.set_deadline(Some(zero));
        if self.config.camera_on
            && let Some(webcams) = &world.webcams
        {
            self.evidence = Camera::start(&self.home, &self.config, webcams.clone())
                .map(|camera| Arc::new(Evidence { home: self.home.clone(), config: self.config.clone(), camera, away: Mutex::new(false) }));
        }
        let recording = self.evidence.is_some();
        let about = Alarm { seconds, alerted: shared.alerts.on(), recording, trying: world.trying() };
        let now = self.now();
        let open = opener(&self.home, &self.pictures, &self.wake);
        Arc::make_mut(&mut self.stage).alarm(&self.home, about, &open, now);
        for index in 0..self.screens.len() {
            if self.joins(&self.screens[index]) {
                self.screens[index].alarm = Some(self.alarm_on_the_side());
            }
        }
        self.redraw_all();
        self.wake_side_panels();
        self.siren = Siren::start(&self.home, &self.config, AlarmParts::ALL, true, world.output.clone(), world.speakers.clone());
        self.home.log(format!(
            "Countdown started ({seconds} s, then {}). Camera {}.",
            self.config.expiry.word(),
            if recording { "recording" } else { "not recording" }
        ));
        let (what, message) = why.map_or_else(
            || {
                let once = if self.words { "Someone typed a wrong password." } else { "Someone typed a wrong PIN." };
                let message = if self.config.attempts == 1 { once.to_owned() } else { format!("{} wrong tries.", self.config.attempts) };
                (self.wrong_title(), message)
            },
            |(what, message)| (what, message.to_owned()),
        );
        let next = match self.config.expiry {
            ExpiryAction::ShutDown => format!("Shutting down in {seconds}s unless the right one goes in."),
            ExpiryAction::SignOut => format!("Signing out in {seconds}s unless the right one goes in."),
            ExpiryAction::LockWindows => format!("Windows locks in {seconds}s unless the right one goes in."),
            ExpiryAction::KeepAlarm => "The alarm is on until the right one goes in.".to_owned(),
        };
        let message = self.config.alert_text.as_deref().unwrap_or(&message);
        shared.alerts.send(what, &format!("{message} {next}"), true);
        if let Some(evidence) = self.evidence.clone() {
            let (shared, what) = (shared.clone(), what.to_owned());
            Apart::run(move || evidence.send_photos(&shared, &what));
        }
    }

    fn count(&mut self, now: i64) {
        let phase = self.shared.phase();
        let Some(zero) = self.deadline.filter(|_| matches!(phase, Phase::Countdown | Phase::WindowsLocked)) else { return };
        let left = (zero - now) as f64 / 1000.0;
        let expired = self.shared.expired.load(Relaxed);
        let mut remaining = left.ceil() as i32;
        let mut heard_at = 0.0;
        if let Some(siren) = &self.siren {
            if left <= siren.zero_at() {
                siren.start_count();
            }
            if !expired && let Some((heard, position)) = siren.number() {
                // The recording's own rhythm drives the number, so what's on the screen matches what's heard.
                (remaining, heard_at) = (heard, position);
                let mut zero = now + ((siren.zero_at() - position).max(0.0) * 1000.0) as i64;
                if zero > self.latest_zero {
                    zero = self.latest_zero;
                    remaining = remaining.min(((zero - now) as f64 / 1000.0).ceil() as i32);
                }
                self.deadline = Some(zero);
                self.shared.link.set_deadline(Some(zero));
            }
        }
        if left <= 13.0 && !std::mem::replace(&mut self.last_stretch, true) {
            // Every panel with the alarm on it is on for the last ten seconds.
            for screen in &self.screens {
                if screen.monitor.id == self.prompt || self.joins(screen) {
                    self.panel(&screen.monitor, true);
                }
            }
        }
        if phase == Phase::Countdown {
            self.stage().set_count(remaining.max(0));
            if remaining >= 1 && self.last_count != Some(remaining) {
                self.last_count = Some(remaining);
                self.home.log(format!("Count {remaining} (clip {heard_at:.2}s)."));
                self.alarm_second(remaining);
                if remaining <= 10
                    && let Some(siren) = &self.siren
                {
                    siren.beep();
                }
            }
        }
        if remaining <= 0 && !expired {
            if matches!(self.config.expiry, ExpiryAction::ShutDown | ExpiryAction::SignOut) { self.last_moments() } else { self.expire() }
        } else if expired && phase == Phase::Countdown && now / 1000 != self.last_second {
            // The alarm carries on past zero.
            self.last_second = now / 1000;
            self.alarm_second(0);
        }
    }

    /// Another second of it.
    fn alarm_second(&mut self, left: i32) {
        let now = self.now();
        self.stage().second(left, now);
        for screen in &mut self.screens {
            if let Some(alarm) = &mut screen.alarm {
                Arc::make_mut(alarm).second(left, now);
            }
        }
        self.redraw_all();
    }

    /// Zero, and the owner chose not to end the session: the alarm carries on, or Windows takes over.
    fn expire(&mut self) {
        let shared = self.shared.clone();
        shared.expired.store(true, Relaxed);
        shared.link.set_deadline(None); // nothing left for the guard to see to
        self.home.log("Countdown expired.");
        let lock_now = self.config.expiry == ExpiryAction::LockWindows;
        if lock_now {
            self.siren = None;
            shared.hand_over("The countdown ran out.", false, "Countdown ran out");
        } else {
            self.stage().expired();
            self.redraw();
        }
        let (evidence, send_video) = (self.evidence.clone(), self.config.send_video);
        Apart::run(move || {
            let video = evidence.as_ref().and_then(|evidence| evidence.stop()).filter(|_| send_video);
            if let Some(video) = video {
                shared.alerts.send_file("Time ran out", "Here's the video.", &video, true).wait(Duration::from_secs(180));
            } else if !lock_now {
                shared.alerts.send("Time ran out", "The alarm is still on.", true);
            }
            if let Some(evidence) = evidence {
                evidence.put_away();
            }
            shared.post.send(News::PutAway);
        });
    }

    fn ending(&self) -> (&'static str, &'static str) {
        if self.config.expiry == ExpiryAction::SignOut { ("Signing out", "sign out") } else { ("Shutting down", "shut down") }
    }

    /// Zero, and the session ends. The recording is finished and sent before the power goes.
    fn last_moments(&mut self) {
        self.shared.enter(Phase::Final); // not if Windows has the screen, but it ends all the same
        self.shared.expired.store(true, Relaxed); // Ctrl+Alt+Del from here on must not bring this round again
        self.home.log("Countdown expired.");
        let visible = self.stage.is_showing(self.now());
        if visible {
            self.stage().finish();
            self.redraw();
        }
        let (shared, evidence, (title, _)) = (self.shared.clone(), self.evidence.clone(), self.ending());
        let (home, config) = (self.home.clone(), self.config.clone());
        Apart::run(move || {
            let started = Instant::now();
            let video = evidence.as_ref().and_then(|evidence| evidence.stop());
            let files = evidence.map(|evidence| evidence.camera.files()).unwrap_or_default();
            let sending_since = Instant::now();
            let sent = match video.filter(|_| config.send_video) {
                Some(video) => shared.alerts.send_file(title, "Time ran out. Here's the video.", &video, true),
                None => shared.alerts.send(title, "Time ran out.", true),
            };
            let copied = Apart::run(move || {
                recordings::copy(&home, &config, &files);
            });
            const MOST: Duration = Duration::from_secs(15);
            sent.wait(MOST);
            copied.wait(MOST.saturating_sub(sending_since.elapsed()));
            if visible {
                std::thread::sleep(Duration::from_millis(3400).saturating_sub(started.elapsed()));
            }
            shared.post.send(News::ReadyToEnd);
        });
    }

    fn end(&mut self) {
        let shared = self.shared.clone();
        if shared.phase() == Phase::Unlocking {
            return; // the owner got in through Windows meanwhile
        }
        shared.link.set(State::Disarmed); // the guard must not get in the way
        self.siren = None; // and the speakers go back to how they were: Windows remembers them
        const REASON: &str = "wrong PIN countdown expired";
        if self.config.expiry == ExpiryAction::SignOut {
            shared.world.power.sign_out(REASON);
        } else {
            shared.world.power.shut_down(REASON);
        }
        if shared.world.mode == Mode::Test {
            self.unlock(SIMULATED, false);
        } else {
            shared.post.send_after(Duration::from_secs(20), News::StillHere);
        }
    }

    // ---- handing over, and the way out ----

    /// Windows has the screen now.
    fn handed_over(&mut self) {
        self.stage().blackout();
        self.shared.world.power.pointer(true);
        self.clear_typed();
        for screen in &mut self.screens {
            screen.alarm = None;
        }
        self.redraw_all();
        // Windows' own lock may switch the screens off after its while. The PC itself stays awake.
        if self.config.keep_awake {
            power::keep_awake(false);
        }
        for monitor in &self.monitors {
            self.panel(monitor, true);
        }
    }

    /// `second`: with the second PIN, which the owner wants to know about.
    fn unlock(&mut self, reason: &str, second: bool) {
        let shared = self.shared.clone();
        if !shared.leave() {
            return;
        }
        self.home.log(format!("Unlocking: {reason}."));
        self.update_cover();
        let sign = Event::named(&self.home.name(LEAVING), true).ok();
        self.opened_again = None;
        shared.world.power.pointer(true);
        (self.usb, self.charger) = (None, None);
        shared.link.set(State::Disarmed);
        shared.link.set_deadline(None);
        if let Some(sentinel) = &self.sentinel {
            sentinel.disarm();
        }
        self.siren = None;
        let alarmed = self.deadline.take().is_some() && reason != SIMULATED;
        if let Some(evidence) = &self.evidence {
            evidence.camera.end();
        }
        let restored = shared.panels.start_waking();
        let told = self.tell_unlocked(reason == CORRECT, second, alarmed);
        let now = self.now();
        self.stage().dissolve(now);
        self.redraw();
        self.leaving = Some(Leaving { by: now + 800.0, alarmed, restored, told, _sign: sign });
    }

    fn tell_unlocked(&self, typed: bool, second: bool, alarmed: bool) -> Told {
        let shared = self.shared.clone();
        let secret = if self.words { "password" } else { "PIN" };
        let (title, text) = if second {
            let look = self.config.camera_on && self.config.send_photo && self.evidence.is_none() && shared.world.webcams.is_some();
            let (home, config) = (self.home.clone(), self.config.clone());
            return Told::Second(Apart::run(move || tell_second(&shared.alerts, &home, look.then_some(&config), secret)));
        } else if alarmed {
            let text = if typed { format!("The right {secret} went in.") } else { "You signed in to Windows.".into() };
            ("All clear", text)
        } else if self.config.tell_unlocked && !shared.world.trying() {
            ("Unlocked", if typed { "Your PC is unlocked." } else { "Someone signed in to Windows." }.to_owned())
        } else {
            return Told::Nothing;
        };
        Told::Message(shared.alerts.send(title, &text, false))
    }

    /// Everything back to how it was, and the last messages on their way.
    fn finish(mut self, only_one: OnlyOne) {
        self.drawer.close();
        self.used.give_back(); // only now: an Enter after the PIN mustn't go there
        self.screens.clear();
        self.shared.gone.store(true, Relaxed);
        window::when_windows_ends(None);
        power::let_sleep();
        let Some(leaving) = self.leaving.take() else { return };
        let _ = leaving.restored.recv_timeout(Duration::from_secs(6));
        if let Some(evidence) = &self.evidence {
            evidence.stop();
        }
        self.sentinel = None;
        if let Some(cover) = self.shared.cover.get() {
            cover.close();
        }
        self.home.log("Unlocked.");
        drop(only_one); // it can be locked again
        drop(leaving._sign);
        match leaving.told {
            Told::Nothing => {}
            Told::Message(sent) => drop(sent.wait(Duration::from_secs(5))),
            Told::Second(work) => drop(work.wait(Duration::from_secs(14))),
        }
        if leaving.alarmed
            && let Some(evidence) = self.evidence.take()
        {
            Apart::run(move || evidence.put_away()).wait(Duration::from_secs(10));
        }
    }

    // ---- every so often ----

    fn tick(&mut self, now: i64) {
        self.update_cover();
        self.count(now);
        let phase = self.shared.phase();
        if self.typed.waits && now >= self.blocked_until {
            self.typed.waits = false;
            self.submit();
        }
        if self.verifying.is_some_and(|since| now - since > 20_000) {
            // Windows doesn't answer. If it does after all, that still counts.
            self.checked(PinCheck::Unavailable, false, None);
        }
        let patience = if self.remote_prompt { 30 } else { i64::from(self.config.idle_seconds) };
        if phase == Phase::Awake && self.verifying.is_none() && now - self.last_input > patience * 1000 {
            self.home.log(format!("No input for {patience} s; back to black."));
            self.go_dark();
        }
        if now - self.last_clock > if self.config.clock_seconds { 200 } else { 1000 } {
            self.last_clock = now;
            let (time, showing) = (Stamp::now(), self.stage.is_showing(self.now()));
            for screen in &mut self.screens {
                let there = screen.idle.as_mut().is_some_and(|idle| Arc::make_mut(idle).clock(time));
                screen.redraw |= there;
            }
            if showing && self.stage().clock(time) {
                self.redraw();
            }
        }
        if self.shared.world.max_seconds.is_some_and(|most| now - self.started_at > most as i64 * 1000) {
            self.home.log("TEST: time limit reached.");
            self.unlock("test time limit", false);
        }
    }

    /// Gives how long until the next.
    fn upkeep(&mut self, now: i64) -> i64 {
        const USUAL: i64 = 500;
        let shared = self.shared.clone();
        shared.link.beat();
        let (remote, cover) = (shared.remote.active(), shared.cover.get());
        if let Some(cover) = cover {
            cover.beat();
            if remote {
                cover.retry();
            }
        }
        if self.charger.as_mut().is_some_and(Charger::pulled_out) {
            self.react(self.config.on_unplugged, "Charger unplugged", "Someone unplugged your PC's charger while it was locked.");
        }
        if matches!(shared.phase(), Phase::WindowsLocked | Phase::Unlocking) {
            return USUAL;
        }
        if now - self.last_pointer > 2000 {
            self.hide_pointer();
        }
        for screen in &self.screens {
            if !screen.window.is_at(screen.monitor.area) {
                screen.window.place(screen.monitor.area);
            }
        }
        let ours: Vec<_> = self.screens.iter().map(|screen| screen.window.handle()).collect();
        if !window::on_top(&ours, cover.map_or(0, Cover::process)) {
            self.screens.iter().for_each(|screen| screen.window.raise());
        }
        // Without the cover, get back above things like the taskbar as fast as is reasonable.
        if remote && !cover.is_some_and(Cover::alive) { 60 } else { USUAL }
    }
}

const CORRECT: &str = "correct PIN";
const SIMULATED: &str = "test: shutdown simulated";
/// Set when Vigil is opened again while it's locked.
pub(crate) const OPENED_AGAIN: &str = "Vigil-show-prompt";
/// There while a lock that has been unlocked is still closing.
pub(crate) const LEAVING: &str = "Vigil-leaving";

/// Opens pictures that say when there's something new to draw.
fn opener(home: &Home, changed: &Arc<AtomicBool>, wake: &Arc<Event>) -> impl Fn(PathBuf, &'static str) -> Picture + use<> {
    let (home, changed, wake) = (home.clone(), changed.clone(), wake.clone());
    move |file, what| {
        let (changed, wake) = (changed.clone(), wake.clone());
        Picture::open(
            &home,
            file,
            what,
            Arc::new(move || {
                changed.store(true, Relaxed);
                wake.set();
            }),
        )
    }
}

/// What was typed, gone from memory when it has been looked at.
struct Attempt(String);

impl Attempt {
    /// Also which of the two it was, and what it was compared with if that has changed since the lock started.
    fn check(&self, home: &Home, config: &VigilConfig) -> (PinCheck, bool, Option<VigilConfig>) {
        // It may have been changed over RustDesk: the saved one counts.
        let saved = Some(home.load()).filter(|saved| saved.credential == config.credential && saved.pin_readable(home));
        let current = saved.as_ref().unwrap_or(config);
        let first = current.check_pin(home, &self.0);
        let second =
            first == PinCheck::Wrong && current.second_pin.as_ref().is_some_and(|other| other.check(home, &self.0) == PinCheck::Correct);
        (if second { PinCheck::Correct } else { first }, second, saved)
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        crate::crypto::wipe(unsafe { self.0.as_bytes_mut() });
    }
}

/// The second PIN was used: someone the owner trusts, or the owner with someone standing over them. Quietly.
fn tell_second(alerts: &Alerts, home: &Home, look: Option<&VigilConfig>, secret: &str) {
    let what = format!("Second {secret} used");
    alerts.send(&what, "Your PC was unlocked with it.", true).wait(Duration::from_secs(30));
    let Some(config) = look.filter(|_| alerts.on()) else { return };
    if let Ok(photo) = camera::test_photo(home, config) {
        alerts.send_file(&format!("{what}: photo"), "This is who.", &photo, true).wait(Duration::from_secs(60));
        recordings::discard(home, &[photo]);
    }
}

#[cfg(test)]
mod tests;
