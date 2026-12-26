//! What the app and the audio engine tell each other: the profile a person set up, and what is running now.

use crate::error::{Error, Result};
use crate::json::{numbered, record};
use crate::settings::{DspSettings, chat_mix, within};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::ops::{Index, IndexMut};

numbered! {
    /// The five channels of the mixer.
    pub enum AudioBus {
        Game = 0,
        Chat = 1,
        Media = 2,
        Aux = 3,
        Microphone = 4,
    }
}

impl AudioBus {
    /// Everything except the microphone is something the person listens to.
    pub fn is_playback(self) -> bool {
        self != Self::Microphone
    }
}

/// One item for each channel, in the order of [`AudioBus::ALL`].
#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct PerBus<T>([T; 5]);

/// Something a file lists once for each channel.
pub trait ForBus: Sized {
    fn default_for(bus: AudioBus) -> Self;
    fn bus(&self) -> AudioBus;
}

impl<T> PerBus<T> {
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.0.iter_mut()
    }
}

impl<T: ForBus> Default for PerBus<T> {
    fn default() -> Self {
        Self(AudioBus::ALL.map(T::default_for))
    }
}

impl<T> Index<AudioBus> for PerBus<T> {
    type Output = T;

    fn index(&self, bus: AudioBus) -> &T {
        &self.0[bus as usize]
    }
}

impl<T> IndexMut<AudioBus> for PerBus<T> {
    fn index_mut(&mut self, bus: AudioBus) -> &mut T {
        &mut self.0[bus as usize]
    }
}

impl<'a, T> IntoIterator for &'a PerBus<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Entries that can't be read, or name an unknown channel, are left at their defaults.
impl<'de, T: ForBus + serde::de::DeserializeOwned> Deserialize<'de> for PerBus<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut items = Self::default();
        for value in Vec::<Value>::deserialize(deserializer)? {
            let named = ["Bus", "bus"].iter().any(|name| value.get(name).is_some_and(|bus| AudioBus::deserialize(bus).is_ok()));
            if let (true, Ok(item)) = (named, serde_json::from_value::<T>(value)) {
                let bus = item.bus();
                items[bus] = item;
            }
        }
        Ok(items)
    }
}

record! {
    /// Where a channel's sound comes from, how it is processed and where it goes.
    pub struct ChannelProfile {
        "Bus" bus: AudioBus = AudioBus::Game,
        "Enabled" enabled: bool = false,
        "CaptureEndpointId" capture_endpoint_id: Option<String> = None,
        "RenderEndpointId" render_endpoint_id: Option<String> = None,
        "GainDb" gain_db: f64 = 0.0,
        "Mute" mute: bool = false,
        "Dsp" dsp: DspSettings = DspSettings::default(),
        /// Outputs to use, best first, while the chosen one is away.
        "OutputPriorityIds" output_priority_ids: Vec<String> = Vec::new(),
        /// Outputs that are never used.
        "ExcludedOutputIds" excluded_output_ids: Vec<String> = Vec::new(),
        /// The chosen output comes before the priority list.
        "ManualPin" manual_pin: bool = true,
        /// Go back to a better output as soon as it returns.
        "AutoReturn" auto_return: bool = true,
    }
}

impl ForBus for ChannelProfile {
    fn default_for(bus: AudioBus) -> Self {
        Self { bus, ..Self::default() }
    }

    fn bus(&self) -> AudioBus {
        self.bus
    }
}

record! {
    /// How much of a channel goes into the person's own mix and into the stream's.
    #[derive(Copy)]
    pub struct StreamSend {
        "Bus" bus: AudioBus = AudioBus::Game,
        "PersonalGainDb" personal_gain_db: f64 = 0.0,
        "PersonalMute" personal_mute: bool = false,
        "StreamGainDb" stream_gain_db: f64 = 0.0,
        "StreamMute" stream_mute: bool = false,
    }
}

impl ForBus for StreamSend {
    fn default_for(bus: AudioBus) -> Self {
        // People don't want to hear their own voice.
        Self { bus, personal_mute: bus == AudioBus::Microphone, ..Self::default() }
    }

