//! What the app's pages draw, and the words for it.

use super::models::{AudioBus, AudioProfile, ChannelState, Endpoint, HostSnapshot};
use crate::microphone::{self, PathState};
use std::collections::HashMap;

/// Whether the engine answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Connection {
    /// It hasn't answered yet.
    Waiting,
    Connected,
    /// It couldn't be reached, or it stopped answering. What it said last may no longer be true. A page then says "Audio
    /// isn't connected" with [`AudioView::status`] as the reason, and offers [`super::AudioService::refresh`].
    Lost,
}

/// The result of what the person did last. It goes away by itself.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Notice {
    pub text: String,
    pub is_problem: bool,
}

/// Everything a page draws.
#[derive(Clone, PartialEq, Debug)]
pub struct AudioView {
    pub connection: Connection,
    /// What the engine said last, or `None` until it has answered once. After a loss only the devices and settings are
    /// left, so that no level or state is shown that may no longer be true.
    pub host: Option<HostSnapshot>,
    /// The settings with every change that is still on its way, so a control never jumps back while it is moved.
    pub profile: AudioProfile,
    /// A start or stop is on its way.
    pub is_switching: bool,
    pub notice: Option<Notice>,
}

/// What audio is doing, in a word or two.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Badge {
    Connecting,
    NotConnected,
    Stopped,
    Starting,
    Running,
    StreamMixOn,
}

impl Badge {
    pub fn text(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting…",
            Self::NotConnected => "Not connected",
            Self::Stopped => "Stopped",
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::StreamMixOn => "Stream mix on",
        }
    }
}

/// How one channel is doing.
#[derive(Clone, PartialEq, Debug)]
pub struct ChannelRow {
    pub state: &'static str,
    /// Why, in a sentence.
    pub reason: String,
    /// The level that goes to the output, 1 being full scale. `None` when it isn't measured.
    pub peak: Option<f32>,
    pub destination: String,
}

/// A device in a list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceChoice {
    pub id: String,
    pub label: String,
    /// Without the hardware in brackets, for a narrow box, unless that would make two devices look the same.
    pub short: String,
    pub is_connected: bool,
}

/// The microphone among the channels: short texts, with the whole ones for tooltips.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MicrophoneStrip {
    /// `None` while the engine doesn't answer.
    pub state: Option<PathState>,
    pub state_text: &'static str,
    pub explanation: String,
    pub source: String,
    pub source_detail: String,
    /// The input other apps pick.
    pub receiving: String,
    pub receiving_detail: String,
}

impl AudioView {
    /// One line about how audio is doing: the notice while there is one.
    pub fn status(&self) -> String {
        if let Some(notice) = &self.notice {
            return notice.text.clone();
        }
        let text = match (&self.host, self.connection) {
            (None, _) => "Audio isn't connected yet.",
            (_, Connection::Lost) => "The audio engine isn't answering, so its state is unknown.",
            (Some(host), _) => match (&host.last_error, &host.stream_mix) {
                (Some(error), _) => error,
                (None, Some(mix)) => match &mix.failure {
                    Some(failure) => return format!("Stream mix failed: {failure}"),
                    None if mix.running => "Stream mix is on.",
                    None => "Stream mix is off.",
                },
                (None, None) if host.running => "Audio is running.",
                (None, None) if host.start_requested => "Waiting for your devices; no channel is running yet.",
                (None, None) => "Audio is stopped. Choose Start audio when you're ready.",
            },
        };
        text.to_owned()
    }

    pub fn badge(&self) -> Badge {
        match (&self.host, self.connection) {
            (_, Connection::Lost) => Badge::NotConnected,
            (None, _) => Badge::Connecting,
            (Some(host), _) if host.stream_mix.as_ref().is_some_and(|mix| mix.running) => Badge::StreamMixOn,
            (Some(host), _) if host.running => Badge::Running,
            (Some(host), _) if host.start_requested => Badge::Starting,
            _ => Badge::Stopped,
        }
    }

