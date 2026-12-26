//! Apps that have sound open, each with its own volume.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::backend::{CoreAudio, Process, SessionHandle, SessionIdentity, SessionState};
use crate::devices::{Devices, Direction, Reading, same_id};
use crate::error::{Error, Result};
use crate::time::Time;

const MOST_DEVICES: usize = 64;
const MOST_SESSIONS: usize = 256;
/// New and closed sessions are looked for this often; levels are read every time.
const DISCOVERY: Duration = Duration::from_secs(1);

/// Names one app's session. The start time keeps a reused process id from being taken for the same app.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionKey {
    pub device_id: String,
    pub instance_id: String,
    pub process_id: u32,
    pub started: Option<Time>,
}

/// Where Windows is told to play an app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AppOutput {
    /// Windows wouldn't say, or it can't be set for this session.
    #[default]
    Unknown,
    WindowsDefault,
    /// The device id. The device may be away.
    Device(String),
    /// Different devices for different kinds of sound, set by another program.
    Mixed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub key: SessionKey,
    pub name: String,
    pub executable_path: Option<String>,
    /// Where the app's icon is: its own choice when it made one, otherwise its program file.
    pub icon_path: Option<String>,
    pub state: SessionState,
    pub volume: Option<f32>,
    pub muted: bool,
    /// `None` when Windows can't measure it.
    pub peak: Option<f32>,
    pub is_system_sounds: bool,
    /// Volume and mute may be changed: one running process that is known for sure.
    pub can_control: bool,
    pub output: AppOutput,
}

impl Session {
    /// The app can be sent to another output.
    pub fn can_route(&self) -> bool {
        self.can_control && !self.is_system_sounds && self.key.started.is_some() && self.executable_path.is_some()
    }
}

/// The apps on one playback device.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionDevice {
    pub id: String,
    /// The name Windows shows.
    pub name: String,
    pub is_virtual: bool,
    pub peak: Option<f32>,
    pub sessions: Vec<Session>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sessions {
    pub reading: Reading,
    pub devices: Vec<SessionDevice>,
    pub problems: Vec<String>,
}

impl Sessions {
    pub fn all(&self) -> impl Iterator<Item = &Session> {
        self.devices.iter().flat_map(|device| &device.sessions)
    }

    pub fn find(&self, key: &SessionKey) -> Option<&Session> {
        self.all().find(|session| session.key == *key)
    }

    /// The same without the levels, which change all the time.
    pub(crate) fn same_apart_from_levels(&self, other: &Self) -> bool {
        let quiet = |sessions: &Self| {
            let mut sessions = sessions.clone();
            for device in &mut sessions.devices {
                device.peak = None;
                device.sessions.iter_mut().for_each(|session| session.peak = None);
            }
            sessions
        };
        quiet(self) == quiet(other)
    }

    /// The session of the same running app now: the very one when it is still there, otherwise another of its sessions
    /// (an app opens a new one when it moves to another device).
    pub fn resolve(&self, original: &Session) -> Result<&Session> {
        if self.reading != Reading::Current {
            return Err(Error::new("Application sessions could not be fully refreshed."));
        }
        let path = |session: &Session| session.executable_path.as_deref().map(str::to_lowercase);
        let same_app = |session: &&Session| {
            session.key.process_id == original.key.process_id
                && session.key.started == original.key.started
                && path(session) == path(original)
                && session.state != SessionState::Expired
                && session.can_route()
        };
        self.find(&original.key).filter(same_app).or_else(|| self.all().find(same_app)).ok_or_else(|| {
            Error::new("This application's original process is no longer available. Select its current session from the mixer.")
        })
    }
}

/// Keeps the sessions of every connected playback device open while someone looks at them.
#[derive(Default)]
pub(crate) struct Tracker {
    devices: Vec<TrackedDevice>,
    problems: Vec<String>,
    discovered: Option<Instant>,
    processes: HashMap<u32, Option<Process>>,
}

struct TrackedDevice {
    id: String,
    name: String,
    is_virtual: bool,
    sessions: Vec<Tracked>,
}

struct Tracked {
    handle: Box<dyn SessionHandle>,
    identity: SessionIdentity,
    process: Option<Process>,
    name: String,
    icon_path: Option<String>,
}

impl Tracker {
    /// Lets go of every session, so nothing is held while nobody looks.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The next read looks for new and closed sessions again.
    pub fn look_again(&mut self) {
        self.discovered = None;
    }

