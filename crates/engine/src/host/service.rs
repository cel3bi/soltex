//! What the app's pages use: the last known state at once, and changes made in the background.

use super::client::{Action, Engine, HostClient, HostProgram};
use super::models::{AudioProfile, ChannelProfile, HostSnapshot};
use super::view::{AudioView, Connection, Notice};
use crate::error::{Error, ErrorKind, Result};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Called on another thread whenever [`AudioService::view`] has something new.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// How often levels and states are read while someone looks at them.
const WATCH_INTERVAL: Duration = Duration::from_millis(250);
/// A slider that is dragged sends at most one change in this time.
const EDIT_INTERVAL: Duration = Duration::from_millis(80);
/// After a failure, so that a broken installation doesn't start one process after another.
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
const PROBLEM_TIME: Duration = Duration::from_secs(8);
const NOTICE_TIME: Duration = Duration::from_secs(3);

const NOT_CONFIRMED: &str = "Audio change was not confirmed: ";
const SAVED: &str = "Changes applied and saved.";
const NOT_MOVED: &str = "Windows switched, but Soltex's channels did not move: ";

struct Edit {
    change: Box<dyn Fn(&mut AudioProfile) + Send>,
    /// What to say once the engine has it.
    done: &'static str,
    /// What to say before the reason when it doesn't get it.
    failed: &'static str,
}

struct State {
    view: Arc<AudioView>,
    /// The settings the engine confirmed last.
    confirmed: Option<AudioProfile>,
    /// The settings on their way to it.
    sending: Option<AudioProfile>,
    /// A start or stop is on its way.
    switching: bool,
    /// Changes the engine hasn't been sent yet.
    edits: Vec<Edit>,
    actions: VecDeque<Action>,
    watchers: usize,
    notice_ends: Option<Instant>,
    closing: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    changed: Changed,
}

/// The audio engine as the app sees it. The engine's process starts with the first call that needs it, always with audio
/// stopped, and ends with this. Nothing here waits for it; results show up in [`view`](Self::view).
///
/// Dropping this fades out and ends the engine, after sending the last changes. That takes a moment, and up to half a
/// minute if the engine hangs: do it where nobody is kept waiting.
pub struct AudioService {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl AudioService {
    /// `folder` holds the audio profile.
    pub fn new(folder: PathBuf, program: HostProgram, changed: Changed) -> Self {
        Self::with(Box::new(HostClient::new(program, folder)), changed)
    }

    pub(super) fn with(engine: Box<dyn Engine>, changed: Changed) -> Self {
        let view =
            AudioView { connection: Connection::Waiting, host: None, profile: AudioProfile::default(), is_switching: false, notice: None };
        let state = State {
            view: Arc::new(view),
            confirmed: None,
            sending: None,
            switching: false,
            edits: Vec::new(),
            actions: VecDeque::new(),
            watchers: 0,
            notice_ends: None,
            closing: false,
        };
        let shared = Arc::new(Shared { state: Mutex::new(state), wake: Condvar::new(), changed });
        let work = Worker { shared: shared.clone(), engine, next_read: Instant::now(), next_edit: Instant::now(), unsure: false };
        // Without its thread nothing would ever happen; a PC that can't start one is beyond help here.
        let worker = std::thread::Builder::new().name("Soltex audio control".to_owned()).spawn(|| work.run()).ok();
        Self { shared, worker }
    }

    /// The state to draw. Cheap.
    pub fn view(&self) -> Arc<AudioView> {
        self.shared.lock().view.clone()
    }

    /// Keeps levels and states current for as long as the result is kept. Starts the engine's process.
    pub fn watch(&self) -> Watch {
        self.shared.lock().watchers += 1;
        self.shared.wake.notify_one();
        Watch(self.shared.clone())
    }

    /// Reads the state once, for example to see devices without watching.
    pub fn refresh(&self) {
        self.act(Action::Read);
    }