    fn bus(&self) -> AudioBus {
        self.bus
    }
}

record! {
    pub struct StreamMixProfile {
        "PersonalRenderEndpointId" personal_render_endpoint_id: Option<String> = None,
        "StreamRenderEndpointId" stream_render_endpoint_id: Option<String> = None,
        "Sends" sends: PerBus<StreamSend> = PerBus::default(),
    }
}

record! {
    /// Everything a person set up.
    pub struct AudioProfile {
        "Version" version: u32 = 1,
        "Name" name: String = "Default".to_owned(),
        "MasterGainDb" master_gain_db: f64 = 0.0,
        "MasterMute" master_mute: bool = false,
        /// -1 is all game, 1 is all chat.
        "ChatMix" chat_mix: f64 = 0.0,
        "StreamMix" stream_mix: StreamMixProfile = StreamMixProfile::default(),
        "Channels" channels: PerBus<ChannelProfile> = PerBus::default(),
    }
}

impl AudioProfile {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(Error::invalid("Unsupported audio profile version."));
        }
        if self.name.trim().is_empty() || self.name.encode_utf16().count() > 80 || self.name.chars().any(char::is_control) {
            return Err(Error::invalid("Profile name must contain 1–80 printable characters."));
        }
        within(self.master_gain_db, -80.0, 12.0, "The master level")?;
        chat_mix(self.chat_mix)?;
        let mut sources = HashSet::new();
        for (channel, bus) in self.channels.iter().zip(AudioBus::ALL) {
            if channel.bus != bus {
                return Err(Error::invalid("A profile must contain each of the five buses exactly once."));
            }
            within(channel.gain_db, -80.0, 12.0, "The channel level")?;
            valid_id(channel.capture_endpoint_id.as_deref())?;
            valid_id(channel.render_endpoint_id.as_deref())?;
            if channel.capture_endpoint_id.is_some() && channel.capture_endpoint_id == channel.render_endpoint_id {
                return Err(Error::invalid("A channel's source and output must be different devices."));
            }
            channel.dsp.validate()?;
            valid_ids(&channel.output_priority_ids, 32)?;
            valid_ids(&channel.excluded_output_ids, 64)?;
            if let (true, Some(source)) = (channel.enabled, &channel.capture_endpoint_id)
                && !sources.insert(source)
            {
                return Err(Error::invalid(
                    "Two channels that are on can't use the same source. Choose a different source for one of them.",
                ));
            }
        }
        valid_id(self.stream_mix.personal_render_endpoint_id.as_deref())?;
        valid_id(self.stream_mix.stream_render_endpoint_id.as_deref())?;
        for (send, bus) in self.stream_mix.sends.iter().zip(AudioBus::ALL) {
            if send.bus != bus {
                return Err(Error::invalid("Stream mix must contain each of the five sends exactly once."));
            }
            within(send.personal_gain_db, -80.0, 12.0, "The mix level")?;
            within(send.stream_gain_db, -80.0, 12.0, "The mix level")?;
        }
        Ok(())
    }
}

fn valid_ids(ids: &[String], most: usize) -> Result<()> {
    if ids.len() > most {
        return Err(Error::invalid("Device preference list exceeds its bound."));
    }
    ids.iter().try_for_each(|id| valid_id(Some(id)))?;
    if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err(Error::invalid("Repeated device ID in preference list."));
    }
    Ok(())
}

fn valid_id(id: Option<&str>) -> Result<()> {
    match id {
        Some(id) if id.trim().is_empty() || id.len() > 1024 || id.chars().any(char::is_control) => {
            Err(Error::invalid("Invalid endpoint ID."))
        }
        _ => Ok(()),
    }
}

record! {
    /// A playback or recording device.
    pub struct Endpoint {
        "Id" id: String = String::new(),
        "Name" name: String = String::new(),
        "IsCapture" is_capture: bool = false,
        "IsActive" is_active: bool = false,
        /// The cable this is one end of, where that is known. What goes in one end comes out of the other.
        "TransportId" transport_id: Option<String> = None,
    }
}

