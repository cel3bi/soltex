//! What Sonar's local web service answers, checked before anything believes it.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::devices::{Direction, same_id};
use crate::error::{Error, Result};
use crate::names;

/// Sonar's channels, in the order they are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChannelId {
    Master,
    Game,
    Chat,
    Media,
    Aux,
    Mic,
}

impl ChannelId {
    pub const ALL: [Self; 6] = [Self::Master, Self::Game, Self::Chat, Self::Media, Self::Aux, Self::Mic];
    /// The channels apps play into.
    pub const PLAYBACK: [Self; 4] = [Self::Game, Self::Chat, Self::Media, Self::Aux];

    pub fn name(self) -> &'static str {
        match self {
            Self::Master => "Master",
            Self::Game => "Game",
            Self::Chat => "Chat",
            Self::Media => "Media",
            Self::Aux => "Aux",
            Self::Mic => "Mic",
        }
    }

    pub fn direction(self) -> Direction {
        if self == Self::Mic { Direction::Input } else { Direction::Output }
    }

    /// Sonar's name for the channel's output, also used in saved settings.
    pub(super) fn bus(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::Game => "game",
            Self::Chat => "chat",
            Self::Media => "media",
            Self::Aux => "aux",
            Self::Mic => "mic",
        }
    }

    /// Sonar's name for the channel's volume; not always the one of its output.
    pub(super) fn role(self) -> &'static str {
        match self {
            Self::Master => "Master",
            Self::Chat => "chatRender",
            Self::Mic => "chatCapture",
            other => other.bus(),
        }
    }
}

/// A device as Sonar lists it: real ones, and its own virtual ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SonarDevice {
    pub id: String,
    pub full_name: String,
    pub direction: Direction,
    pub is_active: bool,
    /// One of Sonar's own devices, which apps play into.
    pub is_virtual: bool,
    pub(super) role: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SonarChannel {
    pub id: ChannelId,
    /// From 0 to 1.
    pub volume: f32,
    pub muted: bool,
    /// The real device it plays on, or listens to for the microphone.
    pub device_id: Option<String>,
    pub is_running: bool,
    /// The virtual device apps play into, or hear.
    pub virtual_device_id: Option<String>,
}

/// One app's sound on one device, as Sonar sees it. Ended ones and system sounds are left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SonarSession {
    pub process_id: u32,
    pub name: String,
    pub device_id: String,
    pub direction: Direction,
    pub id: String,
    pub is_playing: bool,
    pub routing_error: bool,
}

/// Sonar's devices and channels at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SonarSnapshot {
    pub devices: Vec<SonarDevice>,
    /// All six channels, in the order of [`ChannelId::ALL`].
    pub channels: Vec<SonarChannel>,
}

