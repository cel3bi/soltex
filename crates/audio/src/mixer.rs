//! The Apps page: one playback device with its volume, and the apps playing on it.

use crate::backend::SessionState;
use crate::devices::{DeviceChoice, Devices, Direction, Reading, Role, same_id};
use crate::names::{self, DeviceKind};
use crate::routing::{Rule, same_path};
use crate::sessions::{AppOutput, Session, Sessions};

/// Shown for a device that was picked and is gone, or is virtual while those are hidden.
const AWAY: &str = "Selected device isn't connected or is hidden";

/// What the page remembers between frames. Looking at a device never makes it the Windows default.
#[derive(Clone, Debug, Default)]
pub struct MixerView {
    selected: Option<String>,
    /// List virtual cables and Sonar's devices too.
    pub show_virtual: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mixer {
    pub devices: Vec<DeviceChoice>,
    pub selected: Option<String>,
    /// `None` when the device has no volume or isn't there.
    pub volume: Option<f32>,
    pub muted: Option<bool>,
    /// `None` is "not measured", which isn't the same as silence.
    pub peak: Option<f32>,
    pub apps: Vec<MixerApp>,
    /// One line about the whole page.
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MixerApp {
    pub session: Session,
    pub status: String,
}

/// A place an app can be sent to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// `None` is the Windows default.
    pub id: Option<String>,
    pub name: String,
}

impl MixerView {
    pub fn select(&mut self, id: &str) {
        self.selected = Some(id.to_owned());
    }

    /// The page for the latest devices and sessions. The first time there is something to show, the Windows default is
    /// selected, or the first device when that one is hidden; after that only [`Self::select`] changes it.
    pub fn show(&mut self, devices: &Devices, sessions: &Sessions) -> Mixer {
        let mut shown = outputs(devices, self.show_virtual);
        if self.selected.is_none() {
            let default = devices.output_defaults.get(Role::Multimedia);
            let default = shown.iter().find(|choice| default.is_some_and(|id| same_id(id, &choice.id)));
            self.selected = default.or(shown.first()).map(|choice| choice.id.clone());
        }
        let selected = self.selected.as_ref().and_then(|id| shown.iter().find(|choice| same_id(&choice.id, id)));
        let device = selected.and_then(|choice| devices.find(&choice.id));
        let playing = selected.and_then(|choice| sessions.devices.iter().find(|device| same_id(&device.id, &choice.id)));
        let apps = playing.map_or(&[][..], |device| &device.sessions);
        let apps = apps.iter().filter(|session| session.state != SessionState::Expired);
        let status = match (devices.reading, sessions.reading) {
            (Reading::Unavailable, _) => unavailable(&devices.problems),
            (_, Reading::Unavailable) => unavailable(&sessions.problems),
            (Reading::Starting, _) => String::new(),
            _ if device.is_none() => "Choose a connected playback device. Windows defaults haven't changed.".to_owned(),
            (_, Reading::Partial) => "Some apps can't be read right now. The others still work.".to_owned(),
            _ => "Showing live levels for this device and its apps.".to_owned(),
        };
        let mixer = Mixer {
            selected: self.selected.clone(),
            volume: device.and_then(|device| device.volume),
            muted: device.and_then(|device| device.muted),
            peak: playing.and_then(|device| device.peak),
            apps: apps.map(|session| MixerApp { status: status_of(session, "this device"), session: session.clone() }).collect(),
            status,
            devices: Vec::new(),
        };
        if let Some(id) = &self.selected
            && device.is_none()
        {
            shown.push(DeviceChoice { id: id.clone(), name: AWAY.to_owned(), full_name: AWAY.to_owned(), kind: DeviceKind::Speakers });
        }
        Mixer { devices: shown, ..mixer }
    }
}

fn unavailable(problems: &[String]) -> String {
    format!("Windows audio is unavailable: {}", problems.first().map_or("it didn't answer.", String::as_str))
}

fn outputs(devices: &Devices, show_virtual: bool) -> Vec<DeviceChoice> {
    let shown = devices.active(Direction::Output).filter(|device| show_virtual || !device.is_virtual());
    DeviceChoice::list(shown.map(|device| (device.id.as_str(), device.full_name.as_str(), device.kind)))
}

fn status_of(session: &Session, device: &str) -> String {
    match (session.can_control, session.muted, session.state == SessionState::Active) {
        (false, _, _) => "Windows doesn't allow changes to this one.".to_owned(),
        (true, true, true) => format!("Muted · playing on {device}"),
        (true, true, false) => "Muted · not playing right now".to_owned(),
        (true, false, true) => format!("Playing on {device}"),
        (true, false, false) => "Not playing right now".to_owned(),
    }
}

/// One app with everything it has open. Programs often hold several sessions, on several devices.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub name: String,
    pub icon_path: Option<String>,
    pub status: String,
    /// Of its first session, like all levels here; `None` when it can't be read.
    pub volume: Option<f32>,
    pub muted: bool,
    pub peak: Option<f32>,
    /// At least one session, the ones playing now first. A new volume or mute belongs in each that `can_control`; an
    /// output only needs the first that `can_route`, Windows keeps it for the program.
    pub sessions: Vec<Session>,
}

