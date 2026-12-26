//! Sends one app to an output of its own, through Windows' own per-app setting. Every change is recorded before it is
//! made and can be undone; a newer choice made elsewhere always wins.

mod files;

use std::path::Path;
use std::sync::Arc;

pub(crate) use files::same_path;
use files::{Journal, Journals, Selection, check_policies};
pub use files::{PastRoute, Policy, RouteId, RouteState, Rule, Rules};

use crate::devices::{Devices, Direction, Reading, Role};
use crate::error::{Error, Result};
use crate::sessions::{AppOutput, Session, SessionKey, Sessions, plays_only_on};
use crate::time::Time;

/// Windows' per-app output settings.
pub trait AppPolicies {
    /// Holds on to one running process. Every later call checks that it is still the same one.
    fn open(&mut self, process_id: u32, started: Time, executable_path: &str) -> Result<Box<dyn AppPolicy>>;
}

pub trait AppPolicy {
    fn get(&self, direction: Direction, role: Role) -> Result<Option<String>>;
    fn set(&self, direction: Direction, role: Role, raw_device_id: Option<&str>) -> Result<()>;
}

/// What the router looks at and changes.
pub(crate) trait World {
    /// The devices, read now.
    fn devices(&mut self) -> Arc<Devices>;
    /// The sessions, read now.
    fn sessions(&mut self) -> Arc<Sessions>;
    fn open(&mut self, process_id: u32, started: Time, executable_path: &str) -> Result<Box<dyn AppPolicy>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteOutcome {
    /// Windows confirmed the setting.
    pub done: bool,
    /// The app's sound was seen arriving at the chosen device.
    pub playing_there: bool,
    /// A sentence for the person who asked.
    pub message: String,
    /// The record of the change, to undo it.
    pub undo: Option<RouteId>,
}

pub(crate) struct Router {
    journals: Journals,
    rules: Rules,
}

impl Router {
    pub fn new(folder: &Path) -> Self {
        Self { journals: Journals::new(folder), rules: Rules::new(folder) }
    }

    pub fn history(&self) -> Vec<PastRoute> {
        self.journals.history()
    }

    /// Sends the app to `target`, or back to the Windows default.
    pub fn route(&self, world: &mut dyn World, app: &Session, target: Option<&str>) -> RouteOutcome {
        self.route_direction(world, app, target, Direction::Output)
    }

    fn route_direction(&self, world: &mut dyn World, app: &Session, target: Option<&str>, direction: Direction) -> RouteOutcome {
        let failed = |error: Error| RouteOutcome { done: false, playing_there: false, message: error.into(), undo: None };
        let (id, journal, policy) = match self.prepare(world, app, target, direction) {
            Ok(prepared) => prepared,
            Err(error) => return failed(error),
        };
        let mut change = Change { journals: &self.journals, id, journal, policy };
        if let Err(error) = change.apply(world) {
            let mut notes = vec![String::from(error)];
            notes.extend(change.roll_back());
            change.journal.notes.clone_from(&notes);
            if let Err(error) = change.save(RouteState::ApplyFailed) {
                notes.push(format!("Could not checkpoint recovery: {error}"));
            }
            return RouteOutcome { done: false, playing_there: false, message: notes.join(" "), undo: Some(change.id) };
        }
        if let Err(error) = change.save(RouteState::Confirmed) {
            let message = format!("Windows policy was confirmed, but finishing the operation failed: {error}");
            return RouteOutcome { done: true, playing_there: false, message, undo: Some(change.id) };
        }
        let playing_there = observe(world, &app.key, target, direction);
        let mut message = if playing_there {
            "Policy saved; an active session is observed on the selected destination.".to_owned()
        } else {
            "Policy saved. Existing audio may stay on its old device until the application reopens its stream.".to_owned()
        };
        if let Err(error) = self.rules.put(change.journal.rule()) {
            message += &format!(" The routing preference could not be saved: {error}");
        }
        RouteOutcome { done: true, playing_there, message, undo: Some(change.id) }
    }

    fn prepare(
        &self,
        world: &mut dyn World,
        app: &Session,
        target: Option<&str>,
        direction: Direction,
    ) -> Result<(RouteId, Journal, Box<dyn AppPolicy>)> {
        let (rule, started) = check_request(app, target, direction)?;
        // A damaged file of saved choices is found before Windows is touched.
        let before_rule = self.rules.find(&rule.executable_path, direction)?;
        check_target(&world.devices(), target, direction)?;
        let policy = open(world, app, started)?;
        let before_policies = read_all(&*policy)?;
        let guid = windows::core::GUID::new().map_err(|_| Error::new("Windows couldn't create an id for the change."))?;
        let journal = Journal {
            version: 1,
            id: hyphenated(&guid),
            created_at_utc: Time::now(),
            executable_path: rule.executable_path,
            selection: Selection {
                endpoint_id: app.key.device_id.clone(),
                session_instance_id: app.key.instance_id.clone(),
                process_id: app.key.process_id,
                process_start_time_utc: app.key.started,
            },
            direction,
            target_endpoint_id: rule.endpoint_id,
            before_policies,
            before_rule,
            attempted_roles: Vec::new(),
            state: RouteState::Prepared,
            notes: Vec::new(),
        };
        let id = RouteId(format!("{:032x}", guid.to_u128()));
        self.journals.save(&id, &journal)?;
        Ok((id, journal, policy))
    }

