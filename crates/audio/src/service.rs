//! The one thread that owns Windows' audio objects, and the cheap snapshots everyone else reads.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::backend::{CoreAudio, Events, Meter};
use crate::devices::{Defaults, Device, DeviceState, Devices, Direction, Reading, Role, same_id};
use crate::error::{Error, Result};
use crate::meters::Meters;
use crate::names::{self, Hardware};
use crate::routing::{AppPolicies, AppPolicy, PastRoute, RouteId, RouteOutcome, Router, Rules, World, output_of};
use crate::sessions::{self, AppOutput, Session, SessionChange, SessionKey, Sessions, Tracker};
use crate::time::Time;
use crate::worker::{Changed, Next, Pending, Queue, Reply, lock, reply};

const MOST_WAITING: usize = 128;
const METER_PERIOD: Duration = Duration::from_millis(60);
const SESSION_PERIOD: Duration = Duration::from_millis(150);
/// Meters and app sessions are read only this long after someone last asked for them.
const METER_INTEREST: Duration = Duration::from_secs(1);
const SESSION_INTEREST: Duration = Duration::from_secs(2);
/// Plugging something in makes Windows report many changes at once; they are read together.
const SETTLE: Duration = Duration::from_millis(40);
/// How often to look again when Windows can't report changes, or can't be read at all.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// Another program can change where an app plays; there is no notification for that.
const OUTPUT_AGE: Duration = Duration::from_secs(5);
/// How far a volume read back may be from the one asked for.
const VOLUME_TOLERANCE: f32 = 0.002;

/// What a device becomes the default for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultFor {
    /// Apps, media and calls, as picking it in the Windows volume flyout does.
    Everything,
    Calls,
}

impl DefaultFor {
    fn roles(self) -> &'static [Role] {
        match self {
            Self::Everything => &Role::ALL,
            Self::Calls => &[Role::Communications],
        }
    }
}

enum Command {
    Refresh,
    SetDefault(String, DefaultFor, Reply<()>),
    Volume(String, f32, Reply<()>),
    Muted(String, bool, Reply<()>),
    SessionVolume(SessionKey, f32, Reply<()>),
    SessionMuted(SessionKey, bool, Reply<()>),
    Route(Box<Session>, Option<String>, Reply<RouteOutcome>),
    Undo(RouteId, Box<Session>, Reply<RouteOutcome>),
    History(Reply<Vec<PastRoute>>),
}

struct Shared {
    queue: Arc<Queue<Command>>,
    devices: Mutex<Arc<Devices>>,
    sessions: Mutex<Arc<Sessions>>,
    interest: Mutex<Interest>,
    changed: Changed,
}

#[derive(Default)]
struct Interest {
    meters: Vec<Watched>,
    sessions: Option<Instant>,
}

struct Watched {
    id: String,
    asked: Instant,
    peak: Option<f32>,
}

/// Windows' audio devices and apps. Nothing here waits for Windows: reads return the latest snapshot, and changes
/// return a [`Pending`] answer. `changed` is called from the audio thread when a snapshot changed or an answer is
/// ready (levels alone don't count); it must not drop the service.
pub struct AudioService {
    shared: Arc<Shared>,
    rules: Rules,
    thread: Option<JoinHandle<()>>,
}

/// Opens Windows' audio devices.
pub type MakeAudio = Box<dyn FnMut() -> Result<Box<dyn CoreAudio>> + Send>;
/// Opens Windows' per-app outputs.
pub type MakePolicies = Box<dyn FnMut() -> Result<Box<dyn AppPolicies>> + Send>;

impl AudioService {
    /// Starts reading Windows' audio. `routing_folder` holds the saved app outputs and the records to undo them
    /// (`Audio\AppRouting` in the profile folder). Nothing is changed in Windows until asked.
    pub fn new(routing_folder: &Path, changed: Changed) -> Self {
        let audio = Box::new(|| crate::windows_audio::open().map(|audio| Box::new(audio) as Box<dyn CoreAudio>));
        let policies = Box::new(|| crate::windows_policy::open().map(|policies| Box::new(policies) as Box<dyn AppPolicies>));
        Self::with_backends(audio, policies, routing_folder, changed)
    }