    /// Opens the devices of every channel that is on.
    pub fn start(&self) {
        self.act(Action::Start);
    }

    /// Stops the channels, the stream mix and a microphone test.
    pub fn stop(&self) {
        self.act(Action::Stop);
    }

    pub fn start_stream_mix(&self) {
        self.act(Action::StartStream);
    }

    /// Measures a microphone without recording or playing it, or ends the test. Results are in the view's
    /// `microphone_test`.
    pub fn test_microphone(&self, endpoint: Option<String>) {
        self.act(endpoint.map_or(Action::StopTest, Action::StartTest));
    }

    /// Changes the settings: saved at once, and heard at once while audio is on. Good for every step of a slider, and for
    /// trying a sound in an editor; to cancel, change it back to what it was.
    ///
    /// `change` runs again on newer settings if others change meanwhile, so it should only touch what it is about.
    /// Settings outside their limits are refused here; anything else that goes wrong shows up as the view's notice, and
    /// the settings go back to what the engine has.
    pub fn edit(&self, change: impl Fn(&mut AudioProfile) + Send + 'static) -> Result<()> {
        self.queue(Edit { change: Box::new(change), done: SAVED, failed: NOT_CONFIRMED })
    }

    /// Plays every playback channel that is on through this output. The microphone stays where it is.
    pub fn switch_output(&self, endpoint: &str) -> Result<()> {
        let view = self.view();
        let available = view.host.as_ref().and_then(|host| host.endpoint(endpoint));
        if !available.is_some_and(|endpoint| !endpoint.is_capture && endpoint.is_active) {
            return Err(Error::invalid("That output isn't available right now."));
        }
        if !view.profile.channels.iter().any(plays) {
            return Err(Error::invalid("Turn on at least one playback channel first."));
        }
        self.move_channels(&view, endpoint, NOT_CONFIRMED)
    }

    /// Moves the channels along after the person chose another Windows output, so that everything plays where they chose.
    /// Does nothing when no channel is set up. What goes wrong later shows up as the view's notice.
    pub fn follow_output(&self, endpoint: &str) -> Result<()> {
        let view = self.view();
        let is_set_up =
            view.host.is_some() && view.profile.channels.iter().any(|channel| plays(channel) && channel.render_endpoint_id.is_some());
        if !is_set_up {
            return Ok(());
        }
        let moved = self.move_channels(&view, endpoint, NOT_MOVED);
        moved.map_err(|error| Error::new(error.kind(), format!("{NOT_MOVED}{error}")))
    }

    fn move_channels(&self, view: &AudioView, endpoint: &str, failed: &'static str) -> Result<()> {
        let excludes = |channel: &ChannelProfile| channel.excluded_output_ids.iter().any(|excluded| excluded == endpoint);
        if view.profile.channels.iter().any(|channel| plays(channel) && excludes(channel)) {
            return Err(Error::invalid("This output is excluded by a channel that is on. Change that channel's device order first."));
        }
        let endpoint = endpoint.to_owned();
        let change = move |profile: &mut AudioProfile| {
            for channel in profile.channels.iter_mut().filter(|channel| plays(channel)) {
                channel.render_endpoint_id = Some(endpoint.clone());
                channel.manual_pin = true;
            }
        };
        self.queue(Edit { change: Box::new(change), done: "Output switched.", failed })
    }

    fn queue(&self, edit: Edit) -> Result<()> {
        let mut state = self.shared.lock();
        let mut profile = state.view.profile.clone();
        (edit.change)(&mut profile);
        profile.validate()?;
        state.edits.push(edit);
        self.shared.publish(state, |_| ());
        self.shared.wake.notify_one();
        Ok(())
    }