    /// Puts back what Windows had before a recorded change, where nobody changed it since.
    pub fn undo(&self, world: &mut dyn World, id: &RouteId, app: &Session) -> RouteOutcome {
        match self.try_undo(world, id, app) {
            Ok(outcome) => outcome,
            Err(error) => RouteOutcome { done: false, playing_there: false, message: error.into(), undo: Some(id.clone()) },
        }
    }

    fn try_undo(&self, world: &mut dyn World, id: &RouteId, app: &Session) -> Result<RouteOutcome> {
        let journal = self.journals.load(id)?;
        let (rule, started) = check_request(app, journal.target_endpoint_id.as_deref(), journal.direction)?;
        if !same_path(&rule.executable_path, &journal.executable_path) {
            return Err(Error::new("Choose a current session belonging to the journal's executable."));
        }
        // Not looked up among the sessions: a route that worked has moved the app's sound to another device since, and an app
        // that went quiet has none. The policy itself checks that this is still the same running program.
        let policy = world.open(app.key.process_id, started, &rule.executable_path)?;
        let mut change = Change { journals: &self.journals, id: id.clone(), journal, policy };
        change.save(RouteState::Restoring)?;
        let notes = change.roll_back();
        let direction = change.journal.direction;
        let restored = change.journal.attempted_roles.iter().try_fold(true, |restored, role| {
            change.policy.get(direction, *role).map(|now| restored && now.as_deref() == change.journal.before(*role))
        });
        let restored = restored.unwrap_or(false);
        change.journal.notes.clone_from(&notes);
        change.save(if restored { RouteState::Restored } else { RouteState::RestoreConflict })?;
        let message = if restored {
            self.rules.put_back(&change.journal.rule(), change.journal.before_rule.clone())?;
            "Previous per-application policies restored. Reopen the application's audio stream if necessary.".to_owned()
        } else {
            format!("Some policies changed elsewhere or became unavailable; newer choices were preserved. {}", notes.join(" "))
        };
        Ok(RouteOutcome {
            done: restored,
            playing_there: false,
            message: message.trim_end().to_owned(),
            undo: (!restored).then(|| id.clone()),
        })
    }
}

/// One recorded change in progress.
struct Change<'a> {
    journals: &'a Journals,
    id: RouteId,
    journal: Journal,
    policy: Box<dyn AppPolicy>,
}

impl Change<'_> {
    fn save(&mut self, state: RouteState) -> Result<()> {
        self.journal.state = state;
        self.journals.save(&self.id, &self.journal)
    }

    fn wanted(&self) -> Option<String> {
        self.journal.target_endpoint_id.as_deref().map(|id| raw_device_id(id, self.journal.direction))
    }

    fn apply(&mut self, world: &mut dyn World) -> Result<()> {
        let direction = self.journal.direction;
        let wanted = self.wanted();
        for role in Role::ALL {
            let before = self.journal.before(role).map(str::to_owned);
            if before == wanted {
                continue;
            }
            check_target(&world.devices(), self.journal.target_endpoint_id.as_deref(), direction)?;
            // The record comes first: if the change itself fails half-way, it is still known to have been tried.
            self.journal.attempted_roles.push(role);
            self.save(RouteState::Applying)?;
            self.swap(role, before.as_deref(), wanted.as_deref())?;
        }
        if Role::ALL.iter().any(|role| !matches!(self.policy.get(direction, *role), Ok(now) if now == wanted)) {
            return Err(Error::new("Policy changed before final confirmation; the operation will be selectively rolled back."));
        }
        Ok(())
    }

    /// Changes one setting only while it still is what we last saw.
    fn swap(&self, role: Role, expected: Option<&str>, wanted: Option<&str>) -> Result<()> {
        let direction = self.journal.direction;
        if self.policy.get(direction, role)?.as_deref() != expected {
            return Err(Error::new("The application's policy changed elsewhere; the newer choice was preserved."));
        }
        self.policy.set(direction, role, wanted)?;
        if self.policy.get(direction, role)?.as_deref() != wanted {
            return Err(Error::new("Windows accepted the request but policy readback did not match."));
        }
        Ok(())
    }

    /// Undoes the tried settings, latest first, wherever our own value is still there. Returns what couldn't be undone.
    fn roll_back(&self) -> Vec<String> {
        let ours = self.wanted();
        let mut notes = Vec::new();
        for role in self.journal.attempted_roles.iter().rev() {
            let before = self.journal.before(*role);
            let result = self.policy.get(self.journal.direction, *role).and_then(|now| {
                if now.as_deref() == before {
                    Ok(())
                } else if now != ours {
                    Err(Error::new("newer policy preserved."))
                } else {
                    self.swap(*role, ours.as_deref(), before)
                }
            });
            if let Err(error) = result {
                notes.push(format!("{role:?}: {error}"));
            }
        }
        notes
    }
}