    /// The same with other implementations of Windows, for tests. Both are made and used on the audio thread.
    pub fn with_backends(audio: MakeAudio, policies: MakePolicies, routing_folder: &Path, changed: Changed) -> Self {
        let shared = Arc::new(Shared {
            queue: Arc::new(Queue::new(MOST_WAITING)),
            devices: Mutex::default(),
            sessions: Mutex::default(),
            interest: Mutex::default(),
            changed,
        });
        let router = Router::new(routing_folder);
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new().name("Soltex audio".into()).spawn(move || Worker::new(audio, policies, router, shared).run())
        };
        Self { shared, rules: Rules::new(routing_folder), thread: thread.ok() }
    }

    /// Every device, as of the last change.
    pub fn devices(&self) -> Arc<Devices> {
        lock(&self.shared.devices).clone()
    }

    /// Reads all devices again, for a "Refresh" button. Changes are noticed without it.
    pub fn refresh(&self) {
        let _ = self.shared.queue.push(Command::Refresh);
    }

    /// Makes a connected device the Windows default. Its direction follows from the device.
    pub fn set_default(&self, id: &str, which: DefaultFor) -> Pending<()> {
        self.ask(|reply| Command::SetDefault(id.to_owned(), which, reply))
    }

    /// Sets a device's volume, from 0 to 1. While a slider is dragged, only the latest value is carried out.
    pub fn set_volume(&self, id: &str, volume: f32) -> Pending<()> {
        match check_volume(volume) {
            Ok(()) => self.ask(|reply| Command::Volume(id.to_owned(), volume, reply)),
            Err(error) => Pending::ready(Err(error)),
        }
    }

    pub fn set_muted(&self, id: &str, muted: bool) -> Pending<()> {
        self.ask(|reply| Command::Muted(id.to_owned(), muted, reply))
    }

    /// The device's current level from 0 to 1, `None` until it is measured or when it can't be. Asking keeps the meter
    /// running for a second, so call this on every frame that shows it. Opens no recording: a microphone only shows a
    /// level while some app uses it.
    pub fn peak(&self, id: &str) -> Option<f32> {
        let mut interest = lock(&self.shared.interest);
        if let Some(watched) = interest.meters.iter_mut().find(|watched| same_id(&watched.id, id)) {
            watched.asked = Instant::now();
            return watched.peak;
        }
        interest.meters.push(Watched { id: id.to_owned(), asked: Instant::now(), peak: None });
        drop(interest);
        self.shared.queue.nudge();
        None
    }

    /// The apps with sound open. They are read only while someone asks: call this on every frame that shows them, or at
    /// least once a second. The first answers are empty with [`Reading::Starting`].
    pub fn sessions(&self) -> Arc<Sessions> {
        let first = lock(&self.shared.interest).sessions.replace(Instant::now()).is_none();
        if first {
            self.shared.queue.nudge();
        }
        lock(&self.shared.sessions).clone()
    }

    /// Sets one app's volume, from 0 to 1. The latest value wins while a slider is dragged.
    pub fn set_session_volume(&self, key: &SessionKey, volume: f32) -> Pending<()> {
        match check_volume(volume) {
            Ok(()) => self.ask(|reply| Command::SessionVolume(key.clone(), volume, reply)),
            Err(error) => Pending::ready(Err(error)),
        }
    }

    pub fn set_session_muted(&self, key: &SessionKey, muted: bool) -> Pending<()> {
        self.ask(|reply| Command::SessionMuted(key.clone(), muted, reply))
    }

    /// Sends an app to one device, or back to the Windows default. The choice stays until it is changed or undone.
    pub fn route(&self, app: &Session, device_id: Option<&str>) -> Pending<RouteOutcome> {
        self.ask(|reply| Command::Route(Box::new(app.clone()), device_id.map(str::to_owned), reply))
    }

    /// Puts back what an app had before a change, unless it was changed again since. The app must be running.
    pub fn undo_route(&self, id: &RouteId, app: &Session) -> Pending<RouteOutcome> {
        self.ask(|reply| Command::Undo(id.clone(), Box::new(app.clone()), reply))
    }

    /// Past changes, newest first.
    pub fn route_history(&self) -> Pending<Vec<PastRoute>> {
        self.ask(Command::History)
    }

    /// The remembered app outputs, to show, import and export. These read files: call from a worker thread.
    pub fn saved_outputs(&self) -> &Rules {
        &self.rules
    }

    fn ask<T: Send + 'static>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Pending<T> {
        let (reply, pending) = reply();
        match self.shared.queue.push_over(command(reply), Command::replaces) {
            Ok(None) => {}
            // The newer value took over; whoever asked for the older one gets no error for it.
            Ok(Some(Command::Volume(_, _, reply) | Command::SessionVolume(_, _, reply))) => reply.send(Ok(())),
            Ok(Some(_)) => {}
            Err(_) => return Pending::ready(Err(Error::new("Audio command queue is busy. Try again after the pending change."))),
        }
        pending
    }
}

