//! The personal and stream mix: every enabled channel captured once and sent to both outputs at its own levels.

use super::mixer::{Mixer, SILENT_BALANCE, balance, balance_db, is_sonar, same_transport};
use super::models::{AudioBus, AudioProfile, ChannelProfile, Endpoint, HostSnapshot, QueueStatus, StreamMixStatus, StreamSourceStatus};
use crate::error::{Error, ErrorKind, Result};
use crate::graph::{self, Failure, Graph, Level, OutputSpec, SourceSpec};
use crate::settings::DspSettings;

const CEILING: f64 = 0.98;
/// How often a device that only changed its format is opened again.
const QUICK_RETRIES: u32 = 3;

#[derive(Default)]
pub(super) struct StreamMix {
    running: Option<Running>,
    /// How it ended, when a device failed. Kept until the person stops audio.
    pub last_failure: Option<StreamMixStatus>,
    /// A device never closed.
    pub stuck: bool,
    quick_retries: u32,
}

struct Running {
    graph: Graph,
    sources: Vec<(AudioBus, String)>,
    personal: String,
    stream: String,
    profile: AudioProfile,
}

impl StreamMix {
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Running, or failed and not yet stopped by the person.
    pub fn is_used(&self) -> bool {
        self.is_running() || self.last_failure.is_some()
    }

    pub fn failure(&self) -> Option<Failure> {
        self.running.as_ref()?.graph.failure()
    }

    pub fn status(&self) -> Option<StreamMixStatus> {
        self.running.as_ref().map(Running::status).or_else(|| self.last_failure.clone())
    }
}

impl Running {
    fn status(&self) -> StreamMixStatus {
        let status = self.graph.status();
        let queue = |queue: &graph::QueueStatus| QueueStatus {
            buffered_frames: queue.buffered,
            dropped_frames: queue.dropped,
            silent_frames: queue.silent,
        };
        let sources = self.sources.iter().zip(&status.sources).map(|((bus, capture), source)| StreamSourceStatus {
            bus: *bus,
            capture_endpoint_id: capture.clone(),
            processed_frames: source.frames,
            personal: queue(&source.queues[0]),
            stream: queue(&source.queues[1]),
        });
        StreamMixStatus {
            running: status.failure.is_none(),
            failure: status.failure.as_ref().map(|failure| failure.error.to_string()),
            personal_render_endpoint_id: self.personal.clone(),
            stream_render_endpoint_id: self.stream.clone(),
            personal_peak: status.outputs[0].peak,
            stream_peak: status.outputs[1].peak,
            personal_limited_samples: status.outputs[0].limited,
            stream_limited_samples: status.outputs[1].limited,
            sources: sources.collect(),
        }
    }
}

struct Plan {
    sources: Vec<(AudioBus, SourceSpec)>,
    personal: String,
    stream: String,
}

impl Mixer {
    pub fn start_stream(&mut self) -> Result<HostSnapshot> {
        if self.running || self.has_paths() || self.stream.is_used() {
            return Err(Error::busy("Stop the current audio mode before starting the personal / stream mix."));
        }
        if self.is_stuck() {
            return Err(Error::busy("Audio resources did not confirm shutdown. Restart the audio host before opening another mode."));
        }
        self.endpoints = self.devices.endpoints(false)?;
        // Checked before a running microphone test is stopped for it.
        self.plan(&self.profile)?;
        self.stop_test();
        self.last_error = None;
        self.stream.quick_retries = 0;
        self.open_stream().map_err(|failure| failure.error)?;
        Ok(self.snapshot())
    }

    fn open_stream(&mut self) -> Result<(), Failure> {
        let Plan { sources, personal, stream } = self.plan(&self.profile)?;
        let output = |render: &String| OutputSpec { render: render.clone(), ceiling: CEILING };
        let (buses, sources): (Vec<_>, Vec<_>) = sources.into_iter().unzip();
        let outputs = [output(&personal), output(&stream)];
        let mut graph = Graph::open(&*self.devices, &sources, &outputs, self.failed.clone())?;
        graph.start()?;
        if let Some(failure) = graph.failure() {
            return Err(failure);
        }
        let sources = buses.into_iter().zip(sources.into_iter().map(|source| source.capture)).collect();
        self.stream.running = Some(Running { graph, sources, personal, stream, profile: self.profile.clone() });
        Ok(())
    }

