//! The microphone's named sounds, its setup, and its path in words. Pure data: nothing here opens a device.

use crate::error::{Error, Result};
use crate::host::{AudioBus, ChannelProfile, ChannelState, Endpoint, HostSnapshot};
use crate::settings::{
    Bands, CompressorSettings, DEFAULT_Q, DspSettings, EqBand, ExpanderSettings, FilterType, GateSettings, LimiterSettings, NeuralSettings,
    SuppressorSettings, flat_bands,
};

/// Named starting points for the microphone's processing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sound {
    Natural,
    Broadcast,
    NoisyRoom,
    Clean,
    /// The settings match none of the others.
    Custom,
}

/// The sounds to choose from, best first.
pub const SOUNDS: [Sound; 4] = [Sound::Natural, Sound::Broadcast, Sound::NoisyRoom, Sound::Clean];

impl Sound {
    pub fn title(self) -> &'static str {
        match self {
            Self::Natural => "Natural voice",
            Self::Broadcast => "Broadcast",
            Self::NoisyRoom => "Noisy room",
            Self::Clean => "Clean (no processing)",
            Self::Custom => "Custom (keep my settings)",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Natural => "Removes rumble below 80 Hz and evens out loud and soft words. A good default for most microphones.",
            Self::Broadcast => {
                "For dynamic microphones: low cut, a little less boom, more clarity, firmer leveling and a gentle gate between words."
            }
            Self::NoisyRoom => {
                "Natural voice plus AI noise removal: keyboards, fans, hum and room noise drop away while you talk. Adds about 30 ms."
            }
            Self::Clean => "Your microphone exactly as the interface delivers it, with only a clipping guard.",
            Self::Custom => "Your own adjustments from Adjust sound. Choosing a preset replaces them.",
        }
    }

    /// `current` with this sound's processing. The input, level and mute stay as they are.
    ///
    /// The sounds that turn quiet words up also turn the limiter on, so loud words are turned down instead of clipped.
    pub fn apply(self, current: &DspSettings) -> DspSettings {
        let clean = DspSettings {
            input_channel: current.input_channel,
            gain_db: current.gain_db,
            mute: current.mute,
            gain_smoothing_ms: current.gain_smoothing_ms,
            headroom_db: 0.0,
            output_ceiling: 0.98,
            ..DspSettings::default()
        };
        let natural = DspSettings {
            headroom_db: -3.0,
            output_ceiling: 0.89,
            bands: Bands(low_cut()),
            compressor: CompressorSettings {
                enabled: true,
                threshold_db: -24.0,
                ratio: 3.0,
                attack_ms: 10.0,
                release_ms: 150.0,
                makeup_db: 6.0,
            },
            limiter: LimiterSettings { enabled: true, ..LimiterSettings::default() },
            ..clean
        };
        match self {
            Self::Clean => clean,
            Self::Natural => natural,
            Self::NoisyRoom => {
                DspSettings { neural_noise_removal: NeuralSettings { enabled: true, ..NeuralSettings::default() }, ..natural }
            }
            Self::Broadcast => {
                let mut bands = low_cut();
                bands[3] = EqBand::new(FilterType::Peak, 300.0, -2.0, 1.0);
                bands[7] = EqBand::new(FilterType::Peak, 4000.0, 3.0, 0.9);
                bands[9] = EqBand::new(FilterType::HighShelf, 10_000.0, 2.0, DEFAULT_Q);
                DspSettings {
                    headroom_db: -6.0,
                    bands: Bands(bands),
                    compressor: CompressorSettings {
                        enabled: true,
                        threshold_db: -26.0,
                        ratio: 4.0,
                        attack_ms: 8.0,
                        release_ms: 120.0,
                        makeup_db: 9.0,
                    },
                    gate: GateSettings {
                        enabled: true,
                        threshold_db: -55.0,
                        hysteresis_db: 6.0,
                        attack_ms: 3.0,
                        hold_ms: 120.0,
                        release_ms: 150.0,
                        closed_gain_db: -24.0,
                    },
                    ..natural
                }
            }
            Self::Custom => *current,
        }
    }

    /// Which sound the settings are, whatever their input, level and mute.
    pub fn of(settings: &DspSettings) -> Self {
        let matches = |sound: &DspSettings| same_sound(sound, settings);
        let known = SOUNDS.into_iter().find(|sound| matches(&sound.apply(settings)));
        known.unwrap_or(if matches(&older_noisy_room(settings)) { Self::NoisyRoom } else { Self::Custom })
    }
}