fn check_request(app: &Session, target: Option<&str>, direction: Direction) -> Result<(Rule, Time)> {
    match (&app.executable_path, app.key.started) {
        (Some(path), Some(started))
            if app.can_route() && app.state != crate::backend::SessionState::Expired && !app.key.instance_id.is_empty() =>
        {
            let rule = Rule { executable_path: path.clone(), direction, endpoint_id: target.map(str::to_owned) };
            Ok((rule.check()?, started))
        }
        _ => Err(Error::new("System, expired, shared or unverifiable application sessions cannot be routed.")),
    }
}

fn check_target(devices: &Devices, target: Option<&str>, direction: Direction) -> Result<()> {
    if devices.reading != Reading::Current {
        return Err(Error::new("Endpoint availability is incomplete. Refresh before routing."));
    }
    match target {
        Some(id) if !devices.find(id).is_some_and(|device| device.is_active() && device.direction == direction) => {
            Err(Error::new("The selected destination is unavailable or has the wrong direction. No substitute was selected."))
        }
        _ => Ok(()),
    }
}

/// Opens the app after finding exactly the chosen session among those running now.
fn open(world: &mut dyn World, app: &Session, started: Time) -> Result<Box<dyn AppPolicy>> {
    let sessions = world.sessions();
    if sessions.reading != Reading::Current {
        return Err(Error::new("Current audio-session ownership could not be fully inspected."));
    }
    let mut matches = sessions.all().filter(|session| session.key == app.key);
    let path = app.executable_path.as_deref().unwrap_or_default();
    match (matches.next(), matches.next()) {
        (Some(found), None) if found.can_route() && found.executable_path.as_deref().is_some_and(|now| same_path(now, path)) => {
            world.open(app.key.process_id, started, path)
        }
        _ => Err(Error::new("The selected session changed, is ambiguous or is no longer available. Refresh the application list.")),
    }
}

fn read_all(policy: &dyn AppPolicy) -> Result<Vec<Policy>> {
    let mut policies = Vec::with_capacity(6);
    for direction in Direction::ALL {
        for role in Role::ALL {
            policies.push(Policy { direction, role, raw_device_id: policy.get(direction, role)? });
        }
    }
    check_policies(&policies)?;
    Ok(policies)
}

fn observe(world: &mut dyn World, app: &SessionKey, target: Option<&str>, direction: Direction) -> bool {
    // Only playback sessions can be seen; a confirmed setting says nothing about a microphone.
    if direction != Direction::Output {
        return false;
    }
    let target = match target {
        Some(id) => Some(id.to_owned()),
        None => world.devices().default_device(direction).map(|device| device.id.clone()),
    };
    target.is_some_and(|id| plays_only_on(&world.sessions(), app, &id))
}

const RAW_START: &str = r"\\?\SWD#MMDEVAPI#";
const RAW_OUTPUT: &str = "#{e6327cad-dcec-4949-ae8a-991e976a79d2}";
const RAW_INPUT: &str = "#{2eef81be-33fa-4800-9670-1cd474972c3f}";

/// How the per-app setting spells a device id.
pub(crate) fn raw_device_id(id: &str, direction: Direction) -> String {
    format!("{RAW_START}{id}{}", if direction == Direction::Output { RAW_OUTPUT } else { RAW_INPUT })
}

/// Where an app is sent, from its three playback settings.
pub(crate) fn output_of(policy: &dyn AppPolicy) -> AppOutput {
    let mut outputs = Role::ALL.iter().map(|role| match policy.get(Direction::Output, *role) {
        Err(_) => AppOutput::Unknown,
        Ok(raw) => match raw.as_deref() {
            None | Some("") => AppOutput::WindowsDefault,
            Some(raw) => AppOutput::Device(raw.strip_prefix(RAW_START).unwrap_or(raw).strip_suffix(RAW_OUTPUT).unwrap_or(raw).to_owned()),
        },
    });
    let first = outputs.next().unwrap_or_default();
    let mut first_two = [first, outputs.next().unwrap_or_default()];
    // Calls may keep their own device; what a person hears from most apps are the first two.
    if first_two[0] == first_two[1] { std::mem::take(&mut first_two[0]) } else { AppOutput::Mixed }
}

fn hyphenated(guid: &windows::core::GUID) -> String {
    let text = format!("{:032x}", guid.to_u128());
    format!("{}-{}-{}-{}-{}", &text[..8], &text[8..12], &text[12..16], &text[16..20], &text[20..])
}

#[cfg(test)]
mod tests;