numbered! {
    pub enum ChannelState {
        Stopped = 0,
        Running = 1,
        Failed = 2,
        /// It should run, but a device is missing or the route can't be used.
        Unavailable = 3,
    }
}

record! {
    /// How a channel's sound path is doing.
    pub struct PathStatus {
        "Running" running: bool = false,
        "BufferedFrames" buffered_frames: usize = 0,
        "DroppedFrames" dropped_frames: u64 = 0,
        "SilentFrames" silent_frames: u64 = 0,
        "LimitedSamples" limited_samples: u64 = 0,
        "Failure" failure: Option<String> = None,
        /// The level that went to the output just now, 1 being full scale.
        "OutputPeak" output_peak: f32 = 0.0,
    }
}

record! {
    pub struct ChannelStatus {
        "Bus" bus: AudioBus = AudioBus::Game,
        "State" state: ChannelState = ChannelState::Stopped,
        "ActiveCaptureId" active_capture_id: Option<String> = None,
        "ActiveRenderId" active_render_id: Option<String> = None,
        /// Why it is in this state, in a sentence.
        "Reason" reason: String = String::new(),
        /// The level coming in from the source, before any processing. `None` when it isn't measured.
        "Peak" peak: Option<f32> = None,
        "Path" path: Option<PathStatus> = None,
    }
}

record! {
    pub struct QueueStatus {
        "BufferedFrames" buffered_frames: usize = 0,
        "DroppedFrames" dropped_frames: u64 = 0,
        "SilentFrames" silent_frames: u64 = 0,
    }
}

record! {
    pub struct StreamSourceStatus {
        "Bus" bus: AudioBus = AudioBus::Game,
        "CaptureEndpointId" capture_endpoint_id: String = String::new(),
        "ProcessedFrames" processed_frames: u64 = 0,
        "Personal" personal: QueueStatus = QueueStatus::default(),
        "Stream" stream: QueueStatus = QueueStatus::default(),
    }
}

record! {
    pub struct StreamMixStatus {
        "Running" running: bool = false,
        "Failure" failure: Option<String> = None,
        "PersonalRenderEndpointId" personal_render_endpoint_id: String = String::new(),
        "StreamRenderEndpointId" stream_render_endpoint_id: String = String::new(),
        "PersonalPeak" personal_peak: f32 = 0.0,
        "StreamPeak" stream_peak: f32 = 0.0,
        "PersonalLimitedSamples" personal_limited_samples: u64 = 0,
        "StreamLimitedSamples" stream_limited_samples: u64 = 0,
        "Sources" sources: Vec<StreamSourceStatus> = Vec::new(),
    }
}

record! {
    /// A microphone test: levels only, for each hardware input. The sound itself is never kept or played.
    pub struct MicrophoneTest {
        "EndpointId" endpoint_id: String = String::new(),
        "Running" running: bool = false,
        "SampleRate" sample_rate: u32 = 0,
        "Channels" channels: usize = 0,
        "Frames" frames: u64 = 0,
        "Peaks" peaks: Vec<f32> = Vec::new(),
        "Rms" rms: Vec<f32> = Vec::new(),
        "Error" error: Option<String> = None,
    }
}

record! {
    /// Everything the app shows about the engine.
    pub struct HostSnapshot {
        /// Sound is really flowing somewhere.
        "Running" running: bool = false,
        /// The person started audio, even if every device is away right now.
        "StartRequested" start_requested: bool = false,
        "Profile" profile: AudioProfile = AudioProfile::default(),
        "Channels" channels: Vec<ChannelStatus> = Vec::new(),
        "Endpoints" endpoints: Vec<Endpoint> = Vec::new(),
        "LastError" last_error: Option<String> = None,
        "StreamMix" stream_mix: Option<StreamMixStatus> = None,
        "MicrophoneTest" microphone_test: Option<MicrophoneTest> = None,
    }
}

impl HostSnapshot {
    pub fn channel(&self, bus: AudioBus) -> Option<&ChannelStatus> {
        self.channels.iter().find(|channel| channel.bus == bus)
    }

    pub fn endpoint(&self, id: &str) -> Option<&Endpoint> {
        self.endpoints.iter().find(|endpoint| endpoint.id == id)
    }
}