    /// Reads every session. `peak` measures a whole device; `output` tells where an app is sent.
    pub fn read(
        &mut self,
        audio: &mut dyn CoreAudio,
        devices: &Devices,
        now: Instant,
        mut peak: impl FnMut(&mut dyn CoreAudio, &str) -> Option<f32>,
        mut output: impl FnMut(&SessionKey, &str) -> AppOutput,
    ) -> Sessions {
        if self.discovered.is_none_or(|at| now.duration_since(at) >= DISCOVERY) {
            self.discover(audio, devices);
            self.discovered = Some(now);
        }
        let mut problems = self.problems.clone();
        let list: Vec<SessionDevice> = self
            .devices
            .iter_mut()
            .map(|device| {
                let mut sessions = Vec::with_capacity(device.sessions.len());
                device.sessions.retain(|tracked| match tracked.read(&device.id) {
                    Ok(mut session) => {
                        if session.can_route()
                            && let Some(path) = &session.executable_path
                        {
                            session.output = output(&session.key, path);
                        }
                        sessions.push(session);
                        true
                    }
                    Err(error) => {
                        problems.push(format!("Session on {}: {error}", device.name));
                        false
                    }
                });
                SessionDevice {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    is_virtual: device.is_virtual,
                    peak: peak(&mut *audio, &device.id),
                    sessions,
                }
            })
            .collect();
        let reading = match devices.reading {
            Reading::Starting | Reading::Unavailable => devices.reading,
            Reading::Current | Reading::Partial => Reading::of(true, list.len(), problems.len()),
        };
        if reading == Reading::Unavailable && problems.is_empty() {
            problems.clone_from(&devices.problems);
        }
        Sessions { reading, devices: list, problems }
    }

    fn discover(&mut self, audio: &mut dyn CoreAudio, devices: &Devices) {
        self.devices.clear();
        self.problems.clear();
        let mut left = MOST_SESSIONS;
        let mut seen = HashMap::new();
        let active: Vec<_> = devices.active(Direction::Output).collect();
        if active.len() > MOST_DEVICES {
            self.problems.push(format!("Endpoint limit {MOST_DEVICES} reached; inventory is partial."));
        }
        for device in active.into_iter().take(MOST_DEVICES) {
            let (handles, more) = match audio.sessions(&device.id, left) {
                Ok(found) => found,
                Err(error) => {
                    self.problems.push(format!("{}: {error}", device.full_name));
                    continue;
                }
            };
            if more {
                self.problems.push(format!("Session limit {MOST_SESSIONS} reached; inventory is partial."));
            }
            left -= handles.len().min(left);
            let mut sessions = Vec::with_capacity(handles.len());
            for handle in handles {
                match handle.identity() {
                    Ok(identity) => {
                        let process =
                            seen.entry(identity.process_id).or_insert_with(|| self.processes.remove(&identity.process_id).flatten());
                        // Who a process is only changes when its id is reused, which its start time shows.
                        let fresh = audio.process(identity.process_id);
                        if process.as_ref().map(|p| p.started) != fresh.as_ref().map(|p| p.started) || process.is_none() {
                            process.clone_from(&fresh);
                        }
                        sessions.push(Tracked::new(handle, identity, process.clone()));
                    }
                    Err(error) => self.problems.push(format!("Session on {}: {error}", device.full_name)),
                }
            }
            self.devices.push(TrackedDevice {
                id: device.id.clone(),
                name: device.full_name.clone(),
                is_virtual: device.is_virtual(),
                sessions,
            });
        }
        self.processes = seen;
    }
}

impl Tracked {
    fn new(handle: Box<dyn SessionHandle>, identity: SessionIdentity, process: Option<Process>) -> Self {
        // Windows and some apps give a reference into a library ("@%SystemRoot%\…,-202") instead of a name.
        let given = handle.display_name().and_then(|name| crate::names::clean(&name, 80)).filter(|name| !name.starts_with('@'));
        let program = process.as_ref().and_then(|process| {
            let file = || {
                let path = std::path::Path::new(process.path.as_deref()?);
                Some(path.file_stem()?.to_string_lossy().into_owned())
            };
            process.description.as_deref().and_then(|text| crate::names::clean(text, 80)).or_else(file)
        });
        let name = if identity.is_system_sounds {
            "System sounds".to_owned()
        } else {
            given.or(program).unwrap_or_else(|| format!("Process {}", identity.process_id))
        };
        let own_icon = handle.icon_path().map(|path| path.trim().trim_start_matches('@').to_owned()).filter(|path| !path.is_empty());
        let icon_path = own_icon.or_else(|| process.as_ref()?.path.clone());
        Self { handle, identity, process, name, icon_path }
    }