/// Every app with sound open, wherever it plays: the ones playing now first, then by name. While Windows plays through
/// Sonar or a cable, apps are on devices the Apps page hides, and only this list has them.
pub fn apps(sessions: &Sessions) -> Vec<App> {
    let same_app = |a: &Session, b: &Session| match (&a.executable_path, &b.executable_path) {
        _ if a.is_system_sounds || b.is_system_sounds => a.is_system_sounds && b.is_system_sounds,
        (Some(a), Some(b)) => same_path(a, b),
        _ => a.key.process_id == b.key.process_id && a.key.started == b.key.started,
    };
    let mut groups: Vec<Vec<(&str, &Session)>> = Vec::new();
    for device in &sessions.devices {
        for session in device.sessions.iter().filter(|session| session.state != SessionState::Expired) {
            let found = groups.iter_mut().find(|group| group.first().is_some_and(|(_, first)| same_app(first, session)));
            match found {
                Some(group) => group.push((names::short(&device.name), session)),
                None => groups.push(vec![(names::short(&device.name), session)]),
            }
        }
    }
    let is_quiet = |session: &Session| session.state != SessionState::Active;
    let app = |mut group: Vec<(&str, &Session)>| {
        group.sort_by_key(|(_, session)| (is_quiet(session), !session.can_control));
        let (device, first) = *group.first()?;
        let several = group.iter().any(|(other, session)| !is_quiet(session) && *other != device);
        Some(App {
            name: first.name.clone(),
            icon_path: first.icon_path.clone(),
            status: status_of(first, if several { "several devices" } else { device }),
            volume: first.volume,
            muted: first.muted,
            peak: first.peak,
            sessions: group.into_iter().map(|(_, session)| session.clone()).collect(),
        })
    };
    let mut apps: Vec<App> = groups.into_iter().filter_map(app).collect();
    apps.sort_by_cached_key(|app| {
        let first = app.sessions.first();
        (first.is_some_and(|first| first.is_system_sounds), first.is_some_and(is_quiet), app.name.to_lowercase())
    });
    apps
}

/// Where an app can be sent: the Windows default, then every connected output, cables included.
pub fn targets(devices: &Devices) -> Vec<Target> {
    let default = Target { id: None, name: "Windows default".to_owned() };
    let devices = outputs(devices, true).into_iter().map(|choice| Target { id: Some(choice.id), name: choice.name });
    std::iter::once(default).chain(devices).collect()
}

/// Which of the [`targets`] an app uses now. `None` when that isn't one of them.
pub fn target_of<'a>(output: &AppOutput, targets: &'a [Target]) -> Option<&'a Target> {
    match output {
        AppOutput::WindowsDefault => targets.iter().find(|target| target.id.is_none()),
        AppOutput::Device(id) => targets.iter().find(|target| target.id.as_deref().is_some_and(|target| same_id(target, id))),
        AppOutput::Unknown | AppOutput::Mixed => None,
    }
}

