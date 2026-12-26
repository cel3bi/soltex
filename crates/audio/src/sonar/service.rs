//! The thread that talks to Sonar, and the cheap snapshot everyone else reads.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::automatic::Automatic;
use super::client::{Client, SonarPc, SonarRoute};
use super::discovery::InstalledSonar;
use super::protocol::{ChannelId, ChatMix, SonarSession, SonarSnapshot};
use super::settings::{AutomaticOutput, Settings, SonarPreferences, contains};
use super::view::SonarApp;
use crate::devices::same_id;
use crate::error::{Error, Result};
use crate::worker::{Changed, Next, Pending, Queue, Reply, lock, reply};

const MOST_WAITING: usize = 64;
const POLL: Duration = pace(2000);
/// The app list is a lot of work for Sonar, so it is read less often: at least this long after the last time, ten times
/// as long as Sonar needed for it, and much later after it failed.
const APPS_POLL: Duration = pace(4000);
const APPS_AGAIN: Duration = pace(30_000);
/// How often to look for Sonar while it isn't there.
const LOOK_AGAIN: Duration = pace(5000);
/// Sonar is asked only this long after someone last looked.
const INTEREST: Duration = Duration::from_secs(2);
/// Devices often come and go in steps; the priority list waits for the last one.
const SETTLE: Duration = pace(350);
const BETWEEN_SWITCHES: Duration = pace(2000);
/// A connection not used for this long is tried before a change is sent through it.
const FRESH: Duration = Duration::from_secs(3);

/// Tests run the same steps faster.
const fn pace(milliseconds: u64) -> Duration {
    Duration::from_millis(if cfg!(test) { milliseconds / 50 } else { milliseconds })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SonarState {
    /// No answer yet.
    #[default]
    Connecting,
    NotInstalled,
    /// GG or its Sonar engine isn't running, or doesn't answer.
    NotRunning,
    /// GG runs, but Sonar is switched off in it.
    Off,
    Connected,
}

impl SonarState {
    pub fn text(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting…",
            Self::NotInstalled => "Not installed",
            Self::NotRunning => "Not running",
            Self::Off => "Sonar is off",
            Self::Connected => "Connected",
        }
    }

    /// A heading and what to do, for a page that can't show the channels.
    pub fn notice(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::NotRunning => {
                Some(("Sonar isn't running", "Open SteelSeries GG and turn on Sonar, then choose Try again. Your Sonar settings are kept."))
            }
            Self::Off => Some(("Sonar is off", "Turn on Sonar in SteelSeries GG to use its channels here, then choose Try again.")),
            Self::Connecting | Self::NotInstalled | Self::Connected => None,
        }
    }
}

/// Everything about Sonar at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sonar {
    pub state: SonarState,
    /// What Sonar said last; `None` while it doesn't answer.
    pub now: Option<SonarSnapshot>,
    /// `None` until someone watches, or when Sonar doesn't say.
    pub chat_mix: Option<ChatMix>,
    /// `None` until [`SonarService::watch_apps`] got its first answer.
    pub apps: Option<Vec<SonarApp>>,
    /// Why there are no apps, although Sonar runs.
    pub apps_problem: Option<Error>,
    /// Why Sonar can't be reached, for a tooltip.
    pub problem: Option<Error>,
    pub preferences: SonarPreferences,
    pub automatic: AutomaticOutput,
    /// What automatic switching is doing, in one line.
    pub automatic_status: String,
}

impl Sonar {
    /// Whether a device can be chosen for a channel now.
    pub fn can_choose_device(&self, channel: ChannelId) -> bool {
        self.now.as_ref().is_some_and(|now| now.can_choose_device(channel))
    }
}