/// Whether two settings sound the same. The limiter is left out: it only acts above the ceiling, and sounds saved before
/// there was one are still the sounds they were.
pub fn same_sound(one: &DspSettings, other: &DspSettings) -> bool {
    let comparable = |settings: &DspSettings| {
        let blank = DspSettings::default();
        DspSettings {
            input_channel: blank.input_channel,
            gain_db: blank.gain_db,
            mute: blank.mute,
            gain_smoothing_ms: blank.gain_smoothing_ms,
            limiter: blank.limiter,
            ..*settings
        }
    };
    comparable(one) == comparable(other)
}

fn low_cut() -> [EqBand; crate::settings::BAND_COUNT] {
    let mut bands = flat_bands();
    bands[0] = EqBand::new(FilterType::HighPass, 80.0, 0.0, DEFAULT_Q);
    bands
}

/// What "Noisy room" used to be. A saved one is recognised and stays as it is.
fn older_noisy_room(current: &DspSettings) -> DspSettings {
    DspSettings {
        noise_suppression: SuppressorSettings { enabled: true, noise_floor_db: -50.0, reduction_db: 15.0, ..SuppressorSettings::default() },
        noise_attenuation: ExpanderSettings {
            enabled: true,
            threshold_db: -48.0,
            ratio: 2.0,
            maximum_attenuation_db: 18.0,
            ..ExpanderSettings::default()
        },
        ..Sound::Natural.apply(current)
    }
}

/// Shown in place of the destinations when there are none.
pub const NO_CABLE: &str = "No virtual cable is installed, so other apps have nothing to pick as your processed microphone. Install a virtual cable such as VB-CABLE, then come back.";

/// What a person chose in the microphone setup.
#[derive(Clone, PartialEq, Debug)]
pub struct Setup {
    pub microphone: Option<String>,
    /// One hardware input (from 0), or `None` for all of them.
    pub input: Option<u8>,
    pub destination: Option<String>,
    pub sound: Sound,
}