/// The remembered choice for an app among the [`targets`], or a sentence why there is none.
pub fn saved_target<'a>(rule: Option<&Rule>, targets: &'a [Target]) -> Result<&'a Target, &'static str> {
    let rule = rule.ok_or("No saved output choice for this application.")?;
    let output = rule.endpoint_id.clone().map_or(AppOutput::WindowsDefault, AppOutput::Device);
    target_of(&output, targets).ok_or("The saved output is unavailable. Choose an available device.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{Defaults, Device, DeviceState};
    use crate::names::Hardware;
    use crate::sessions::{SessionDevice, SessionKey};
    use crate::time::Time;

    fn devices(list: &[(&str, &str)], default: &str) -> Devices {
        let device = |(id, name): &(&str, &str)| {
            let mut device = Device::new(*id, name, Direction::Output, DeviceState::Active, Hardware::default());
            device.volume = Some(0.5);
            device.muted = Some(false);
            device
        };
        Devices {
            reading: Reading::Current,
            list: list.iter().map(device).collect(),
            output_defaults: Defaults { multimedia: Some(default.to_owned()), ..Defaults::default() },
            ..Devices::default()
        }
    }

    fn session(device: &str, instance: &str) -> Session {
        Session {
            key: SessionKey { device_id: device.to_owned(), instance_id: instance.to_owned(), process_id: 123, started: Some(Time(1)) },
            name: "Player".to_owned(),
            executable_path: Some(r"C:\Player\player.exe".to_owned()),
            icon_path: None,
            state: SessionState::Active,
            volume: Some(0.3),
            muted: false,
            peak: Some(0.1),
            is_system_sounds: false,
            can_control: true,
            output: AppOutput::WindowsDefault,
        }
    }

    fn sessions(device: &str, list: Vec<Session>) -> Sessions {
        let device = SessionDevice { id: device.to_owned(), name: "x".to_owned(), is_virtual: false, peak: Some(0.4), sessions: list };
        Sessions { reading: Reading::Current, devices: vec![device], problems: Vec::new() }
    }

    const THREE: [(&str, &str); 3] = [("cable", "CABLE Input (VB-Audio Virtual Cable)"), ("a", "Playback A"), ("b", "Playback B")];

    #[test]
    fn a_hidden_default_shows_the_first_real_device() {
        let mut view = MixerView::default();
        let mixer = view.show(&devices(&THREE, "cable"), &Sessions::default());
        assert_eq!((mixer.selected.as_deref(), mixer.devices.len(), mixer.volume), (Some("a"), 2, Some(0.5)));
        view.show_virtual = true;
        assert_eq!(view.show(&devices(&THREE, "cable"), &Sessions::default()).devices.len(), 3);
    }

    #[test]
    fn the_default_is_selected_once_and_not_followed() {
        let mut view = MixerView::default();
        assert_eq!(view.show(&devices(&[], "b"), &Sessions::default()).selected, None, "nothing to select yet");
        assert_eq!(view.show(&devices(&THREE[..1], "b"), &Sessions::default()).devices, []);
        assert_eq!(view.show(&devices(&THREE, "b"), &Sessions::default()).selected.as_deref(), Some("b"));
        assert_eq!(view.show(&devices(&THREE, "a"), &Sessions::default()).selected.as_deref(), Some("b"));
    }

    #[test]
    fn a_picked_device_stays_picked_while_it_is_away() {
        let mut view = MixerView::default();
        view.select("b");
        let gone = view.show(&devices(&THREE[..2], "a"), &sessions("b", vec![session("b", "1")]));
        assert_eq!(gone.selected.as_deref(), Some("b"));
        assert_eq!(gone.devices.last().unwrap().name, AWAY);
        assert_eq!((gone.volume, gone.muted, gone.apps.len()), (None, None, 0), "never another device's controls");
        assert!(gone.status.starts_with("Choose a connected playback device."));
        let back = view.show(&devices(&THREE, "a"), &sessions("b", vec![session("b", "1")]));
        assert_eq!((back.volume, back.apps.len(), back.peak), (Some(0.5), 1, Some(0.4)));
        assert_eq!(back.status, "Showing live levels for this device and its apps.");
    }

    #[test]
    fn every_session_is_a_row_with_its_own_state() {
        let expired = Session { state: SessionState::Expired, ..session("a", "3") };
        let muted = Session { muted: true, state: SessionState::Inactive, ..session("a", "2") };
        let locked = Session { can_control: false, ..session("a", "4") };
        let list = sessions("a", vec![session("a", "1"), muted, expired, locked]);
        let mixer = MixerView::default().show(&devices(&THREE, "a"), &list);
        let shown: Vec<_> = mixer.apps.iter().map(|app| app.status.as_str()).collect();
        assert_eq!(shown, ["Playing on this device", "Muted · not playing right now", "Windows doesn't allow changes to this one."]);
    }

    #[test]
    fn each_app_is_listed_once_wherever_it_plays() {
        let zoo = |device: &str, instance: &str, state| Session {
            name: "Zoo".to_owned(),
            executable_path: Some(if instance == "1" { r"C:\Zoo\zoo.exe" } else { r"c:\zoo\ZOO.exe" }.to_owned()),
            volume: Some(if state == SessionState::Active { 0.8 } else { 0.1 }),
            state,
            ..session(device, instance)
        };
        let sounds = |device: &str| Session {
            is_system_sounds: true,
            can_control: false,
            name: "System sounds".to_owned(),
            executable_path: None,
            ..session(device, "0")
        };
        let mut all = sessions("cable", vec![sounds("cable"), zoo("cable", "1", SessionState::Active)]);
        all.devices[0].name = "CABLE Input (VB-Audio Virtual Cable)".to_owned();
        let quiet = Session { state: SessionState::Inactive, ..session("a", "2") };
        let gone = Session { state: SessionState::Expired, name: "Gone".to_owned(), executable_path: None, ..session("a", "3") };
        all.devices.extend(sessions("a", vec![zoo("a", "4", SessionState::Inactive), sounds("a"), quiet, gone]).devices);
        assert_eq!(MixerView::default().show(&devices(&THREE, "cable"), &all).apps.len(), 3, "the page has only one device");
        let list = apps(&all);
        let shown: Vec<_> = list.iter().map(|app| (app.name.as_str(), app.status.as_str(), app.sessions.len())).collect();
        assert_eq!(
            shown,
            [
                ("Zoo", "Playing on CABLE Input", 2),
                ("Player", "Not playing right now", 1),
                ("System sounds", "Windows doesn't allow changes to this one.", 2),
            ]
        );
        assert_eq!(list[0].volume, Some(0.8), "the one that is heard");
        all.devices[1].sessions[0].state = SessionState::Active;
        assert_eq!(apps(&all)[0].status, "Playing on several devices");
    }

    #[test]
    fn trouble_is_said_and_levels_are_not_made_up() {
        let broken = Sessions { reading: Reading::Unavailable, problems: vec!["The service stopped.".to_owned()], ..Sessions::default() };
        let mixer = MixerView::default().show(&devices(&THREE, "a"), &broken);
        assert_eq!((mixer.status.as_str(), mixer.peak), ("Windows audio is unavailable: The service stopped.", None));
        let partial = Sessions { reading: Reading::Partial, ..sessions("a", Vec::new()) };
        assert!(MixerView::default().show(&devices(&THREE, "a"), &partial).status.starts_with("Some apps can't be read"));
    }

    #[test]
    fn an_app_can_be_sent_to_the_default_or_any_output() {
        let same = devices(&[("a", "Same speakers"), ("b", "Same speakers"), THREE[0]], "a");
        let targets = targets(&same);
        let names: Vec<_> = targets.iter().map(|target| target.name.as_str()).collect();
        assert_eq!(names, ["Windows default", "CABLE Input", "Same speakers", "Same speakers (2)"]);
        assert_eq!(target_of(&AppOutput::Device("B".to_owned()), &targets).unwrap().name, "Same speakers (2)");
        assert_eq!(target_of(&AppOutput::WindowsDefault, &targets).unwrap().id, None);
        assert_eq!(target_of(&AppOutput::Mixed, &targets), None);
        let rule = |id: Option<&str>| Rule {
            executable_path: r"C:\Player\player.exe".to_owned(),
            direction: Direction::Output,
            endpoint_id: id.map(str::to_owned),
        };
        assert_eq!(saved_target(Some(&rule(None)), &targets).unwrap().name, "Windows default");
        assert_eq!(saved_target(Some(&rule(Some("a"))), &targets).unwrap().id.as_deref(), Some("a"));
        assert!(saved_target(Some(&rule(Some("gone"))), &targets).unwrap_err().starts_with("The saved output is unavailable."));
        assert_eq!(saved_target(None, &targets), Err("No saved output choice for this application."));
    }
}