    fn read(&self, device_id: &str) -> Result<Session> {
        let level = self.handle.level()?;
        let identity = &self.identity;
        let started = self.process.as_ref().map(|process| Time(process.started));
        let scalar = |value: f32| value.is_finite().then(|| value.clamp(0.0, 1.0));
        Ok(Session {
            key: SessionKey {
                device_id: device_id.to_owned(),
                instance_id: identity.instance_id.clone(),
                process_id: identity.process_id,
                started,
            },
            name: self.name.clone(),
            executable_path: self.process.as_ref().and_then(|process| process.path.clone()),
            icon_path: self.icon_path.clone(),
            state: level.state,
            volume: scalar(level.volume),
            muted: level.muted,
            peak: level.peak.and_then(scalar),
            is_system_sounds: identity.is_system_sounds,
            can_control: !identity.is_system_sounds
                && identity.single_process
                && identity.process_id > 0
                && started.is_some()
                && level.state != SessionState::Expired,
            output: AppOutput::Unknown,
        })
    }
}

pub(crate) enum SessionChange {
    Volume(f32),
    Muted(bool),
}

/// Why this session must not be changed, if so.
fn refusal(wanted: &SessionKey, actual: &Session) -> Option<&'static str> {
    if actual.is_system_sounds || actual.key.process_id == 0 {
        Some("System and multi-process sessions are read-only.")
    } else if !actual.can_control || actual.key.started.is_none() || wanted.started.is_none() {
        Some("The process identity cannot be verified; refresh the session.")
    } else if actual.state == SessionState::Expired || *wanted != actual.key {
        Some("The session or process changed; refresh before controlling it.")
    } else {
        None
    }
}

/// Changes one app's volume or mute, on a session found anew and checked right before the change.
pub(crate) fn change(
    audio: &mut dyn CoreAudio,
    devices: &Devices,
    known: &Sessions,
    key: &SessionKey,
    change: SessionChange,
) -> Result<()> {
    if known.find(key).is_none() || key.process_id == 0 || key.started.is_none() {
        return Err(Error::new("A verified session key from a current snapshot is required."));
    }
    if !devices.find(&key.device_id).is_some_and(|device| device.is_active()) {
        return Err(Error::new("The endpoint is no longer active."));
    }
    let (handles, more) = audio.sessions(&key.device_id, MOST_SESSIONS)?;
    if more {
        return Err(Error::new("Too many sessions to safely resolve the target."));
    }
    let mut target = None;
    for handle in handles {
        if let Ok(identity) = handle.identity()
            && identity.instance_id == key.instance_id
        {
            let process = audio.process(identity.process_id);
            target = Some(Tracked::new(handle, identity, process));
            break;
        }
    }
    let target = target.ok_or_else(|| Error::new("The session no longer exists on this endpoint."))?;
    let before = target.read(&key.device_id)?;
    if let Some(reason) = refusal(key, &before) {
        return Err(Error::new(reason));
    }
    // A second look catches a process that ended, or whose id was reused, right before the change.
    if audio.process(key.process_id).map(|process| Time(process.started)) != key.started {
        return Err(Error::new("The process exited or its PID was reused."));
    }
    match change {
        SessionChange::Volume(volume) => target.handle.set_volume(volume)?,
        SessionChange::Muted(muted) => target.handle.set_muted(muted)?,
    }
    let after = target.read(&key.device_id)?;
    let confirmed = match change {
        SessionChange::Volume(volume) => after.volume.is_some_and(|actual| (actual - volume).abs() <= 0.0001),
        SessionChange::Muted(muted) => after.muted == muted,
    };
    if confirmed { Ok(()) } else { Err(Error::new("Windows accepted the request but readback differs; refresh before retrying.")) }
}