    /// The engine's word on itself, if it can be relied on now.
    fn current(&self) -> Option<&HostSnapshot> {
        self.host.as_ref().filter(|_| self.connection == Connection::Connected && !self.is_switching)
    }

    pub fn can_start(&self) -> bool {
        self.current().is_some_and(|host| !host.running && !host.start_requested && host.stream_mix.is_none())
    }

    pub fn can_stop(&self) -> bool {
        self.current().is_some_and(|host| host.running || host.start_requested || host.stream_mix.is_some())
    }

    /// Why the balance between game and chat has no effect now, or `None` when it works.
    pub fn balance_problem(&self) -> Option<&'static str> {
        let [game, chat] = [AudioBus::Game, AudioBus::Chat].map(|bus| &self.profile.channels[bus]);
        let output = |bus| self.host.as_ref()?.channel(bus)?.active_render_id.as_ref();
        let is_streaming = self.host.as_ref().and_then(|host| host.stream_mix.as_ref()).is_some_and(|mix| mix.running);
        let is_started = self.host.as_ref().is_some_and(|host| host.start_requested);
        let same_chosen = game.render_endpoint_id.is_some() && game.render_endpoint_id == chat.render_endpoint_id;
        let same_playing = output(AudioBus::Game).is_some() && output(AudioBus::Game) == output(AudioBus::Chat);
        let works = game.enabled && chat.enabled && (is_streaming || (same_chosen && (!is_started || same_playing)));
        (!works).then_some("Set Game and Chat to the same Plays on device, then choose Apply changes.")
    }

    pub fn channel(&self, bus: AudioBus) -> ChannelRow {
        let row = |state, reason: &str| ChannelRow { state, reason: reason.to_owned(), peak: None, destination: NOWHERE.to_owned() };
        let host = match (&self.host, self.connection) {
            (None, _) => return row(Badge::NotConnected.text(), "Audio isn't connected yet."),
            (_, Connection::Lost) => {
                return row(Badge::NotConnected.text(), "The audio engine isn't answering, so this channel's state is unknown.");
            }
            (Some(host), _) => host,
        };
        let status = host.channel(bus);
        let peak = status.and_then(|status| status.path.as_ref()).map(|path| path.output_peak).filter(|peak| peak.is_finite());
        if host.stream_mix.as_ref().is_some_and(|mix| mix.running && mix.sources.iter().any(|source| source.bus == bus)) {
            let reason = "Sent to both your own mix and the stream mix. Use Stream mix to change it.";
            return ChannelRow { peak, destination: "Personal + stream outputs".to_owned(), ..row("Mixing", reason) };
        }
        let Some(status) = status else { return row(ChannelState::Unavailable.name(), "No status for this channel yet.") };
        let destination = status.active_render_id.as_ref().map(|id| {
            let name = host.endpoint(id).map_or(id, |endpoint| &endpoint.name);
            format!("Active: {name}")
        });
        let destination = destination.unwrap_or_else(|| NOWHERE.to_owned());
        ChannelRow { peak, destination, ..row(status.state.name(), &status.reason) }
    }

    /// The outputs that can be switched to now.
    pub fn outputs(&self) -> Vec<DeviceChoice> {
        self.choices(None, |endpoint| !endpoint.is_capture && endpoint.is_active)
    }

    /// The devices a channel can take its sound from: those that are connected, and the one it uses already.
    pub fn sources(&self, bus: AudioBus) -> Vec<DeviceChoice> {
        self.devices(true, self.profile.channels[bus].capture_endpoint_id.as_deref())
    }

    /// The devices a channel can play on: those that are connected, and the one it uses already.
    pub fn destinations(&self, bus: AudioBus) -> Vec<DeviceChoice> {
        self.devices(false, self.profile.channels[bus].render_endpoint_id.as_deref())
    }

    /// Windows keeps every jack it has ever seen. Listing them all would hide the real devices.
    fn devices(&self, is_capture: bool, used: Option<&str>) -> Vec<DeviceChoice> {
        self.choices(used, |endpoint| {
            let is_used = used.is_some_and(|used| used.eq_ignore_ascii_case(&endpoint.id));
            endpoint.is_capture == is_capture && !endpoint.name.to_lowercase().contains("sonar") && (endpoint.is_active || is_used)
        })
    }

    fn choices(&self, used: Option<&str>, wanted: impl Fn(&Endpoint) -> bool) -> Vec<DeviceChoice> {
        let endpoints = self.host.iter().flat_map(|host| &host.endpoints).filter(|endpoint| wanted(endpoint));
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut choices: Vec<DeviceChoice> = endpoints
            .map(|endpoint| {
                let count = seen.entry(&endpoint.name).or_default();
                *count += 1;
                let number = if *count > 1 { format!(" ({count})") } else { String::new() };
                let says_so = endpoint.name.to_lowercase().contains("cable");
                let cable = if endpoint.transport_id.is_some() && !says_so { " (virtual cable)" } else { "" };
                let away = if endpoint.is_active { "" } else { AWAY };
                DeviceChoice {
                    id: endpoint.id.clone(),
                    label: format!("{}{number}{cable}{away}", endpoint.name),
                    short: format!("{}{number}{away}", without_hardware(&endpoint.name)),
                    is_connected: endpoint.is_active,
                }
            })
            .collect();
        let shorts: Vec<String> = choices.iter().map(|choice| choice.short.clone()).collect();
        for choice in &mut choices {
            if shorts.iter().filter(|short| **short == choice.short).count() > 1 {
                choice.short.clone_from(&choice.label);
            }
        }
        if let Some(used) = used.filter(|used| !choices.iter().any(|choice| choice.id.eq_ignore_ascii_case(used))) {
            let name = format!("Saved device{AWAY}");
            choices.push(DeviceChoice { id: used.to_owned(), label: name.clone(), short: name, is_connected: false });
        }
        choices
    }

    /// The output that every playback channel that is on uses, if it is one.
    pub fn shared_output(&self) -> Option<&str> {
        let playing = self.profile.channels.iter().filter(|channel| channel.enabled && channel.bus.is_playback());
        let mut outputs = playing.filter_map(|channel| channel.render_endpoint_id.as_deref());
        let first = outputs.next()?;
        outputs.all(|output| output == first).then_some(first)
    }

    /// `receiving` is the name of the input that apps hear the microphone on, as for [`microphone::describe`].
    pub fn microphone(&self, receiving: Option<&str>) -> MicrophoneStrip {
        let blank = HostSnapshot::default();
        let host = self.host.as_ref().unwrap_or(&blank);
        let path = microphone::describe(host, receiving);
        let is_known = self.host.is_some() && self.connection != Connection::Lost;
        let source = match (&path.source_id, &host.profile.channels[AudioBus::Microphone].capture_endpoint_id) {
            (Some(_), _) => without_hardware(&path.source_name),
            (None, Some(_)) => "Not connected",
            (None, None) => "Not chosen",
        };
        MicrophoneStrip {
            state: is_known.then_some(path.state),
            state_text: if is_known { path.state_text } else { self.badge().text() },
            explanation: if is_known { path.explanation } else { self.status() },
            source: source.to_owned(),
            source_detail: format!("{} · {}", path.source_name, path.source_detail),
            receiving: receiving.map_or("Not set up", without_hardware).to_owned(),
            receiving_detail: receiving.unwrap_or("Not set up").to_owned(),
        }
    }
}

const NOWHERE: &str = "No active destination";
const AWAY: &str = " (not connected)";

/// "Headphones (USB Audio Interface)" is "Headphones".
fn without_hardware(name: &str) -> &str {
    name.split_once(" (").map(|(name, _)| name.trim_end()).filter(|name| !name.is_empty()).unwrap_or(name)
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
