//! Playback and recording devices as Windows reports them.

use serde::{Deserialize, Serialize};

use crate::names::{self, DeviceKind, Hardware};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Direction {
    /// Playback: headphones, speakers, monitors.
    #[serde(rename = "Render")]
    Output,
    /// Recording: microphones.
    #[serde(rename = "Capture")]
    Input,
}

impl Direction {
    pub const ALL: [Self; 2] = [Self::Output, Self::Input];
}

/// What an app says it plays or records for when it asks Windows for "the default device".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    Console,
    Multimedia,
    Communications,
}

impl Role {
    pub const ALL: [Self; 3] = [Self::Console, Self::Multimedia, Self::Communications];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeviceState {
    Active,
    Disabled,
    NotPresent,
    Unplugged,
    #[default]
    Unknown,
}

/// The Windows default for each role.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Defaults {
    pub console: Option<String>,
    pub multimedia: Option<String>,
    pub communications: Option<String>,
}

impl Defaults {
    pub fn get(&self, role: Role) -> Option<&str> {
        match role {
            Role::Console => self.console.as_deref(),
            Role::Multimedia => self.multimedia.as_deref(),
            Role::Communications => self.communications.as_deref(),
        }
    }

    pub fn set(&mut self, role: Role, id: Option<String>) {
        match role {
            Role::Console => self.console = id,
            Role::Multimedia => self.multimedia = id,
            Role::Communications => self.communications = id,
        }
    }