    fn plan(&self, profile: &AudioProfile) -> Result<Plan> {
        let device = |id: &Option<String>, is_capture| {
            self.endpoints
                .iter()
                .find(|endpoint| Some(&endpoint.id) == id.as_ref() && endpoint.is_capture == is_capture && endpoint.is_active)
        };
        let mix = &profile.stream_mix;
        let outputs = (device(&mix.personal_render_endpoint_id, false), device(&mix.stream_render_endpoint_id, false));
        let (Some(personal), Some(stream)) = outputs else {
            return Err(Error::invalid("Choose two available render destinations for personal and stream output."));
        };
        if personal.id == stream.id || same_transport(Some(personal), Some(stream)) {
            return Err(Error::invalid("Personal and stream outputs must be independent destinations, not two pins of one cable."));
        }
        let mut sources: Vec<(AudioBus, SourceSpec)> = Vec::new();
        let mut captures: Vec<&Endpoint> = Vec::new();
        for channel in profile.channels.iter().filter(|channel| channel.enabled) {
            let problem = |text: &str| Error::invalid(format!("{}: {text}", channel.bus.name()));
            let capture = device(&channel.capture_endpoint_id, true).ok_or_else(|| problem("choose an available capture input."))?;
            if captures.iter().any(|other| same_transport(Some(other), Some(capture))) {
                return Err(Error::invalid("Enabled sources must use separate virtual transports, not aliases of one cable."));
            }
            if [capture, personal, stream].into_iter().any(is_sonar) {
                return Err(Error::invalid("Sonar endpoints are excluded from the independent stream mix."));
            }
            if channel.excluded_output_ids.iter().any(|excluded| *excluded == personal.id || *excluded == stream.id) {
                return Err(problem("a selected mix output is excluded in device preferences."));
            }
            if [personal, stream].into_iter().any(|output| same_transport(Some(capture), Some(output))) {
                return Err(problem("a mix output feeds its own capture transport. Feedback route rejected."));
            }
            captures.push(capture);
            let levels = levels(profile, channel.bus).to_vec();
            sources.push((channel.bus, SourceSpec { capture: capture.id.clone(), dsp: settings(channel), levels }));
        }
        if sources.is_empty() {
            return Err(Error::invalid("Enable at least one capture source in Soltex channels before starting stream mix."));
        }
        Ok(Plan { sources, personal: personal.id.clone(), stream: stream.id.clone() })
    }

    /// While the stream mix runs, only levels and processing can change.
    pub(super) fn check_stream_change(&self, profile: &AudioProfile) -> Result<()> {
        if !self.stream.is_running() {
            return Ok(());
        }
        let route = |profile: &AudioProfile| {
            let source = |channel: &ChannelProfile| channel.enabled.then(|| channel.capture_endpoint_id.clone());
            let mix = &profile.stream_mix;
            let outputs = (mix.personal_render_endpoint_id.clone(), mix.stream_render_endpoint_id.clone());
            (outputs, profile.channels.iter().map(source).collect::<Vec<_>>())
        };
        if route(profile) != route(&self.profile) {
            return Err(Error::busy(
                "Stop stream mix before changing its capture sources or output devices. Gain, mute and processing can be edited live.",
            ));
        }
        self.plan(profile).map(drop)
    }

    pub(super) fn update_stream(&mut self) {
        let Some(running) = &mut self.stream.running else { return };
        if let Some(failure) = running.graph.failure() {
            let status = StreamMixStatus { running: false, ..running.status() };
            self.stop_stream();
            let retry = failure.error.kind() == ErrorKind::DeviceChanged && self.stream.quick_retries < QUICK_RETRIES && !self.stream.stuck;
            if retry {
                self.stream.quick_retries += 1;
                if self.open_stream().is_ok() {
                    return;
                }
            }
            self.stream.last_failure = Some(status);
            return;
        }
        self.stream.quick_retries = 0;
        if running.profile == self.profile {
            return;
        }
        for (index, (bus, _)) in running.sources.iter().enumerate() {
            let updated = running.graph.update_source(index, &settings(&self.profile.channels[*bus]), &levels(&self.profile, *bus));
            if let Err(error) = updated {
                self.last_error = Some(format!("{}: {error}", bus.name()));
            }
        }
        running.profile = self.profile.clone();
    }

    pub(super) fn stop_stream(&mut self) {
        let Some(running) = self.stream.running.take() else { return };
        if let Err(error) = running.graph.close() {
            self.stream.stuck = true;
            self.last_error = Some(format!("Stream mix did not confirm shutdown: {error}"));
        }
    }
}

fn settings(channel: &ChannelProfile) -> DspSettings {
    DspSettings {
        gain_db: (channel.dsp.gain_db + channel.gain_db).clamp(-80.0, 24.0),
        mute: channel.dsp.mute || channel.mute,
        ..channel.dsp
    }
}

/// What goes to the person's own mix and to the stream's. The master level and the balance are the person's own.
pub(super) fn levels(profile: &AudioProfile, bus: AudioBus) -> [Level; 2] {
    let send = &profile.stream_mix.sends[bus];
    let balanced = profile.channels[AudioBus::Game].enabled && profile.channels[AudioBus::Chat].enabled;
    let balance = if balanced { balance(profile, bus) } else { 1.0 };
    let (master, master_mute) = if bus.is_playback() { (profile.master_gain_db, profile.master_mute) } else { (0.0, false) };
    let personal = Level {
        gain_db: (send.personal_gain_db + master + balance_db(balance)).clamp(-80.0, 12.0),
        mute: send.personal_mute || master_mute || balance < SILENT_BALANCE,
    };
    [personal, Level { gain_db: send.stream_gain_db, mute: send.stream_mute }]
}