enum Command {
    Refresh,
    Volume(ChannelId, f32, Reply<()>),
    Muted(ChannelId, bool, Reply<()>),
    Output(ChannelId, String, bool, Reply<()>),
    App(Box<SonarApp>, ChannelId, Reply<SonarRoute>),
    ChatMix(f32, Reply<()>),
    Preferences(Box<SonarPreferences>, Reply<()>),
    Automatic(Box<AutomaticOutput>, Reply<()>),
}

struct Shared {
    queue: Queue<Command>,
    shown: Mutex<Arc<Sonar>>,
    asked: Mutex<Asked>,
    stop: Arc<AtomicBool>,
    changed: Changed,
}

/// When someone last looked.
#[derive(Default)]
struct Asked {
    channels: Option<Instant>,
    apps: Option<Instant>,
}

impl Asked {
    /// Notes that someone looks. `true` when nobody did just before.
    fn note(asked: &mut Option<Instant>) -> bool {
        let now = Instant::now();
        asked.replace(now).is_none_or(|before| now.duration_since(before) >= INTEREST)
    }
}

/// Sonar's channels and settings. Reads return the latest snapshot at once; changes return a [`Pending`] answer that
/// only succeeds once Sonar reports the change back. `changed` is called from Sonar's thread after either; it must not
/// drop the service.
pub struct SonarService {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl SonarService {
    /// `folder` holds Sonar's saved preferences (`Audio\Channels` in the profile folder). Unless automatic switching is
    /// on, Sonar isn't asked anything until [`Self::watch`] or a change.
    pub fn new(folder: &Path, changed: Changed) -> Self {
        Self::with_backend(Box::new(InstalledSonar::new()), folder, changed)
    }

    /// The same with another Sonar, for tests.
    pub fn with_backend(pc: Box<dyn SonarPc>, folder: &Path, changed: Changed) -> Self {
        let (settings, preferences, automatic) = Settings::load(folder);
        let mut automatic = Automatic::new(automatic);
        if let Some(problem) = settings.automatic_file.problem() {
            automatic.status = problem.message().to_owned();
        }
        let shown = Sonar {
            state: if pc.is_installed() { SonarState::Connecting } else { SonarState::NotInstalled },
            preferences,
            automatic: automatic.settings.clone(),
            automatic_status: automatic.status.clone(),
            ..Sonar::default()
        };
        let shared = Arc::new(Shared {
            queue: Queue::new(MOST_WAITING),
            shown: Mutex::new(Arc::new(shown.clone())),
            asked: Mutex::default(),
            stop: Arc::default(),
            changed,
        });
        let worker = Worker {
            pc,
            client: None,
            answered: None,
            settings,
            automatic,
            shown,
            sessions: None,
            poll_due: None,
            apps_due: None,
            switch_due: None,
            shared: shared.clone(),
        };
        let thread = std::thread::Builder::new().name("Soltex Sonar".into()).spawn(move || worker.run());
        Self { shared, thread: thread.ok() }
    }

    /// What is known, without asking Sonar anything.
    pub fn snapshot(&self) -> Arc<Sonar> {
        lock(&self.shared.shown).clone()
    }

    /// The same, and keeps it up to date for the next two seconds. Call it on every frame that shows Sonar, or at least
    /// once a second.
    pub fn watch(&self) -> Arc<Sonar> {
        if Asked::note(&mut lock(&self.shared.asked).channels) {
            self.shared.queue.nudge();
        }
        self.snapshot()
    }

    /// [`Self::watch`] with the list of apps. Only for a page that shows them: that list is a lot of work for Sonar.
    pub fn watch_apps(&self) -> Arc<Sonar> {
        if Asked::note(&mut lock(&self.shared.asked).apps) {
            self.shared.queue.nudge();
        }
        self.watch()
    }

    /// Asks Sonar again at once, for a "Try again" button or after Windows' devices changed.
    pub fn refresh(&self) {
        let _ = self.shared.queue.push_over(Command::Refresh, |a, b| matches!((a, b), (Command::Refresh, Command::Refresh)));
    }