/// The balance between Game and Chat.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMix {
    /// From −1 (all game) to 1 (all chat).
    pub balance: f32,
    pub state: ChatMixState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatMixState {
    Adjustable,
    /// Game and Chat play on different devices.
    DifferentDevices,
    /// A wheel on the headset sets it.
    DeviceWheel,
    Unavailable,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDevice {
    id: String,
    friendly_name: String,
    data_flow: String,
    role: Option<String>,
    state: String,
    is_vad: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRoute {
    id: String,
    device_id: Option<String>,
    is_running: bool,
}

#[derive(Deserialize)]
struct RawVolumes {
    masters: Classic,
    devices: HashMap<String, Classic>,
}

#[derive(Deserialize)]
struct Classic {
    classic: RawVolume,
}

#[derive(Deserialize)]
struct RawVolume {
    volume: f64,
    muted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawApps {
    device_id: String,
    data_flow: String,
    audio_sessions: Vec<RawSession>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSession {
    id: String,
    process_id: u32,
    display_name: Option<String>,
    process_name: Option<String>,
    state: String,
    is_system_sound: bool,
    #[serde(default)]
    routing_error_detected: bool,
}

#[derive(Deserialize)]
struct RawChatMix {
    balance: f64,
    state: Option<String>,
}

fn read<'a, T: Deserialize<'a>>(json: &'a str) -> Result<T> {
    serde_json::from_str(json).map_err(|error| Error::new(format!("Sonar's answer couldn't be understood ({error}).")))
}

fn direction(flow: &str) -> Option<Direction> {
    match flow {
        "render" => Some(Direction::Output),
        "capture" => Some(Direction::Input),
        _ => None,
    }
}

impl SonarSnapshot {
    pub(super) fn parse(devices: &str, routes: &str, volumes: &str) -> Result<Self> {
        let devices: Vec<SonarDevice> = read::<Vec<RawDevice>>(devices)?
            .into_iter()
            .filter_map(|device| {
                Some(SonarDevice {
                    direction: direction(&device.data_flow)?,
                    full_name: names::clean(&device.friendly_name, 200).unwrap_or_else(|| "Unavailable".to_owned()),
                    id: device.id,
                    is_active: device.state == "active",
                    is_virtual: device.is_vad,
                    role: device.role.unwrap_or_default(),
                })
            })
            .collect();
        let routes: Vec<RawRoute> = read(routes)?;
        let volumes: RawVolumes = read(volumes)?;
        let mut channels = Vec::with_capacity(ChannelId::ALL.len());
        for id in ChannelId::ALL {
            let classic = if id == ChannelId::Master { Some(&volumes.masters) } else { volumes.devices.get(id.role()) };
            let level = &classic.ok_or_else(|| Error::new(format!("Sonar omitted the {} volume.", id.bus())))?.classic;
            if !(0.0..=1.0).contains(&level.volume) {
                return Err(Error::new("Sonar returned an invalid volume."));
            }
            let (device_id, is_running) = if id == ChannelId::Master {
                (None, routes.iter().filter(|route| !route.id.eq_ignore_ascii_case("mic")).all(|route| route.is_running))
            } else {
                let route = routes.iter().find(|route| route.id.eq_ignore_ascii_case(id.bus()));
                let route = route.ok_or_else(|| Error::new(format!("Sonar omitted the {} redirection.", id.bus())))?;
                (route.device_id.clone().filter(|id| !id.trim().is_empty()), route.is_running)
            };
            // The microphone also has a playback device with the same role, to listen to it; that isn't the one apps hear.
            let own = devices
                .iter()
                .find(|device| device.is_virtual && device.direction == id.direction() && device.role.eq_ignore_ascii_case(id.role()));
            channels.push(SonarChannel {
                id,
                volume: level.volume as f32,
                muted: level.muted,
                device_id,
                is_running,
                virtual_device_id: own.map(|device| device.id.clone()),
            });
        }
        Ok(Self { devices, channels })
    }

    pub fn channel(&self, id: ChannelId) -> Option<&SonarChannel> {
        self.channels.iter().find(|channel| channel.id == id)
    }

    fn device(&self, id: Option<&str>) -> Option<&SonarDevice> {
        id.and_then(|id| self.devices.iter().find(|device| same_id(&device.id, id)))
    }

    /// The channel is switched on: its own virtual device is there. Single channels can be turned off in GG.
    pub fn in_use(&self, id: ChannelId) -> bool {
        if id == ChannelId::Master {
            return ChannelId::PLAYBACK.into_iter().any(|id| self.in_use(id));
        }
        let own = self.channel(id).and_then(|channel| self.device(channel.virtual_device_id.as_deref()));
        own.is_some_and(|device| device.is_virtual && device.is_active)
    }

    /// Sonar is switched on: at least one channel runs. False when GG is open but Sonar is off.
    pub fn is_ready(&self) -> bool {
        self.channels.iter().any(|channel| channel.id != ChannelId::Master && channel.is_running && self.in_use(channel.id))
    }

    /// Sound really gets through the channel: it runs, and both its own and its real device are connected. For Master,
    /// this holds for every playback channel in use.
    pub fn channel_ready(&self, id: ChannelId) -> bool {
        if id == ChannelId::Master {
            return self.in_use(id) && ChannelId::PLAYBACK.into_iter().all(|id| self.channel_ready(id) || !self.in_use(id));
        }
        let Some(channel) = self.channel(id) else { return false };
        let target = self.device(channel.device_id.as_deref());
        channel.is_running
            && self.in_use(id)
            && target.is_some_and(|device| !device.is_virtual && device.is_active && device.direction == id.direction())
    }

    /// The playback channels in use, or all of them when none is.
    pub(super) fn playback(&self) -> Vec<ChannelId> {
        let any = self.in_use(ChannelId::Master);
        ChannelId::PLAYBACK.into_iter().filter(|id| !any || self.in_use(*id)).collect()
    }

    /// The device all playback channels in use play on, or `None` when they differ.
    pub fn linked_output(&self) -> Option<&str> {
        let mut outputs = self.playback().into_iter().map(|id| self.channel(id)?.device_id.as_deref());
        let first = outputs.next()??;
        outputs.all(|output| output.is_some_and(|output| same_id(output, first))).then_some(first)
    }

    /// The device whose level stands for the channel: what is heard for Master, what goes in for the others. For
    /// `AudioService::peak`; Sonar itself doesn't tell levels.
    pub fn meter_device(&self, id: ChannelId) -> Option<&str> {
        if !self.channel_ready(id) {
            return None;
        }
        match id {
            ChannelId::Master => self.channel(*self.playback().first()?)?.device_id.as_deref(),
            id => self.channel(id)?.virtual_device_id.as_deref(),
        }
    }
}

impl ChatMix {
    pub(super) fn parse(json: &str) -> Result<Self> {
        let raw: RawChatMix = read(json)?;
        if !(-1.0..=1.0).contains(&raw.balance) {
            return Err(Error::new("Sonar returned an invalid ChatMix balance."));
        }
        let state = match raw.state.as_deref() {
            Some("enabled") => ChatMixState::Adjustable,
            Some("differentDeviceSelected") => ChatMixState::DifferentDevices,
            Some("finiteWheel") => ChatMixState::DeviceWheel,
            _ => ChatMixState::Unavailable,
        };
        Ok(Self { balance: raw.balance as f32, state })
    }

    /// The line under the slider.
    pub fn text(&self) -> String {
        match self.state {
            ChatMixState::Adjustable if self.balance.abs() < 0.005 => "Centered · Media and Aux unaffected".to_owned(),
            ChatMixState::Adjustable => crate::levels::balance(self.balance),
            ChatMixState::DifferentDevices => "Choose the same output for Game and Chat".to_owned(),
            ChatMixState::DeviceWheel => "Controlled by the device's ChatMix wheel".to_owned(),
            ChatMixState::Unavailable => "Select an available Game and Chat output".to_owned(),
        }
    }
}

/// The apps with sound open. Sonar never forgets a session: after some days nearly all of its list has long ended, so
/// those are dropped here.
pub(super) fn parse_sessions(json: &str) -> Result<Vec<SonarSession>> {
    let mut sessions = Vec::new();
    for group in read::<Vec<RawApps>>(json)? {
        let Some(direction) = direction(&group.data_flow) else { continue };
        for session in group.audio_sessions {
            if session.process_id == 0 || session.is_system_sound || session.state == "expired" {
                continue;
            }
            let name = [&session.display_name, &session.process_name].into_iter().flatten().find_map(|name| names::clean(name, 200));
            sessions.push(SonarSession {
                process_id: session.process_id,
                name: name.unwrap_or_else(|| format!("Process {}", session.process_id)),
                device_id: group.device_id.clone(),
                direction,
                id: session.id,
                is_playing: session.state == "active",
                routing_error: session.routing_error_detected,
            });
        }
    }
    Ok(sessions)
}

/// The device an app is sent to: plain text, or the same in quotes. Empty means no choice was made.
pub(super) fn parse_app_device(answer: &str) -> Result<String> {
    let text = answer.trim();
    if !text.starts_with('"') {
        return Ok(text.to_owned());
    }
    Ok(match read::<Value>(text)? {
        Value::String(id) => id,
        _ => String::new(),
    })
}

/// "true" or "false", nothing else.
pub(super) fn parse_flag(answer: &str) -> Result<bool> {
    read(answer)
}