/// Sessions of one running app on the given device only: its sound really arrives there.
pub(crate) fn plays_only_on(sessions: &Sessions, app: &SessionKey, device_id: &str) -> bool {
    let mut active = sessions
        .all()
        .filter(|session| {
            session.state == SessionState::Active && session.key.process_id == app.process_id && session.key.started == app.started
        })
        .peekable();
    sessions.reading == Reading::Current && active.peek().is_some() && active.all(|session| same_id(&session.key.device_id, device_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(device: &str, instance: &str, process: u32) -> Session {
        Session {
            key: SessionKey { device_id: device.into(), instance_id: instance.into(), process_id: process, started: Some(Time(5)) },
            name: "Player".into(),
            executable_path: Some(r"D:\Applications\player.exe".into()),
            icon_path: None,
            state: SessionState::Active,
            volume: Some(1.0),
            muted: false,
            peak: Some(0.1),
            is_system_sounds: false,
            can_control: true,
            output: AppOutput::Unknown,
        }
    }

    fn snapshot(sessions: Vec<Session>) -> Sessions {
        let device = SessionDevice { id: "a".into(), name: "A".into(), is_virtual: false, peak: None, sessions };
        Sessions { reading: Reading::Current, devices: vec![device], problems: Vec::new() }
    }

    #[test]
    fn only_a_known_running_single_process_can_be_changed() {
        let actual = session("a", "one", 7);
        assert_eq!(refusal(&actual.key, &actual), None);
        let system = Session { is_system_sounds: true, ..actual.clone() };
        assert!(refusal(&actual.key, &system).unwrap().contains("read-only"));
        let shared = Session { can_control: false, ..actual.clone() };
        assert!(refusal(&actual.key, &shared).unwrap().contains("cannot be verified"));
        let expired = Session { state: SessionState::Expired, ..actual.clone() };
        assert!(refusal(&actual.key, &expired).unwrap().contains("changed"));
        for key in [
            SessionKey { process_id: 8, ..actual.key.clone() },
            SessionKey { started: Some(Time(6)), ..actual.key.clone() },
            SessionKey { instance_id: "two".into(), ..actual.key.clone() },
            SessionKey { device_id: "b".into(), ..actual.key.clone() },
        ] {
            assert!(refusal(&key, &actual).unwrap().contains("changed"), "{key:?}");
        }
    }

    #[test]
    fn a_moved_app_is_found_again_but_a_restarted_one_is_not() {
        let original = session("old", "one", 7);
        let moved = session("a", "two", 7);
        assert_eq!(snapshot(vec![moved.clone()]).resolve(&original).unwrap().key, moved.key);
        let exact = snapshot(vec![moved, original.clone()]);
        assert_eq!(exact.resolve(&original).unwrap().key, original.key);
        let restarted = Session { key: SessionKey { started: Some(Time(9)), ..original.key.clone() }, ..original.clone() };
        assert!(snapshot(vec![restarted]).resolve(&original).is_err());
        let replaced = Session { executable_path: Some(r"D:\Applications\other.exe".into()), ..original.clone() };
        assert!(snapshot(vec![replaced]).resolve(&original).is_err());
        let ended = Session { state: SessionState::Expired, can_control: false, ..original.clone() };
        assert!(snapshot(vec![ended]).resolve(&original).is_err());
        let partial = Sessions { reading: Reading::Partial, ..snapshot(vec![original.clone()]) };
        assert_eq!(partial.resolve(&original).unwrap_err().message(), "Application sessions could not be fully refreshed.");
    }

    #[test]
    fn an_app_counts_as_moved_only_when_all_its_sound_is_there() {
        let there = session("new", "one", 7);
        let elsewhere = session("old", "two", 7);
        assert!(plays_only_on(&snapshot(vec![there.clone()]), &there.key, "NEW"));
        assert!(!plays_only_on(&snapshot(vec![there.clone(), elsewhere]), &there.key, "new"));
        let idle = Session { state: SessionState::Inactive, ..there.clone() };
        assert!(!plays_only_on(&snapshot(vec![idle]), &there.key, "new"));
    }

    #[test]
    fn levels_alone_are_not_a_change() {
        let before = snapshot(vec![session("a", "one", 7)]);
        let mut after = before.clone();
        after.devices[0].sessions[0].peak = Some(0.9);
        after.devices[0].peak = Some(0.4);
        assert!(before.same_apart_from_levels(&after));
        after.devices[0].sessions[0].muted = true;
        assert!(!before.same_apart_from_levels(&after));
    }
}