    /// Sets a channel's volume, from 0 to 1. While a slider is dragged, only the latest value is sent.
    pub fn set_volume(&self, channel: ChannelId, volume: f32) -> Pending<()> {
        if !(0.0..=1.0).contains(&volume) {
            return Pending::ready(Err(Error::new("Enter a volume between 0 and 100.")));
        }
        self.ask(|reply| Command::Volume(channel, volume, reply))
    }

    pub fn set_muted(&self, channel: ChannelId, muted: bool) -> Pending<()> {
        self.ask(|reply| Command::Muted(channel, muted, reply))
    }

    /// Plays a channel on another real device; for [`ChannelId::Mic`], listens to that microphone. While outputs are
    /// linked, any playback channel (or Master) moves all four. This also becomes the choice automatic switching keeps to.
    pub fn set_device(&self, channel: ChannelId, device_id: &str) -> Pending<()> {
        let linked = channel == ChannelId::Master || (channel != ChannelId::Mic && self.snapshot().preferences.linked);
        self.ask(|reply| Command::Output(channel, device_id.to_owned(), linked, reply))
    }

    /// Plays all four playback channels on one device, linked or not.
    pub fn set_linked_output(&self, device_id: &str) -> Pending<()> {
        self.ask(|reply| Command::Output(ChannelId::Game, device_id.to_owned(), true, reply))
    }

    /// Switches to favorite 0 or 1, for the global shortcuts. Does nothing when none is saved.
    pub fn use_favorite(&self, index: usize) -> Pending<()> {
        match self.snapshot().preferences.favorites.get(index).cloned().flatten() {
            Some(id) => self.set_linked_output(&id),
            None => Pending::ready(Ok(())),
        }
    }

    /// Sends an app from [`Sonar::apps`] to a channel.
    pub fn route_app(&self, app: &SonarApp, channel: ChannelId) -> Pending<SonarRoute> {
        self.ask(|reply| Command::App(Box::new(app.clone()), channel, reply))
    }

    /// Sets the balance from −1 (all game) to 1 (all chat).
    pub fn set_chat_mix(&self, balance: f32) -> Pending<()> {
        if !(-1.0..=1.0).contains(&balance) {
            return Pending::ready(Err(Error::new("Choose a balance between Game and Chat.")));
        }
        self.ask(|reply| Command::ChatMix(balance, reply))
    }

    /// Saves the preferences; they apply once saved.
    pub fn save_preferences(&self, preferences: SonarPreferences) -> Pending<()> {
        self.ask(|reply| Command::Preferences(Box::new(preferences), reply))
    }

    /// Saves automatic switching as edited, and starts or stops it. Refused with a reason when it can't work.
    pub fn save_automatic(&self, automatic: AutomaticOutput) -> Pending<()> {
        self.ask(|reply| Command::Automatic(Box::new(automatic), reply))
    }

    fn ask<T: Send + 'static>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Pending<T> {
        let (reply, pending) = reply();
        match self.shared.queue.push_over(command(reply), Command::replaces) {
            // The newer value took over; whoever asked for the older one gets no error for it.
            Ok(Some(Command::Volume(_, _, reply) | Command::ChatMix(_, reply))) => reply.send(Ok(())),
            Ok(_) => {}
            Err(_) => return Pending::ready(Err(Error::new("Audio command queue is busy. Try again after the pending change."))),
        }
        pending
    }
}

