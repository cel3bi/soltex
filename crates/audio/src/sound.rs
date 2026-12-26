//! The simple view of sound: one list of things you listen on, one of microphones, and what is chosen in each.
//!
//! Virtual cables and Sonar's own devices never appear in the lists. When Windows plays through Sonar, the device a
//! person means is the one Sonar plays on, so that one is shown as chosen, and choosing another changes Sonar.

use std::path::Path;

use crate::devices::{Device, DeviceChoice, Devices, Direction, Reading};
use crate::error::Error;
use crate::names;
use crate::service::{AudioService, DefaultFor};
use crate::sonar::{ChannelId, NOT_SWITCHED, Sonar, SonarService, SonarState, UNKNOWN_DEVICE};
use crate::worker::{Changed, Pending};

/// How sound gets from Windows to the chosen device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Route {
    /// The chosen device is the Windows default.
    #[default]
    Direct,
    /// Windows uses Sonar, and Sonar uses the chosen device.
    ThroughSonar,
    /// Windows uses Sonar, which was asked for its device and hasn't answered yet.
    AskingSonar,
    /// Windows uses a virtual device whose way on isn't known, so nothing is shown as chosen.
    Unknown,
}

/// Everything the Sound page shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub reading: Reading,
    pub output: Side,
    pub input: Side,
}

/// One of the two lists, with the controls of its chosen device.
#[derive(Clone, Debug, PartialEq)]
pub struct Side {
    pub direction: Direction,
    /// Connected devices a person would recognise, in alphabetical order.
    pub choices: Vec<DeviceChoice>,
    /// The id of the choice in use, for the volume, mute and level of [`AudioService`] too.
    pub chosen: Option<String>,
    pub route: Route,
    /// A line under the list when there is more to say than the choice itself.
    pub note: Option<String>,
    /// Of the chosen device, from 0 to 1; `None` when it has no volume in Windows.
    pub volume: Option<f32>,
    pub muted: bool,
}

/// A choice that was carried out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub direction: Direction,
    pub id: String,
    pub name: String,
    /// Sonar switched, and the Windows default stayed as it was.
    pub through_sonar: bool,
}

impl Chosen {
    pub fn message(&self) -> String {
        match self.direction {
            Direction::Output => format!("Sound now plays on {}.", self.name),
            Direction::Input => format!("Apps now hear {}.", self.name),
        }
    }
}

impl Sound {
    /// Works out the page from what Windows and Sonar said.
    pub fn of(devices: &Devices, sonar: &Sonar) -> Self {
        let side = |direction| Side::of(devices, sonar, direction);
        Self { reading: devices.reading, output: side(Direction::Output), input: side(Direction::Input) }
    }

    pub fn side(&self, direction: Direction) -> &Side {
        match direction {
            Direction::Output => &self.output,
            Direction::Input => &self.input,
        }
    }
}

impl Side {
    fn of(devices: &Devices, sonar: &Sonar, direction: Direction) -> Self {
        let real = devices.active(direction).filter(|device| !device.is_virtual());
        let choices = DeviceChoice::list(real.map(|device| (device.id.as_str(), device.full_name.as_str(), device.kind)));
        let default = devices.default_device(direction);
        let route = route(default, sonar, direction);
        let chosen = match route {
            Route::Direct => default.map(|device| device.id.as_str()),
            Route::ThroughSonar => sonar.now.as_ref().and_then(|now| now.channel(channel(direction))?.device_id.as_deref()),
            Route::AskingSonar | Route::Unknown => None,
        };
        // Only what is in the list can be shown as chosen.
        let chosen = chosen.and_then(|id| devices.find(id)).filter(|device| choices.iter().any(|choice| choice.id == device.id));
        Self {
            direction,
            note: note(route, default, chosen.is_some(), sonar, direction),
            chosen: chosen.map(|device| device.id.clone()),
            route,
            volume: chosen.and_then(|device| device.volume),
            muted: chosen.is_some_and(|device| device.muted == Some(true)),
            choices,
        }
    }

    /// The choice in use.
    pub fn chosen(&self) -> Option<&DeviceChoice> {
        self.chosen.as_ref().and_then(|id| self.choices.iter().find(|choice| choice.id == *id))
    }
}

/// The Sonar channel that stands for a direction. All playback channels are moved together with Game.
fn channel(direction: Direction) -> ChannelId {
    match direction {
        Direction::Output => ChannelId::Game,
        Direction::Input => ChannelId::Mic,
    }
}

fn is_sonar(device: Option<&Device>) -> bool {
    device.is_some_and(|device| names::is_sonar(&device.full_name))
}