    fn act(&self, action: Action) {
        let mut state = self.shared.lock();
        // Pressing twice shouldn't do it twice.
        if state.actions.back() != Some(&action) {
            state.actions.push_back(action);
        }
        self.shared.publish(state, |_| ());
        self.shared.wake.notify_one();
    }
}

fn plays(channel: &ChannelProfile) -> bool {
    channel.enabled && channel.bus.is_playback()
}

impl Drop for AudioService {
    fn drop(&mut self) {
        self.shared.lock().closing = true;
        self.shared.wake.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Keeps the state current while it exists. See [`AudioService::watch`].
pub struct Watch(Arc<Shared>);

impl Drop for Watch {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.watchers = state.watchers.saturating_sub(1);
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the view, brings the rest of it up to date and tells the app if anything is different.
    fn publish(&self, mut state: MutexGuard<'_, State>, change: impl FnOnce(&mut AudioView)) {
        let mut view = AudioView::clone(&state.view);
        change(&mut view);
        view.is_switching = state.switching || state.actions.iter().any(switches);
        if state.confirmed.is_some() {
            view.profile = state.expected();
        }
        let differs = view != *state.view;
        if differs {
            state.view = Arc::new(view);
        }
        drop(state);
        if differs {
            (self.changed)();
        }
    }
}

impl State {
    /// A notice for the view, and when it goes.
    fn notice(&mut self, text: String, is_problem: bool) -> Option<Notice> {
        self.notice_ends = Some(Instant::now() + if is_problem { PROBLEM_TIME } else { NOTICE_TIME });
        Some(Notice { text, is_problem })
    }

    /// The settings as they will be once every change has arrived.
    fn expected(&self) -> AudioProfile {
        let mut profile = self.sending.as_ref().or(self.confirmed.as_ref()).cloned().unwrap_or_default();
        for edit in &self.edits {
            let mut edited = profile.clone();
            (edit.change)(&mut edited);
            // What was fine for the settings then may not fit these.
            if edited.validate().is_ok() {
                profile = edited;
            }
        }
        profile
    }
}

/// Whether it turns sound on or off.
fn switches(action: &Action) -> bool {
    matches!(action, Action::Start | Action::Stop | Action::StartStream)
}

enum Job {
    Read,
    Act(Action),
    Edit,
    Close,
}

struct Worker {
    shared: Arc<Shared>,
    engine: Box<dyn Engine>,
    next_read: Instant,
    next_edit: Instant,
    /// A change got no answer, so it isn't known whether it had its effect.
    unsure: bool,
}

impl Worker {
    fn run(mut self) {
        loop {
            match self.next() {
                Job::Read | Job::Act(Action::Read) => self.read(),
                Job::Act(action) => self.act(action),
                Job::Edit => self.edit(),
                Job::Close => {
                    if !self.shared.lock().edits.is_empty() {
                        self.edit();
                    }
                    // The app is going away: there is nobody left to tell about a problem.
                    let _ = self.engine.close();
                    return;
                }
            }
        }
    }

    /// Waits for something to do.
    fn next(&mut self) -> Job {
        let mut state = self.shared.lock();
        loop {
            let now = Instant::now();
            if state.closing {
                return Job::Close;
            }
            let waiting = !state.edits.is_empty() || !state.actions.is_empty();
            if self.unsure || (waiting && state.confirmed.is_none()) {
                if state.actions.front() == Some(&Action::Read) {
                    state.actions.pop_front();
                }
                return Job::Read;
            }
            // Changes made before a start or stop come before it.
            if !state.edits.is_empty() && (now >= self.next_edit || !state.actions.is_empty()) {
                return Job::Edit;
            }
            if let Some(action) = state.actions.pop_front() {
                state.switching = switches(&action);
                return Job::Act(action);
            }
            let read = (state.watchers > 0).then_some(self.next_read);
            if read.is_some_and(|read| now >= read) {
                return Job::Read;
            }
            if state.notice_ends.is_some_and(|end| now >= end) {
                state.notice_ends = None;
                self.shared.publish(state, |view| view.notice = None);
                state = self.shared.lock();
                continue;
            }
            let edit = (!state.edits.is_empty()).then_some(self.next_edit);
            state = match [read, edit, state.notice_ends].into_iter().flatten().min() {
                Some(until) => {
                    let wait = self.shared.wake.wait_timeout(state, until.saturating_duration_since(now));
                    wait.unwrap_or_else(PoisonError::into_inner).0
                }
                None => self.shared.wake.wait(state).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    fn read(&mut self) {
        self.unsure = false;
        let error = match self.engine.request(Action::Read) {
            Ok(host) => return self.confirm(host, None),
            Err(error) => error,
        };
        self.next_read = Instant::now() + RETRY_INTERVAL;
        let mut state = self.shared.lock();
        // Changes meant for an engine that isn't there shouldn't surprise anyone later.
        let moving = if state.edits.drain(..).any(|edit| edit.failed == NOT_MOVED) { NOT_MOVED } else { "" };
        state.actions.clear();
        let (connection, what) = match state.view.host {
            None => (Connection::Lost, "Audio isn't available"),
            Some(_) if is_lost(&error) => (Connection::Lost, "Audio connection lost"),
            Some(_) => (state.view.connection, "Audio isn't available"),
        };
        let notice = state.notice(format!("{moving}{what}: {error}"), true);
        self.shared.publish(state, |view| {
            (view.connection, view.notice) = (connection, notice);
            if let (Connection::Lost, Some(host)) = (connection, &mut view.host) {
                let (profile, endpoints) = (std::mem::take(&mut host.profile), std::mem::take(&mut host.endpoints));
                *host = HostSnapshot { profile, endpoints, ..HostSnapshot::default() };
            }
        });
    }

    fn act(&mut self, action: Action) {
        let streaming = self.shared.lock().view.host.as_ref().is_some_and(|host| host.stream_mix.is_some());
        let (done, failed) = match action {
            Action::Start => (Some("Audio is starting."), NOT_CONFIRMED),
            Action::Stop if streaming => (Some("Stream mix is off."), NOT_CONFIRMED),
            Action::Stop => (Some("Audio stopped. Your channel settings are kept."), NOT_CONFIRMED),
            Action::StartStream => (Some("Stream mix is on."), "Stream mix failed: "),
            _ => (None, ""),
        };
        self.change(action, done, failed);
    }

    fn edit(&mut self) {
        let mut state = self.shared.lock();
        let profile = state.expected();
        let (done, failed) = state.edits.last().map_or((None, NOT_CONFIRMED), |edit| (Some(edit.done), edit.failed));
        state.edits.clear();
        state.sending = Some(profile.clone());
        drop(state);
        self.change(Action::Apply(Box::new(profile)), done, failed);
        self.next_edit = Instant::now() + EDIT_INTERVAL;
    }

    fn change(&mut self, action: Action, done: Option<&str>, failed: &str) {
        match self.engine.request(action) {
            Ok(host) => self.confirm(host, done),
            Err(error) => {
                self.unsure = is_lost(&error);
                let mut state = self.shared.lock();
                (state.sending, state.switching) = (None, false);
                let notice = state.notice(format!("{failed}{error}"), true);
                self.shared.publish(state, |view| view.notice = notice);
            }
        }
    }

    /// Takes over what the engine says.
    fn confirm(&mut self, host: HostSnapshot, done: Option<&str>) {
        self.next_read = Instant::now() + WATCH_INTERVAL;
        let mut state = self.shared.lock();
        (state.sending, state.switching) = (None, false);
        state.confirmed = Some(host.profile.clone());
        let notice = done.and_then(|done| state.notice(done.to_owned(), false));
        self.shared.publish(state, |view| {
            let is_back = view.connection == Connection::Lost;
            view.connection = Connection::Connected;
            view.host = Some(host);
            // Once it is back, its loss is no news, but a change that got lost with it is.
            if notice.is_some() || (is_back && view.notice.as_ref().is_some_and(|notice| !notice.text.starts_with(NOT_MOVED))) {
                view.notice = notice;
            }
        });
    }
}

fn is_lost(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::Connection | ErrorKind::Timeout)
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