impl Drop for AudioService {
    fn drop(&mut self) {
        self.shared.queue.close(false);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Command {
    /// A newer volume for the same slider makes the one still waiting pointless.
    fn replaces(waiting: &Self, new: &Self) -> bool {
        match (waiting, new) {
            (Self::Volume(a, ..), Self::Volume(b, ..)) => same_id(a, b),
            (Self::SessionVolume(a, ..), Self::SessionVolume(b, ..)) => a == b,
            _ => false,
        }
    }
}

fn check_volume(volume: f32) -> Result<()> {
    if (0.0..=1.0).contains(&volume) { Ok(()) } else { Err(Error::new("Volume must be a finite scalar between 0 and 1.")) }
}

struct Worker {
    make_audio: MakeAudio,
    make_policies: MakePolicies,
    // Declared before the audio objects, so sessions and meters are let go first.
    meters: Meters,
    tracker: Tracker,
    policies: Option<Box<dyn AppPolicies>>,
    audio: Option<Box<dyn CoreAudio>>,
    problem: Option<Error>,
    listening: bool,
    events: Arc<Events>,
    router: Option<Router>,
    shared: Arc<Shared>,
    devices: Arc<Devices>,
    outputs: HashMap<SessionKey, (Instant, AppOutput)>,
    /// When to read all devices again, if there is a reason to.
    devices_due: Option<Instant>,
    meters_due: Option<Instant>,
    sessions_due: Option<Instant>,
}

impl Worker {
    fn new(make_audio: MakeAudio, make_policies: MakePolicies, router: Router, shared: Arc<Shared>) -> Self {
        Self {
            make_audio,
            make_policies,
            meters: Meters::default(),
            tracker: Tracker::default(),
            policies: None,
            audio: None,
            problem: None,
            listening: false,
            events: Arc::new(Events::new(shared.queue.clone())),
            router: Some(router),
            shared,
            devices: Arc::default(),
            outputs: HashMap::new(),
            devices_due: Some(Instant::now()),
            meters_due: None,
            sessions_due: None,
        }
    }

    fn run(mut self) {
        loop {
            let now = Instant::now();
            self.note_changes(now);
            self.catch_up(now);
            let due = [self.devices_due, self.meters_due, self.sessions_due].into_iter().flatten().min();
            match self.shared.queue.next(due.map(|due| due.saturating_duration_since(Instant::now()))) {
                Next::Command(command) => {
                    self.note_changes(Instant::now());
                    self.carry_out(command);
                    (self.shared.changed)();
                }
                Next::Nudged | Next::TimedOut => {}
                Next::Closed => return,
            }
        }
    }

    fn note_changes(&mut self, now: Instant) {
        let changes = self.events.take();
        for id in &changes.reconnected {
            self.meters.close(id);
        }
        if changes.devices {
            let soon = now + SETTLE;
            self.devices_due = Some(self.devices_due.map_or(soon, |due| due.min(soon)));
        }
        if !changes.levels.is_empty() {
            self.read_levels(&changes.levels);
        }
    }

    /// Does the reading that is due, and works out when the next one is.
    fn catch_up(&mut self, now: Instant) {
        if self.devices_due.is_some_and(|due| due <= now) {
            self.read_devices();
        }
        let (metered, sessions) = {
            let mut interest = lock(&self.shared.interest);
            interest.meters.retain(|watched| now.duration_since(watched.asked) < METER_INTEREST);
            interest.sessions = interest.sessions.filter(|asked| now.duration_since(*asked) < SESSION_INTEREST);
            (interest.meters.iter().map(|watched| watched.id.clone()).collect::<Vec<_>>(), interest.sessions.is_some())
        };
        if metered.is_empty() {
            self.meters_due = None;
        } else if self.meters_due.is_none_or(|due| due <= now) {
            self.read_meters(&metered);
            self.meters_due = Some(now + METER_PERIOD);
        }
        if !sessions {
            if self.sessions_due.take().is_some() {
                self.tracker.clear();
                self.outputs.clear();
                // Next time starts empty instead of with old apps.
                *lock(&self.shared.sessions) = Arc::default();
            }
        } else if self.sessions_due.is_none_or(|due| due <= now) {
            self.read_sessions(now);
            self.sessions_due = Some(now + SESSION_PERIOD);
        }
        let tracked: Vec<String> =
            if sessions { self.devices.active(Direction::Output).map(|device| device.id.clone()).collect() } else { Vec::new() };
        self.meters.keep(|id| metered.iter().chain(&tracked).any(|wanted| same_id(wanted, id)));
    }

    fn open(&mut self) -> Result<()> {
        if self.audio.is_none() {
            let mut audio = (self.make_audio)()?;
            self.listening = audio.listen(&self.events).is_ok();
            self.audio = Some(audio);
        }
        Ok(())
    }

    fn read_devices(&mut self) {
        let devices = match self.open() {
            Ok(()) => self.list_devices(),
            Err(error) => {
                let problems = vec![error.message().to_owned()];
                self.problem = Some(error);
                Devices { reading: Reading::Unavailable, problems, ..Devices::default() }
            }
        };
        self.devices_due = (!self.listening || devices.reading == Reading::Unavailable).then(|| Instant::now() + LOOK_AGAIN);
        let known: Vec<&str> = devices.list.iter().filter(|device| device.is_active()).map(|device| device.id.as_str()).collect();
        if let Some(audio) = &mut self.audio {
            audio.watch_levels(&known);
        }
        for device in devices.list.iter().filter(|device| !device.is_active()) {
            self.meters.close(&device.id);
        }
        self.tracker.look_again();
        self.publish(devices);
    }

    fn list_devices(&mut self) -> Devices {
        let Some(audio) = &mut self.audio else { return Devices::default() };
        let mut devices = Devices::default();
        let mut unreadable = 0;
        let mut any_list_read = false;
        if !self.listening {
            unreadable += 1;
            devices.problems.push("Endpoint notifications are unavailable; use Refresh to reconcile devices.".to_owned());
        }
        for direction in Direction::ALL {
            let mut defaults = Defaults::default();
            for role in Role::ALL {
                defaults.set(role, audio.default_device(direction, role).unwrap_or_default());
            }
            let kind = if direction == Direction::Output { "playback" } else { "recording" };
            match audio.devices(direction) {
                Ok(found) => {
                    any_list_read = true;
                    if found.unreadable > 0 {
                        unreadable += found.unreadable;
                        devices.problems.push(format!("Windows couldn't read {} {kind} device(s).", found.unreadable));
                    }
                    if found.cut_short {
                        unreadable += 1;
                        devices.problems.push(format!("There are too many {kind} devices; the rest are not shown."));
                    }
                    for device in found.devices {
                        let name = names::clean(&device.name, 200).unwrap_or_else(|| "Unavailable".to_owned());
                        let hardware = Hardware { bus: device.bus.as_deref(), form: device.form };
                        let mut device = Device::new(device.id, &name, direction, device.state, hardware);
                        device.is_default = defaults.main().is_some_and(|id| same_id(id, &device.id));
                        device.is_default_for_calls = defaults.get(Role::Communications).is_some_and(|id| same_id(id, &device.id));
                        read_level(&mut **audio, &mut device);
                        devices.list.push(device);
                    }
                }
                Err(error) => {
                    unreadable += 1;
                    devices.problems.push(format!("Windows couldn't list the {kind} devices. {error}"));
                }
            }
            match direction {
                Direction::Output => devices.output_defaults = defaults,
                Direction::Input => devices.input_defaults = defaults,
            }
        }
        devices.reading = Reading::of(any_list_read, devices.list.len(), unreadable);
        devices
    }

    fn read_levels(&mut self, ids: &HashSet<String>) {
        let Some(audio) = &mut self.audio else { return };
        let mut devices = Devices::clone(&self.devices);
        for device in devices.list.iter_mut().filter(|device| ids.iter().any(|id| same_id(id, &device.id))) {
            read_level(&mut **audio, device);
        }
        self.publish(devices);
    }

    fn publish(&mut self, devices: Devices) {
        if *self.devices != devices {
            self.devices = Arc::new(devices);
            *lock(&self.shared.devices) = self.devices.clone();
            (self.shared.changed)();
        }
    }

    fn read_meters(&mut self, ids: &[String]) {
        let mut peaks = Vec::with_capacity(ids.len());
        for id in ids {
            let active = self.devices.find(id).is_some_and(Device::is_active);
            peaks.push(if active { self.peak(id) } else { None });
        }
        let mut interest = lock(&self.shared.interest);
        for (id, peak) in ids.iter().zip(peaks) {
            if let Some(watched) = interest.meters.iter_mut().find(|watched| watched.id == *id) {
                watched.peak = peak;
            }
        }
    }

    fn peak(&mut self, id: &str) -> Option<f32> {
        let audio = self.audio.as_deref_mut()?;
        self.meters.peak(id, Instant::now(), |id| open_meter(audio, id))
    }

    fn read_sessions(&mut self, now: Instant) {
        let Self { audio, meters, tracker, policies, make_policies, outputs, devices, .. } = self;
        let sessions = match audio.as_deref_mut() {
            Some(audio) => tracker.read(
                audio,
                devices,
                now,
                |audio, id| meters.peak(id, now, |id| open_meter(audio, id)),
                |key, path| {
                    if let Some((read, output)) = outputs.get(key)
                        && now.duration_since(*read) < OUTPUT_AGE
                    {
                        return output.clone();
                    }
                    let output = open_policy(policies, make_policies, key.process_id, key.started.unwrap_or_default(), path);
                    let output = output.map_or(AppOutput::Unknown, |policy| output_of(&*policy));
                    outputs.insert(key.clone(), (now, output.clone()));
                    output
                },
            ),
            None => Sessions { reading: devices.reading, devices: Vec::new(), problems: devices.problems.clone() },
        };
        outputs.retain(|_, (read, _)| now.duration_since(*read) < OUTPUT_AGE * 2);
        let mut shown = lock(&self.shared.sessions);
        let same = shown.same_apart_from_levels(&sessions);
        *shown = Arc::new(sessions);
        drop(shown);
        if !same {
            (self.shared.changed)();
        }
    }

    fn carry_out(&mut self, command: Command) {
        match command {
            Command::Refresh => self.read_devices(),
            Command::SetDefault(id, which, reply) => {
                let result = self.set_default(&id, which);
                self.read_devices();
                reply.send(result);
            }
            Command::Volume(id, volume, reply) => {
                let result = self.set_level(
                    &id,
                    "volume",
                    |audio| audio.set_volume(&id, volume),
                    |device| device.volume.is_some_and(|actual| (actual - volume).abs() <= VOLUME_TOLERANCE),
                );
                reply.send(result);
            }
            Command::Muted(id, muted, reply) => {
                let result = self.set_level(&id, "mute", |audio| audio.set_muted(&id, muted), |device| device.muted == Some(muted));
                reply.send(result);
            }
            Command::SessionVolume(key, volume, reply) => {
                let result = self.change_session(&key, SessionChange::Volume(volume));
                reply.send(result);
            }
            Command::SessionMuted(key, muted, reply) => {
                let result = self.change_session(&key, SessionChange::Muted(muted));
                reply.send(result);
            }
            Command::Route(app, target, reply) => {
                let outcome = self.with_router(|router, world| router.route(world, &app, target.as_deref()));
                reply.send(outcome);
            }
            Command::Undo(id, app, reply) => {
                let outcome = self.with_router(|router, world| router.undo(world, &id, &app));
                reply.send(outcome);
            }
            Command::History(reply) => {
                let outcome = self.with_router(|router, _| router.history());
                reply.send(outcome);
            }
        }
    }

    fn audio(&mut self) -> Result<&mut (dyn CoreAudio + 'static)> {
        match &mut self.audio {
            Some(audio) => Ok(&mut **audio),
            None => Err(self.problem.clone().unwrap_or_else(|| Error::new("Windows audio is unavailable."))),
        }
    }

    fn set_default(&mut self, id: &str, which: DefaultFor) -> Result<()> {
        // The list is kept up to date by notifications, so a click doesn't have to wait for a new one.
        if !self.listening || !self.devices.find(id).is_some_and(Device::is_active) {
            self.read_devices();
        }
        let direction = match self.devices.find(id) {
            Some(device) if device.is_active() => device.direction,
            _ => return Err(Error::new("That device isn't connected right now.")),
        };
        let audio = self.audio()?;
        let is = |current: &Option<String>, id: &str| current.as_deref().is_some_and(|current| same_id(current, id));
        let mut switched: Vec<(Role, Option<String>)> = Vec::new();
        for role in which.roles() {
            let before = audio.default_device(direction, *role)?;
            if is(&before, id) {
                continue;
            }
            if let Err(error) = audio.set_default_device(id, *role) {
                // Half a switch would leave calls and media on different devices.
                for (role, before) in switched {
                    if let Some(before) = before
                        && is(&audio.default_device(direction, role).unwrap_or_default(), id)
                    {
                        let _ = audio.set_default_device(&before, role);
                    }
                }
                return Err(error);
            }
            switched.push((*role, before));
        }
        for role in which.roles() {
            if !is(&audio.default_device(direction, *role)?, id) {
                return Err(Error::new("Windows accepted the change but still reports another default."));
            }
        }
        Ok(())
    }

    fn set_level(
        &mut self,
        id: &str,
        what: &str,
        set: impl FnOnce(&mut dyn CoreAudio) -> Result<()>,
        confirmed: impl FnOnce(&Device) -> bool,
    ) -> Result<()> {
        if id.trim().is_empty() {
            return Err(Error::new("Select an endpoint by its Windows identity."));
        }
        self.audio()?;
        let state = self.devices.find(id).map(|device| device.state);
        match state {
            None => return Err(Error::new("The selected endpoint is no longer present. Its saved preference can be retained.")),
            Some(DeviceState::Active) => {}
            Some(_) => return Err(Error::new("The selected device is not active.")),
        }
        if self.devices.find(id).is_some_and(|device| device.volume.is_none()) {
            return Err(Error::new(format!("This device has no {what} control in Windows.")));
        }
        set(self.audio()?)?;
        self.read_levels(&HashSet::from([id.to_owned()]));
        if self.devices.find(id).is_some_and(confirmed) {
            Ok(())
        } else {
            Err(Error::new(
                "Windows accepted the command but readback did not confirm the requested value. Another controller may have changed it.",
            ))
        }
    }

    fn change_session(&mut self, key: &SessionKey, change: SessionChange) -> Result<()> {
        let known = lock(&self.shared.sessions).clone();
        let devices = self.devices.clone();
        let result = sessions::change(self.audio()?, &devices, &known, key, change);
        if result.is_err() {
            self.tracker.look_again();
        }
        self.sessions_due = self.sessions_due.map(|_| Instant::now());
        result
    }

    fn with_router<T>(&mut self, work: impl FnOnce(&Router, &mut dyn World) -> T) -> Result<T> {
        self.audio()?;
        let Some(router) = self.router.take() else { return Err(Error::new("Audio is closing, so nothing was changed.")) };
        let result = work(&router, self);
        self.router = Some(router);
        self.outputs.clear();
        self.sessions_due = self.sessions_due.map(|_| Instant::now());
        Ok(result)
    }
}

impl World for Worker {
    fn devices(&mut self) -> Arc<Devices> {
        self.read_devices();
        self.devices.clone()
    }

    fn sessions(&mut self) -> Arc<Sessions> {
        self.tracker.look_again();
        self.read_sessions(Instant::now());
        lock(&self.shared.sessions).clone()
    }

    fn open(&mut self, process_id: u32, started: Time, executable_path: &str) -> Result<Box<dyn AppPolicy>> {
        open_policy(&mut self.policies, &mut self.make_policies, process_id, started, executable_path)
    }
}

fn open_policy(
    policies: &mut Option<Box<dyn AppPolicies>>,
    make: &mut MakePolicies,
    process_id: u32,
    started: Time,
    executable_path: &str,
) -> Result<Box<dyn AppPolicy>> {
    if policies.is_none() {
        *policies = Some(make()?);
    }
    match policies {
        Some(policies) => policies.open(process_id, started, executable_path),
        None => Err(Error::new("Windows' app outputs are unavailable.")),
    }
}

fn open_meter(audio: &mut dyn CoreAudio, id: &str) -> Result<Box<dyn Meter>> {
    audio.open_meter(id)
}

fn read_level(audio: &mut dyn CoreAudio, device: &mut Device) {
    let level = if device.is_active() { audio.level(&device.id).ok().filter(|level| level.volume.is_finite()) } else { None };
    device.volume = level.map(|level| level.volume.clamp(0.0, 1.0));
    device.muted = level.map(|level| level.muted);
}

#[cfg(test)]
pub(crate) mod tests;