    /// The default people mean: the one for music and video, or whichever other one is set.
    pub fn main(&self) -> Option<&str> {
        self.multimedia.as_deref().or(self.console.as_deref()).or(self.communications.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// Windows' own id. Compare with [`same_id`]; never show it.
    pub id: String,
    /// The name Windows shows: "Headphones (Studio 5)".
    pub full_name: String,
    /// The part a person recognises: "Studio 5". Not unique; see [`names::short_names`] for lists.
    pub name: String,
    pub direction: Direction,
    pub kind: DeviceKind,
    pub state: DeviceState,
    /// The Windows default for media and most apps.
    pub is_default: bool,
    /// The Windows default for calls.
    pub is_default_for_calls: bool,
    /// From 0 to 1; `None` when the device has no volume or isn't connected.
    pub volume: Option<f32>,
    pub muted: Option<bool>,
}

impl Device {
    pub fn new(id: impl Into<String>, full_name: &str, direction: Direction, state: DeviceState, hardware: Hardware<'_>) -> Self {
        Self {
            id: id.into(),
            full_name: full_name.to_owned(),
            name: names::short(full_name).to_owned(),
            direction,
            kind: names::kind(full_name, direction, hardware),
            state,
            is_default: false,
            is_default_for_calls: false,
            volume: None,
            muted: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.state == DeviceState::Active
    }

    pub fn is_virtual(&self) -> bool {
        self.kind == DeviceKind::Virtual
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reading {
    /// Windows hasn't been asked yet; the first answer takes a moment.
    #[default]
    Starting,
    Current,
    /// Some devices couldn't be read; `problems` says which part.
    Partial,
    Unavailable,
}

impl Reading {
    pub(crate) fn of(any_list_read: bool, count: usize, unreadable: usize) -> Self {
        if !any_list_read || (count == 0 && unreadable > 0) {
            Self::Unavailable
        } else if unreadable > 0 {
            Self::Partial
        } else {
            Self::Current
        }
    }
}

/// Every device Windows knows, connected or not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Devices {
    pub reading: Reading,
    pub list: Vec<Device>,
    pub output_defaults: Defaults,
    pub input_defaults: Defaults,
    /// Plain sentences about what couldn't be read.
    pub problems: Vec<String>,
}

impl Devices {
    pub fn find(&self, id: &str) -> Option<&Device> {
        self.list.iter().find(|device| same_id(&device.id, id))
    }

    /// Connected devices in one direction.
    pub fn active(&self, direction: Direction) -> impl Iterator<Item = &Device> {
        self.list.iter().filter(move |device| device.direction == direction && device.is_active())
    }

    pub fn defaults(&self, direction: Direction) -> &Defaults {
        match direction {
            Direction::Output => &self.output_defaults,
            Direction::Input => &self.input_defaults,
        }
    }

    /// The device Windows uses by default for media and most apps.
    pub fn default_device(&self, direction: Direction) -> Option<&Device> {
        self.find(self.defaults(direction).main()?)
    }

    /// The device Windows uses by default for calls.
    pub fn default_for_calls(&self, direction: Direction) -> Option<&Device> {
        self.find(self.defaults(direction).get(Role::Communications)?)
    }
}

/// A device as a list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceChoice {
    pub id: String,
    /// Short, and unique in its list.
    pub name: String,
    /// All of the name, for a tooltip.
    pub full_name: String,
    pub kind: DeviceKind,
}

impl DeviceChoice {
    /// A list in alphabetical order from ids, full names and kinds.
    pub(crate) fn list<'a>(devices: impl IntoIterator<Item = (&'a str, &'a str, DeviceKind)>) -> Vec<Self> {
        let mut devices: Vec<_> = devices.into_iter().collect();
        devices.sort_by_cached_key(|(_, name, _)| name.to_lowercase());
        let names = names::short_names(devices.iter().map(|(_, name, _)| *name));
        let choice =
            |((id, full_name, kind), name): ((&str, &str, _), _)| Self { id: id.to_owned(), name, full_name: full_name.to_owned(), kind };
        devices.into_iter().zip(names).map(choice).collect()
    }
}

/// Windows treats device ids as case-insensitive.
pub fn same_id(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Which output automatic switching should use. List order is priority order; ids stay in the lists while their device
/// is away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputPreferences<'a> {
    pub priority: &'a [String],
    pub excluded: &'a [String],
    /// A device someone picked by hand; it wins over the priority list whenever it is connected.
    pub manual: Option<&'a str>,
    /// Go back to a better device when it returns, instead of staying on the current one.
    pub return_to_preferred: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputReason {
    Manual,
    Preferred,
    Retained,
    Fallback,
    NoneConnected,
}

impl OutputReason {
    pub fn name(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Preferred => "Preferred",
            Self::Retained => "Retained",
            Self::Fallback => "Fallback",
            Self::NoneConnected => "None connected",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputPick {
    pub id: Option<String>,
    pub reason: OutputReason,
    /// The hand-picked device, when it isn't connected.
    pub missing_manual: Option<String>,
}

/// Picks only among listed devices: a new device is never used until someone adds it.
pub fn pick_output(preferences: &OutputPreferences<'_>, devices: &[Device], current: Option<&str>) -> OutputPick {
    let usable = |id: &str| {
        !preferences.excluded.iter().any(|excluded| same_id(excluded, id))
            && devices.iter().any(|device| device.direction == Direction::Output && device.is_active() && same_id(&device.id, id))
    };
    let manual = preferences.manual.filter(|id| !id.trim().is_empty());
    if let Some(manual) = manual
        && usable(manual)
    {
        return OutputPick { id: Some(manual.to_owned()), reason: OutputReason::Manual, missing_manual: None };
    }
    let missing_manual = manual.map(str::to_owned);
    if !preferences.return_to_preferred
        && let Some(current) = current
        && usable(current)
        && preferences.priority.iter().any(|id| same_id(id, current))
    {
        return OutputPick { id: Some(current.to_owned()), reason: OutputReason::Retained, missing_manual };
    }
    match preferences.priority.iter().position(|id| usable(id)) {
        None => OutputPick { id: None, reason: OutputReason::NoneConnected, missing_manual },
        Some(index) => OutputPick {
            id: Some(preferences.priority[index].clone()),
            reason: if index == 0 && missing_manual.is_none() { OutputReason::Preferred } else { OutputReason::Fallback },
            missing_manual,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, state: DeviceState) -> Device {
        Device::new(id, "identical name", Direction::Output, state, Hardware::default())
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    struct Case {
        priority: Vec<String>,
        excluded: Vec<String>,
        manual: Option<&'static str>,
        back: bool,
    }

    impl Case {
        fn new(priority: &[&str]) -> Self {
            Self { priority: ids(priority), excluded: Vec::new(), manual: None, back: true }
        }

        fn pick(&self, devices: &[Device], current: Option<&str>) -> OutputPick {
            let preferences = OutputPreferences {
                priority: &self.priority,
                excluded: &self.excluded,
                manual: self.manual,
                return_to_preferred: self.back,
            };
            pick_output(&preferences, devices, current)
        }
    }

    #[test]
    fn preferred_output_follows_the_saved_id_not_the_name() {
        let pick = Case::new(&["b", "a"]).pick(&[device("a", DeviceState::Active), device("b", DeviceState::Active)], None);
        assert_eq!((pick.id.as_deref(), pick.reason), (Some("b"), OutputReason::Preferred));
    }

    #[test]
    fn a_disconnect_falls_back_and_a_reconnect_returns() {
        let case = Case::new(&["a", "b"]);
        let pick = case.pick(&[device("a", DeviceState::Unplugged), device("b", DeviceState::Active)], Some("a"));
        assert_eq!((pick.id.as_deref(), pick.reason), (Some("b"), OutputReason::Fallback));
        let both = [device("a", DeviceState::Active), device("b", DeviceState::Active)];
        assert_eq!(case.pick(&both, Some("b")).id.as_deref(), Some("a"));
        let stay = Case { back: false, ..Case::new(&["a", "b"]) };
        let pick = stay.pick(&both, Some("b"));
        assert_eq!((pick.id.as_deref(), pick.reason), (Some("b"), OutputReason::Retained));
    }

    #[test]
    fn a_manual_choice_wins_and_survives_absence() {
        let case = Case { manual: Some("b"), ..Case::new(&["a", "b"]) };
        let both = [device("a", DeviceState::Active), device("b", DeviceState::Active)];
        assert_eq!(case.pick(&both, None).reason, OutputReason::Manual);
        let absent = case.pick(&both[..1], None);
        assert_eq!((absent.id.as_deref(), absent.missing_manual.as_deref(), absent.reason), (Some("a"), Some("b"), OutputReason::Fallback));
        assert_eq!(case.pick(&both, Some("a")).id.as_deref(), Some("b"));
        let excluded = Case { manual: Some("a"), excluded: ids(&["a"]), ..Case::new(&["a", "b"]) };
        assert_eq!(excluded.pick(&both, None).id.as_deref(), Some("b"));
    }

    #[test]
    fn new_recording_and_disconnected_devices_are_never_picked() {
        let mut microphone = device("capture", DeviceState::Active);
        microphone.direction = Direction::Input;
        let devices = [device("a", DeviceState::Disabled), device("new", DeviceState::Active), microphone];
        let pick = Case::new(&["a", "capture"]).pick(&devices, None);
        assert_eq!((pick.id, pick.reason), (None, OutputReason::NoneConnected));
        assert_eq!(Case::new(&[]).pick(&devices, None).id, None);
        assert_eq!(Case::new(&["DEVICE"]).pick(&[device("device", DeviceState::Active)], None).id.as_deref(), Some("DEVICE"));
    }

    #[test]
    fn an_empty_list_is_only_current_when_everything_was_read() {
        assert_eq!(Reading::of(false, 0, 0), Reading::Unavailable);
        assert_eq!(Reading::of(true, 0, 0), Reading::Current);
        assert_eq!(Reading::of(true, 0, 2), Reading::Unavailable);
        assert_eq!(Reading::of(true, 3, 1), Reading::Partial);
        assert_eq!(Reading::of(true, 3, 0), Reading::Current);
    }

    #[test]
    fn the_main_default_falls_back_to_another_role() {
        let mut defaults = Defaults { communications: Some("c".into()), ..Defaults::default() };
        assert_eq!(defaults.main(), Some("c"));
        defaults.set(Role::Multimedia, Some("m".into()));
        assert_eq!(defaults.main(), Some("m"));
        assert_eq!(defaults.get(Role::Communications), Some("c"));
    }
}