impl Drop for SonarService {
    fn drop(&mut self) {
        // Sonar can take seconds to answer, so waiting changes are dropped instead of finished.
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.queue.close(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Command {
    /// A newer value for the same slider makes the one still waiting pointless.
    fn replaces(waiting: &Self, new: &Self) -> bool {
        match (waiting, new) {
            (Self::Volume(a, ..), Self::Volume(b, ..)) => a == b,
            (Self::ChatMix(..), Self::ChatMix(..)) => true,
            _ => false,
        }
    }
}

struct Worker {
    pc: Box<dyn SonarPc>,
    client: Option<Client>,
    /// When Sonar last answered.
    answered: Option<Instant>,
    settings: Settings,
    automatic: Automatic,
    shown: Sonar,
    /// The apps as Sonar listed them last.
    sessions: Option<Vec<SonarSession>>,
    poll_due: Option<Instant>,
    apps_due: Option<Instant>,
    /// When to act on the priority list.
    switch_due: Option<Instant>,
    shared: Arc<Shared>,
}

impl Worker {
    fn run(mut self) {
        loop {
            let now = Instant::now();
            let (watched, apps_watched) = {
                let mut asked = lock(&self.shared.asked);
                let fresh = |asked: &Instant| now.duration_since(*asked) < INTEREST;
                asked.channels = asked.channels.filter(fresh);
                asked.apps = asked.apps.filter(fresh);
                (asked.channels.is_some(), asked.apps.is_some())
            };
            if !watched && !self.automatic.settings.enabled {
                self.poll_due = None;
                self.switch_due = None;
            } else if self.poll_due.is_none_or(|due| due <= now) {
                self.poll(watched);
            }
            if !apps_watched || self.client.is_none() {
                self.apps_due = None;
            } else if self.apps_due.is_none_or(|due| due <= now) {
                // What is known already first: this can take a while.
                self.publish();
                self.read_apps();
            }
            if self.switch_due.is_some_and(|due| due <= Instant::now()) {
                self.switch_due = None;
                self.switch();
            }
            self.publish();
            let due = [self.poll_due, self.apps_due, self.switch_due].into_iter().flatten().min();
            match self.shared.queue.next(due.map(|due| due.saturating_duration_since(Instant::now()))) {
                Next::Command(command) => {
                    self.carry_out(command, watched);
                    self.publish();
                    (self.shared.changed)();
                }
                Next::Nudged => self.poll_due = None,
                Next::TimedOut => {}
                Next::Closed => return,
            }
        }
    }

    fn publish(&mut self) {
        self.shown.automatic.clone_from(&self.automatic.settings);
        self.shown.automatic_status.clone_from(&self.automatic.status);
        let mut shown = lock(&self.shared.shown);
        if **shown != self.shown {
            *shown = Arc::new(self.shown.clone());
            drop(shown);
            (self.shared.changed)();
        }
    }

    fn poll(&mut self, watched: bool) {
        let read = match &mut self.client {
            Some(client) => client.snapshot(),
            None => Err(Error::new("Sonar didn't answer.")),
        };
        // Sonar may have restarted on another port.
        let read = read.or_else(|_| self.connect());
        match read {
            Ok(snapshot) => {
                self.apply(snapshot);
                if watched {
                    // Not worth an error: the rest of the page works without it.
                    self.shown.chat_mix = self.client.as_mut().and_then(|client| client.chat_mix().ok());
                }
                self.poll_due = Some(Instant::now() + POLL);
            }
            Err(error) => {
                self.lost(error);
                self.poll_due = Some(Instant::now() + LOOK_AGAIN);
            }
        }
    }

    fn read_apps(&mut self) {
        let Some(client) = &mut self.client else { return };
        let start = Instant::now();
        let read = client.sessions();
        let pause = if read.is_ok() { APPS_POLL.max(start.elapsed() * 10) } else { APPS_AGAIN };
        self.apps_due = Some(Instant::now() + pause);
        self.shown.apps_problem = read.as_ref().err().cloned();
        self.take_apps(read.ok());
    }

    fn take_apps(&mut self, sessions: Option<Vec<SonarSession>>) {
        self.sessions = sessions;
        self.shown.apps = self.sessions.as_ref().zip(self.shown.now.as_ref()).map(|(sessions, now)| now.apps(sessions));
    }

    fn connect(&mut self) -> Result<SonarSnapshot> {
        self.client = None;
        if !self.pc.is_installed() {
            return Err(Error::new("SteelSeries Sonar isn't installed."));
        }
        let (client, snapshot) = Client::connect(&mut *self.pc, &self.shared.stop)?;
        self.client = Some(client);
        Ok(snapshot)
    }

    fn lost(&mut self, error: Error) {
        self.client = None;
        self.switch_due = None;
        self.shown.state = if self.pc.is_installed() { SonarState::NotRunning } else { SonarState::NotInstalled };
        self.shown.now = None;
        self.shown.chat_mix = None;
        self.shown.apps_problem = None;
        self.take_apps(None);
        self.shown.problem = Some(error);
    }

    /// Takes over what Sonar reported, and lets the priority list react to it.
    fn apply(&mut self, snapshot: SonarSnapshot) {
        self.answered = Some(Instant::now());
        let linked = self.shown.preferences.linked;
        if self.automatic.observe(&snapshot, linked) {
            self.keep_automatic();
        }
        match self.automatic.decide(&snapshot, linked) {
            Some(_) if self.switch_due.is_none() => self.switch_due = Some(Instant::now() + SETTLE),
            Some(_) => {}
            None => self.switch_due = None,
        }
        self.shown.state = if snapshot.is_ready() { SonarState::Connected } else { SonarState::Off };
        self.shown.now = Some(snapshot);
        self.shown.problem = None;
        let sessions = self.sessions.take();
        self.take_apps(sessions);
    }

    /// Saves what automatic switching learned. When that fails it can't be trusted to remember choices, so it stops.
    fn keep_automatic(&mut self) {
        if self.settings.automatic_file.problem().is_some() {
            return;
        }
        if let Err(error) = self.settings.save_automatic(&self.automatic.settings) {
            self.automatic.stop(format!("Automatic selection disabled because device preferences could not be saved: {error}"));
        }
    }

    fn switch(&mut self) {
        if let Err(error) = self.try_switch() {
            let why = format!("Automatic output change was not confirmed: {error}");
            if self.automatic.expected.is_some() {
                self.automatic.stop(why);
                self.keep_automatic();
            } else {
                self.automatic.status = why;
            }
            self.poll_due = None;
        }
    }

    fn try_switch(&mut self) -> Result<()> {
        if let Some(last) = self.automatic.last_switch
            && last.elapsed() < BETWEEN_SWITCHES
        {
            self.switch_due = Some(last + BETWEEN_SWITCHES);
            return Ok(());
        }
        let Some(client) = &mut self.client else { return Ok(()) };
        if client.own_fallback()? {
            self.automatic.stop("Automatic selection stopped: Sonar's native fallback is enabled.".to_owned());
            self.keep_automatic();
            return Ok(());
        }
        // Someone may have chosen something in the meantime.
        let latest = client.snapshot()?;
        self.apply(latest.clone());
        self.switch_due = None;
        let Some((id, reason)) = self.automatic.decide(&latest, self.shown.preferences.linked) else { return Ok(()) };
        self.automatic.expected = Some(id.clone());
        self.automatic.last_switch = Some(Instant::now());
        let Some(client) = &mut self.client else { return Ok(()) };
        let after = client.set_output(ChannelId::Game, &id, true)?;
        self.apply(after);
        self.automatic.confirmed(reason);
        Ok(())
    }

    /// Runs a change over a connection that is known to work.
    fn with_client<T>(&mut self, change: impl FnOnce(&mut Client) -> Result<T>) -> Result<T> {
        if self.answered.is_none_or(|answered| answered.elapsed() > FRESH) || self.client.is_none() {
            let read = match &mut self.client {
                Some(client) => client.snapshot(),
                None => Err(Error::new("Sonar didn't answer.")),
            };
            match read.or_else(|_| self.connect()) {
                Ok(snapshot) => self.apply(snapshot),
                Err(error) => {
                    self.lost(error.clone());
                    return Err(error);
                }
            }
        }
        let client = self.client.as_mut().ok_or_else(|| Error::new("Sonar didn't answer."))?;
        let result = change(client);
        if result.is_err() {
            // Show what is true now, whatever went wrong.
            self.poll_due = None;
        }
        result
    }

    /// The snapshot first, so whoever gets the answer finds the change in it.
    fn answer<T>(&mut self, reply: Reply<T>, result: Result<T>) {
        self.publish();
        reply.send(result);
    }

    fn carry_out(&mut self, command: Command, watched: bool) {
        match command {
            Command::Refresh => {
                if self.shown.state != SonarState::Connected {
                    self.client = None;
                }
                self.poll_due = None;
                self.apps_due = None;
                if watched || self.automatic.settings.enabled {
                    self.poll(watched);
                }
            }
            Command::Volume(channel, volume, reply) => {
                let result = self.with_client(|client| client.set_volume(channel, volume));
                let result = result.map(|after| self.apply(after));
                self.answer(reply, result);
            }
            Command::Muted(channel, muted, reply) => {
                let result = self.with_client(|client| client.set_muted(channel, muted));
                let result = result.map(|after| self.apply(after));
                self.answer(reply, result);
            }
            Command::Output(channel, id, linked, reply) => {
                self.switch_due = None;
                let result = self.with_client(|client| client.set_output(channel, &id, linked));
                let result = result.map(|after| {
                    self.automatic.chosen(channel, &id, linked);
                    self.keep_automatic();
                    self.apply(after);
                });
                self.answer(reply, result);
            }
            Command::App(app, channel, reply) => {
                let result = self.with_client(|client| client.route_app(app.process_id, app.direction, &app.session_ids, channel));
                let result = result.map(|(outcome, after)| {
                    self.take_apps(Some(after));
                    outcome
                });
                self.answer(reply, result);
            }
            Command::ChatMix(balance, reply) => {
                let result = self.with_client(|client| client.set_chat_mix(balance));
                let result = result.map(|chat_mix| self.shown.chat_mix = Some(chat_mix));
                self.answer(reply, result);
            }
            Command::Preferences(preferences, reply) => {
                let result = self.settings.save_preferences(&preferences);
                if result.is_ok() {
                    self.shown.preferences = *preferences;
                    self.poll_due = None;
                }
                self.answer(reply, result.map_err(|error| Error::new(format!("Settings were not saved: {error}"))));
            }
            Command::Automatic(automatic, reply) => {
                let result = self.set_automatic(*automatic);
                self.answer(reply, result);
            }
        }
    }

    fn set_automatic(&mut self, mut next: AutomaticOutput) -> Result<()> {
        next.merge_learned(&self.automatic.settings);
        if next.enabled {
            if !self.shown.preferences.linked {
                return Err(Error::new("Turn on Link playback outputs first. Separate channel choices stay saved."));
            }
            if next.priority.iter().all(|id| contains(&next.excluded, id)) {
                return Err(Error::new("Choose at least one device with Use enabled and Exclude disabled."));
            }
            let fallback =
                self.with_client(Client::own_fallback).map_err(|_| Error::new("Connect to Sonar before enabling automatic selection."))?;
            if fallback {
                return Err(Error::new("Sonar's own device fallback is on. Turn it off in SteelSeries GG first so the two don't compete."));
            }
            let current = self.with_client(Client::snapshot)?;
            let Some(output) = current.linked_output() else {
                return Err(Error::new("The playback channels use different outputs. Choose one playback device for all of them first."));
            };
            if next.last_seen.as_deref().is_none_or(|seen| !same_id(seen, output)) {
                next.last_seen = Some(output.to_owned());
            }
        }
        self.settings.save_automatic(&next).map_err(|error| Error::new(format!("Device policy was not saved: {error}")))?;
        self.automatic.settings = next;
        self.automatic.reset_status();
        self.poll_due = None;
        Ok(())
    }
}