fn route(default: Option<&Device>, sonar: &Sonar, direction: Direction) -> Route {
    match default {
        Some(_) if is_sonar(default) => match sonar.state {
            _ if sonar.can_choose_device(channel(direction)) => Route::ThroughSonar,
            SonarState::Connecting => Route::AskingSonar,
            _ => Route::Unknown,
        },
        Some(device) if device.is_virtual() => Route::Unknown,
        _ => Route::Direct,
    }
}

fn note(route: Route, default: Option<&Device>, is_chosen: bool, sonar: &Sonar, direction: Direction) -> Option<String> {
    let output = direction == Direction::Output;
    match route {
        Route::ThroughSonar if !is_chosen => Some(format!(
            "Windows {} SteelSeries Sonar, but the device Sonar uses isn't connected. Pick one for it.",
            if output { "plays through" } else { "hears" }
        )),
        Route::ThroughSonar if output && sonar.now.as_ref().is_some_and(|now| now.linked_output().is_none()) => Some(
            "Through SteelSeries Sonar: its channels use different devices, and the one above is for Game. Picking a device moves them all."
                .to_owned(),
        ),
        Route::ThroughSonar => Some(format!(
            "Through SteelSeries Sonar: Windows {} Sonar, and Sonar uses the device above.",
            if output { "plays through" } else { "hears" }
        )),
        Route::Unknown => default.map(|device| {
            let name = &device.name;
            if output {
                format!("Windows plays through {name}. Pick a device to play on it directly.")
            } else {
                format!("Windows hears {name}. Pick a microphone to use it directly.")
            }
        }),
        Route::Direct | Route::AskingSonar => None,
    }
}

/// Windows' audio and Sonar together: what the app holds for as long as it runs.
pub struct Audio {
    windows: AudioService,
    sonar: SonarService,
}

impl Audio {
    /// Starts both. `folder` is `Audio` in the profile folder; saved outputs, undo records and Sonar's settings are in it.
    /// Nothing is changed until asked, and Sonar isn't contacted until something needs it.
    pub fn new(folder: &Path, changed: Changed) -> Self {
        let windows = AudioService::new(&folder.join("AppRouting"), changed.clone());
        Self { windows, sonar: SonarService::new(&folder.join("Channels"), changed) }
    }

    pub fn from_parts(windows: AudioService, sonar: SonarService) -> Self {
        Self { windows, sonar }
    }

    pub fn windows(&self) -> &AudioService {
        &self.windows
    }

    pub fn sonar(&self) -> &SonarService {
        &self.sonar
    }

    /// The Sound page as of now. Call it on every frame that shows the page, or at least once a second: Sonar is only
    /// asked while someone does, and only when Windows uses it.
    pub fn sound(&self) -> Sound {
        let devices = self.windows.devices();
        let uses_sonar = Direction::ALL.into_iter().any(|direction| is_sonar(devices.default_device(direction)));
        let sonar = if uses_sonar { self.sonar.watch() } else { self.sonar.snapshot() };
        Sound::of(&devices, &sonar)
    }

    /// Makes a device from the list the one in use: the Windows default for apps, media and calls, or Sonar's own device
    /// while Windows goes through Sonar. After an output was chosen, the app moves its own channels along.
    pub fn choose(&self, direction: Direction, id: &str) -> Pending<Chosen> {
        let devices = self.windows.devices();
        let side = Side::of(&devices, &self.sonar.snapshot(), direction);
        let Some(choice) = side.choices.iter().find(|choice| choice.id == id) else {
            return Pending::ready(Err(Error::new("That device isn't connected right now.")));
        };
        let through_sonar = matches!(side.route, Route::ThroughSonar | Route::AskingSonar);
        let chosen = Chosen { direction, id: choice.id.clone(), name: choice.name.clone(), through_sonar };
        if !through_sonar {
            return self.windows.set_default(id, DefaultFor::Everything).map(|done| done.map(|()| chosen));
        }
        let asked = match direction {
            Direction::Output => self.sonar.set_linked_output(id),
            Direction::Input => self.sonar.set_device(ChannelId::Mic, id),
        };
        asked.map(|done| match done {
            Ok(()) => Ok(chosen),
            Err(error) if [NOT_SWITCHED, UNKNOWN_DEVICE].contains(&error.message()) => {
                Err(Error::new("Sonar did not switch to that device. Check SteelSeries GG."))
            }
            Err(_) => Err(Error::new("SteelSeries Sonar isn't answering right now. Open GG and turn Sonar on, or pick the device again.")),
        })
    }
}

#[cfg(test)]
mod tests;