impl Setup {
    /// The microphone channel to save, or what is missing.
    pub fn build(&self, current: &ChannelProfile, endpoints: &[Endpoint]) -> Result<ChannelProfile> {
        let chosen = |id: &Option<String>, missing: &str| id.clone().filter(|id| !id.is_empty()).ok_or_else(|| Error::invalid(missing));
        let microphone = chosen(&self.microphone, "Choose your microphone.")?;
        let destination = chosen(&self.destination, "Choose where to send your voice.")?;
        if self.input.is_some_and(|input| input > 7) {
            return Err(Error::invalid("Choose input 1 or input 2, or all inputs."));
        }
        let cable_of = |id: &str, is_capture: bool| {
            endpoints.iter().find(|endpoint| endpoint.id == id && endpoint.is_capture == is_capture)?.transport_id.as_deref()
        };
        if cable_of(&microphone, true).is_some_and(|cable| cable_of(&destination, false) == Some(cable)) {
            return Err(Error::invalid(
                "That microphone and destination are the two ends of one cable, which would feed your voice back into itself. Choose your physical microphone.",
            ));
        }
        // Someone who only changes the device keeps the sound exactly as it was saved.
        let keep = current.enabled && self.sound == Sound::of(&current.dsp);
        let dsp = if keep { current.dsp } else { self.sound.apply(&current.dsp) };
        Ok(ChannelProfile {
            bus: AudioBus::Microphone,
            enabled: true,
            capture_endpoint_id: Some(microphone),
            render_endpoint_id: Some(destination),
            manual_pin: true,
            dsp: DspSettings { input_channel: self.input, ..dsp },
            ..current.clone()
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathState {
    NotSetUp,
    Stopped,
    Starting,
    Running,
    Muted,
    Problem,
}

/// The microphone's way from the device through the processing to the input other apps pick, in words.
#[derive(Clone, PartialEq, Debug)]
pub struct MicrophonePath {
    pub state: PathState,
    pub state_text: &'static str,
    pub explanation: String,
    /// The microphone, while it is connected. Only then it can be tested.
    pub source_id: Option<String>,
    pub source_name: String,
    pub source_detail: String,
    /// The hardware input in use, or `None` for all of them.
    pub input: Option<u8>,
    pub processing: Vec<String>,
    pub destination_available: bool,
    pub destination_name: String,
    pub receiving_detail: &'static str,
    pub input_peak: Option<f32>,
    pub output_peak: Option<f32>,
}

/// Where the voice goes: the output in use, otherwise the chosen one while it is connected.
pub fn destination(snapshot: &HostSnapshot) -> Option<&Endpoint> {
    let active = snapshot.channel(AudioBus::Microphone).and_then(|status| status.active_render_id.as_ref());
    connected(snapshot, active.or(snapshot.profile.channels[AudioBus::Microphone].render_endpoint_id.as_ref()), false)
}

fn connected<'a>(snapshot: &'a HostSnapshot, id: Option<&String>, is_capture: bool) -> Option<&'a Endpoint> {
    snapshot.endpoint(id?).filter(|endpoint| endpoint.is_active && endpoint.is_capture == is_capture)
}

/// Describes what the engine reported. `receiving` is the name of the input that apps hear the [`destination`] on, if it is
/// a cable.
pub fn describe(snapshot: &HostSnapshot, receiving: Option<&str>) -> MicrophonePath {
    let channel = &snapshot.profile.channels[AudioBus::Microphone];
    let status = snapshot.channel(AudioBus::Microphone);
    let source = connected(snapshot, channel.capture_endpoint_id.as_ref(), true);
    let destination = destination(snapshot);
    let (state, state_text, explanation) = classify(snapshot, source, destination, receiving);
    let name = |endpoint: Option<&Endpoint>, id: &Option<String>, unset: &str, away: &str| {
        endpoint.map_or_else(|| if id.is_none() { unset } else { away }.to_owned(), |endpoint| endpoint.name.clone())
    };
    MicrophonePath {
        state,
        state_text,
        explanation,
        source_id: source.map(|source| source.id.clone()),
        source_name: name(source, &channel.capture_endpoint_id, "No microphone chosen", "Microphone not connected"),
        source_detail: match channel.dsp.input_channel {
            Some(input) => format!("Input {} only, sent to both sides", u32::from(input) + 1),
            None if source.is_none() => "Plug it in or choose another input".to_owned(),
            None => "All inputs of this device".to_owned(),
        },
        input: channel.dsp.input_channel,
        processing: processing(channel),
        destination_available: destination.is_some(),
        destination_name: name(destination, &channel.render_endpoint_id, "No destination chosen", "Destination not available"),
        receiving_detail: match (receiving, destination) {
            (Some(_), _) => {
                "Use everywhere makes it the Windows default; apps with their own microphone choice, such as Discord, pick it there"
            }
            (None, None) => "Pick a virtual cable as the destination",
            (None, Some(_)) => {
                "This destination is a speaker or headset, so apps cannot pick it as a microphone. Choose a virtual cable to use your voice in other apps."
            }
        },
        input_peak: status.and_then(|status| status.peak),
        output_peak: status.and_then(|status| status.path.as_ref()).map(|path| path.output_peak),
    }
}

fn classify(
    snapshot: &HostSnapshot,
    source: Option<&Endpoint>,
    destination: Option<&Endpoint>,
    receiving: Option<&str>,
) -> (PathState, &'static str, String) {
    let channel = &snapshot.profile.channels[AudioBus::Microphone];
    let apps = receiving.map_or_else(String::new, |input| format!(" Apps hear you on “{input}”."));
    let is = |state, text, explanation: &str| (state, text, explanation.to_owned());
    if !channel.enabled || channel.capture_endpoint_id.is_none() || channel.render_endpoint_id.is_none() {
        return is(PathState::NotSetUp, "Not set up", "Choose your microphone and where its processed sound should go.");
    }
    if source.is_none() {
        let text = "The chosen microphone is not connected or is disabled in Windows. Your setup is kept and resumes when it returns.";
        return is(PathState::Problem, "Microphone missing", text);
    }
    if destination.is_none() {
        let text = "The chosen destination is not available. If it is a virtual cable, check that the cable driver is still installed.";
        return is(PathState::Problem, "Destination missing", text);
    }
    if snapshot.stream_mix.as_ref().is_some_and(|mix| mix.running) {
        let text = "The stream mix is using audio. Stop it and start normal audio to use this microphone path.";
        return is(PathState::Stopped, "Stream mix is on", text);
    }
    if !snapshot.start_requested {
        let text = match receiving {
            None => "Audio is stopped, so nothing reaches the destination. Start audio to send your voice.".to_owned(),
            Some(input) => format!("Audio is stopped, so apps listening to “{input}” hear silence. Start audio to send your voice."),
        };
        return (PathState::Stopped, "Stopped", text);
    }
    let Some(status) = snapshot.channel(AudioBus::Microphone) else {
        return is(PathState::Starting, "Waiting", "Waiting for audio to open the microphone.");
    };
    match status.state {
        ChannelState::Failed => {
            let failure = status.path.as_ref().and_then(|path| path.failure.as_ref());
            (PathState::Problem, "Stopped by an error", failure.unwrap_or(&status.reason).clone())
        }
        ChannelState::Stopped | ChannelState::Unavailable => (PathState::Starting, "Waiting", status.reason.clone()),
        ChannelState::Running if channel.mute || channel.dsp.mute || channel.gain_db <= -80.0 => {
            (PathState::Muted, "Muted", format!("The path is open but muted, so apps receive silence.{apps}"))
        }
        ChannelState::Running => (PathState::Running, "Running", format!("Your processed voice is being sent now.{apps}")),
    }
}

/// The steps a channel's sound goes through, each named for what it does.
pub fn processing(channel: &ChannelProfile) -> Vec<String> {
    let dsp = &channel.dsp;
    let mut steps = Vec::new();
    let gain = dsp.gain_db + channel.gain_db;
    if gain.abs() >= 0.05 {
        steps.push(format!("Gain {}", decibels(gain)));
    }
    let named = |enabled: bool, name: &str| enabled.then(|| name.to_owned());
    steps.extend(named(dsp.gate.enabled, "Noise gate"));
    steps.extend(named(dsp.noise_attenuation.enabled, "Quiet-noise reduction"));
    steps.extend(named(dsp.neural_noise_removal.enabled, "AI noise removal"));
    steps.extend(named(dsp.noise_suppression.enabled, "Background noise suppression"));
    if !dsp.eq_bypass {
        let (cuts, others): (Vec<&EqBand>, Vec<&EqBand>) =
            dsp.bands.iter().filter(|band| !band.bypass).partition(|band| band.kind == FilterType::HighPass);
        steps.extend(cuts.iter().map(|cut| format!("Low cut at {:.0} Hz", cut.frequency_hz)));
        let shapes = |band: &&EqBand| band.gain_db.abs() >= 0.05 || matches!(band.kind, FilterType::LowPass | FilterType::Notch);
        steps.extend(named(others.iter().any(shapes), "Equalizer"));
    }
    steps.extend(named(dsp.compressor.enabled, "Compressor"));
    steps.extend(named(dsp.stereo.enabled, "Stereo image"));
    // Without the limiter the ceiling clips, so it isn't called one.
    let ceiling = if dsp.limiter.enabled { "Safety limiter at" } else { "Clipping guard at" };
    steps.push(format!("{ceiling} {}", decibels(20.0 * dsp.output_ceiling.clamp(0.01, 1.0).log10())));
    steps
}

/// "+3 dB", "−1.5 dB", "0 dB".
fn decibels(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    let sign = if rounded > 0.0 {
        "+"
    } else if rounded < 0.0 {
        "−"
    } else {
        ""
    };
    format!("{sign}{} dB", rounded.abs())
}

#[cfg(test)]
#[path = "microphone_tests.rs"]
mod tests;
