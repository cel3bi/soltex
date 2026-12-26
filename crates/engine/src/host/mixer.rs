//! Owns every open device: decides which paths should run, opens and replaces them, and says why one doesn't.

use super::models::{
    AudioBus, AudioProfile, ChannelProfile, ChannelState, ChannelStatus, Endpoint, HostSnapshot, MicrophoneTest, PathStatus,
};
use super::probe::Probe;
use super::store::{load_profile, save_profile};
use super::stream::StreamMix;
use crate::devices::Devices;
use crate::error::{Error, ErrorKind, Result};
use crate::graph::{Failure, Graph, Level, OutputSpec, SourceSpec};
use crate::resample::Clock;
use crate::settings::{DspSettings, chat_mix};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const SECOND: u64 = 1_000_000_000;
/// How long a device that didn't open is left alone.
const BACK_OFF: u64 = 5 * SECOND;
/// How often a device that only changed its format is tried again at once.
const QUICK_RETRIES: u32 = 3;
const TEST_LENGTH: u64 = 15 * SECOND;
/// With audio stopped and nobody asking for this long, device changes are no longer watched.
const OBSERVATION_IDLE: u64 = 30 * SECOND;

const SELECTED: &str = "Selected destination.";
const UPDATE_FAILED: &str = "Channel update failed: ";
const FALLBACK: &str = "Using an eligible fallback destination.";

pub(super) struct Mixer {
    pub(super) devices: Box<dyn Devices>,
    pub(super) clock: Arc<dyn Clock>,
    /// Told when a device stops by itself, from its own thread.
    pub(super) failed: Arc<dyn Fn() + Send + Sync>,
    profile_path: Option<PathBuf>,
    pub(super) profile: AudioProfile,
    pub(super) endpoints: Vec<Endpoint>,
    channels: [Channel; 5],
    /// Until when a channel leaves a device alone.
    open_failures: HashMap<(AudioBus, String), u64>,
    pub(super) running: bool,
    pub(super) stream: StreamMix,
    test: Option<(Probe, u64)>,
    last_test: Option<MicrophoneTest>,
    last_request: u64,
    observing: bool,
    pub(super) last_error: Option<String>,
    device_error: Option<String>,
    profile_error: Option<String>,
}

#[derive(Default)]
struct Channel {
    path: Option<Path>,
    reason: Option<String>,
    /// A device of an earlier path never closed.
    stuck: bool,
    quick_retries: u32,
}

struct Path {
    capture: String,
    render: String,
    graph: Graph,
    settings: DspSettings,
}

impl Mixer {
    pub fn new(devices: Box<dyn Devices>, profile_path: Option<PathBuf>, failed: Arc<dyn Fn() + Send + Sync>) -> Self {
        let clock = devices.clock();
        let mut mixer = Self {
            devices,
            last_request: clock.now(),
            clock,
            failed,
            profile: AudioProfile::default(),
            endpoints: Vec::new(),
            channels: Default::default(),
            open_failures: HashMap::new(),
            running: false,
            stream: StreamMix::default(),
            test: None,
            last_test: None,
            observing: true,
            last_error: None,
            device_error: None,
            profile_error: None,
            profile_path,
        };
        match mixer.profile_path.as_deref().map(load_profile) {
            Some(Ok(Some(profile))) => mixer.profile = profile,
            Some(Err(error)) => mixer.profile_error = Some(format!("Saved profile was not loaded: {error}")),
            _ => {}
        }
        mixer
    }

    pub fn read(&mut self) -> HostSnapshot {
        self.tick();
        self.snapshot()
    }

    pub fn start(&mut self) -> Result<HostSnapshot> {
        if self.stream.is_used() {
            return Err(Error::busy("Stop stream mix before starting normal channels."));
        }
        if self.is_stuck() {
            return Err(Error::busy("Restart the audio host before opening audio; previous resources did not confirm shutdown."));
        }
        self.last_error = None;
        self.running = true;
        self.forget_failures();
        self.tick();
        Ok(self.snapshot())
    }

    pub fn stop(&mut self) -> HostSnapshot {
        self.last_error = None;
        self.running = false;
        self.stop_all();
        self.snapshot()
    }

    pub fn apply(&mut self, profile: AudioProfile) -> Result<HostSnapshot> {
        profile.validate()?;
        self.check_stream_change(&profile)?;
        // Saved before any stream changes, so a failed save changes nothing.
        if let Some(path) = &self.profile_path {
            save_profile(path, &profile)?;
        }
        let output = |profile: &AudioProfile, bus| profile.channels[bus].render_endpoint_id.clone();
        let chosen: Vec<_> = AudioBus::ALL.into_iter().filter(|bus| output(&profile, *bus) != output(&self.profile, *bus)).collect();
        (self.last_error, self.profile_error) = (None, None);
        self.profile = profile;
        self.forget_failures();
        self.tick_with(&chosen);
        Ok(self.snapshot())
    }

    pub fn start_test(&mut self, endpoint: &str) -> Result<HostSnapshot> {
        let in_use = self.channels.iter().filter_map(|channel| channel.path.as_ref()).any(|path| path.capture == endpoint);
        if in_use || self.stream.is_running() {
            return Err(Error::busy("Stop audio before testing this capture input; its active stream already owns the source."));
        }
        self.endpoints = self.devices.endpoints(false)?;
        let input = self.endpoints.iter().find(|input| input.id == endpoint && input.is_capture && input.is_active);
        let input = input.ok_or_else(|| Error::invalid("The selected capture input is unavailable."))?;
        if is_sonar(input) {
            return Err(Error::invalid("Choose the physical microphone input, not Sonar."));
        }
        self.stop_test();
        if self.channels[AudioBus::Microphone as usize].stuck {
            return Err(Error::busy(
                "Restart the audio host before testing again; the previous microphone resource did not confirm shutdown.",
            ));
        }
        self.last_error = None;
        self.test = Some((Probe::start(&*self.devices, endpoint)?, self.clock.now() + TEST_LENGTH));
        Ok(self.snapshot())
    }

    pub fn stop_test(&mut self) -> HostSnapshot {
        if let Some((mut probe, _)) = self.test.take() {
            self.last_test = Some(MicrophoneTest { running: false, ..probe.status() });
            if let Err(error) = probe.stop() {
                self.channels[AudioBus::Microphone as usize].stuck = true;
                self.last_error = Some(format!("Microphone test did not confirm shutdown: {error}"));
            }
        }
        self.snapshot()
    }

    /// Something is open or should be, so devices and levels need watching.
    pub fn is_active(&self) -> bool {
        self.running || self.stream.is_used() || self.test.is_some() || self.channels.iter().any(|channel| channel.path.is_some())
    }

    pub fn is_observing(&self) -> bool {
        self.observing
    }

    /// The regular look at the devices, when nobody asked for anything.
    pub fn poll(&mut self) {
        if !self.observing || self.is_active() || self.clock.now().saturating_sub(self.last_request) < OBSERVATION_IDLE {
            self.tick();
            return;
        }
        match self.devices.set_observing(false) {
            Ok(()) => self.observing = false,
            Err(error) => {
                self.last_error = Some(format!("Device observation could not pause: {error}"));
                self.last_request = self.clock.now();
            }
        }
    }

    /// Called before every request.
    pub fn resume(&mut self) -> Result<()> {
        self.last_request = self.clock.now();
        if !self.observing {
            self.devices.set_observing(true)?;
            self.observing = true;
        }
        Ok(())
    }

    /// Fades everything out and closes it. Fails when a driver doesn't let go of a device.
    pub fn close(mut self) -> Result<()> {
        self.stop_all();
        if self.is_stuck() {
            return Err(Error::device("One or more audio resources did not confirm clean shutdown."));
        }
        Ok(())
    }

    pub(super) fn is_stuck(&self) -> bool {
        self.stream.stuck || self.channels.iter().any(|channel| channel.stuck)
    }

    pub(super) fn has_paths(&self) -> bool {
        self.channels.iter().any(|channel| channel.path.is_some())
    }

    fn forget_failures(&mut self) {
        self.open_failures.clear();
        self.channels.iter_mut().for_each(|channel| channel.quick_retries = 0);
    }

    pub fn tick(&mut self) {
        self.tick_with(&[]);
    }

    /// `chosen` are the channels whose output the person has just picked.
    fn tick_with(&mut self, chosen: &[AudioBus]) {
        if self.test.as_ref().is_some_and(|(probe, end)| self.clock.now() >= *end || !probe.status().running) {
            self.stop_test();
        }
        // A device that stopped by itself was probably unplugged or changed just now, before Windows told anyone.
        let lost =
            self.stream.failure().is_some() || self.channels.iter().filter_map(|c| c.path.as_ref()).any(|p| p.graph.failure().is_some());
        let observed = self.devices.endpoints(lost);
        self.device_error = observed.as_ref().err().map(|error| format!("Device observation failed: {error}"));
        if let Ok(endpoints) = observed {
            self.endpoints = endpoints;
        }
        // A broken stream mix is taken down even when the devices can't be listed.
        self.update_stream();
        if self.running && self.device_error.is_none() {
            for bus in AudioBus::ALL {
                self.reconcile(bus, chosen.contains(&bus));
            }
            // The balance works once both game and chat really play on the same output, so the first of them waits.
            for bus in [AudioBus::Game, AudioBus::Chat] {
                let refused = self.channels[bus as usize].reason.as_ref().is_some_and(|reason| reason.starts_with(UPDATE_FAILED));
                if let Err(error) = self.update_path(bus)
                    && !refused
                {
                    self.channels[bus as usize].reason = Some(format!("Balance update failed: {error}"));
                }
            }
        }
    }

    fn reconcile(&mut self, bus: AudioBus, chosen: bool) {
        let index = bus as usize;
        let profile = self.profile.channels[bus].clone();
        if self.channels[index].stuck {
            let reason = "An audio resource failed to close. Stop and restart the host before reopening this channel.";
            self.channels[index].reason = Some(reason.to_owned());
            return;
        }
        if !profile.enabled {
            self.retire(bus);
            self.channels[index].reason = Some("Channel is disabled.".to_owned());
            return;
        }
        let failure = self.channels[index].path.as_ref().and_then(|path| Some((path.graph.failure()?, path.render.clone())));
        if let Some((failure, render)) = failure {
            self.back_off(bus, &failure, &render);
            self.channels[index].reason = Some(describe(&failure, &render));
            if !self.retire(bus) {
                return;
            }
        }
        let current = self.channels[index].path.as_ref().map(|path| path.render.clone());
        let now = self.clock.now();
        let usable = |id: &str| self.open_failures.get(&(bus, id.to_owned())).is_none_or(|until| now >= *until);
        let capture = self.endpoints.iter().find(|e| Some(&e.id) == profile.capture_endpoint_id.as_ref() && e.is_capture && e.is_active);
        if let (Some(capture), None) = (capture, &current)
            && !usable(&capture.id)
        {
            // The reason still says why.
            return;
        }
        let output = select_output(&profile, &self.endpoints, usable, current.as_deref(), chosen);
        let output = self.endpoints.iter().find(|endpoint| Some(endpoint.id.as_str()) == output);
        let (capture, output) = match self.route(bus, capture, output) {
            Ok((capture, output)) => (capture.id.clone(), output.id.clone()),
            Err(problem) => {
                self.retire(bus);
                self.channels[index].reason = Some(problem.to_owned());
                return;
            }
        };
        let reached = if Some(&output) == profile.render_endpoint_id.as_ref() { SELECTED } else { FALLBACK };
        if self.channels[index].path.as_ref().is_some_and(|path| path.capture == capture && path.render == output) {
            self.channels[index].quick_retries = 0;
            let updated = self.update_path(bus);
            self.channels[index].reason = Some(match updated {
                Ok(()) => reached.to_owned(),
                Err(error) => format!("{UPDATE_FAILED}{error}"),
            });
            return;
        }
        let reason = match self.replace_path(bus, capture, output.clone()) {
            Ok(()) => reached.to_owned(),
            Err(failure) => {
                self.back_off(bus, &failure, &output);
                let old = self.channels[index].path.as_ref().map(|path| path.render.clone());
                if old.is_some_and(|render| !profile.excluded_output_ids.contains(&render)) {
                    format!("Switch failed; previous destination retained: {}", failure.error)
                } else {
                    self.retire(bus);
                    describe(&failure, &output)
                }
            }
        };
        self.channels[index].reason = Some(reason);
    }

    /// Opens the new path silently next to the old one, fades the old one out, then lets the new one be heard.
    fn replace_path(&mut self, bus: AudioBus, capture: String, render: String) -> Result<(), Failure> {
        let settings = self.effective(bus, &render);
        let source = SourceSpec { capture: capture.clone(), dsp: DspSettings { mute: true, ..settings }, levels: vec![Level::FULL] };
        let output = OutputSpec { render: render.clone(), ceiling: settings.output_ceiling };
        let mut graph = Graph::open(&*self.devices, &[source], &[output], self.failed.clone())?;
        graph.start()?;
        if let Some(failure) = graph.failure() {
            return Err(failure);
        }
        if !self.retire(bus) {
            return Err(Error::device("Previous audio resources could not be fully closed.").into());
        }
        graph.update_source(0, &settings, &[Level::FULL])?;
        self.channels[bus as usize].path = Some(Path { capture, render, graph, settings });
        Ok(())
    }

    /// Brings a running path to the current settings.
    fn update_path(&mut self, bus: AudioBus) -> Result<()> {
        let Some(render) = self.channels[bus as usize].path.as_ref().map(|path| path.render.clone()) else { return Ok(()) };
        let settings = self.effective(bus, &render);
        if let Some(path) = &mut self.channels[bus as usize].path
            && path.settings != settings
        {
            path.graph.update_source(0, &settings, &[Level::FULL])?;
            path.graph.set_ceiling(0, settings.output_ceiling)?;
            path.settings = settings;
        }
        Ok(())
    }

    /// Leaves the device that failed alone for a while. One that only changed its format may be tried again at once.
    fn back_off(&mut self, bus: AudioBus, failure: &Failure, output: &str) {
        let channel = &mut self.channels[bus as usize];
        if failure.error.kind() == ErrorKind::DeviceChanged && channel.quick_retries < QUICK_RETRIES {
            channel.quick_retries += 1;
            return;
        }
        channel.quick_retries = 0;
        let endpoint = failure.endpoint.clone().unwrap_or_else(|| output.to_owned());
        self.open_failures.insert((bus, endpoint), self.clock.now() + BACK_OFF);
    }

    fn route<'a>(
        &'a self,
        bus: AudioBus,
        capture: Option<&'a Endpoint>,
        output: Option<&'a Endpoint>,
    ) -> Result<(&'a Endpoint, &'a Endpoint), &'static str> {
        let capture = capture.ok_or("Select an available capture source; independent virtual endpoints are supplied separately.")?;
        let output = output.ok_or("No eligible output is available. Device preferences were retained.")?;
        if is_sonar(capture) || is_sonar(output) {
            return Err("Sonar endpoints are excluded from the independent graph.");
        }
        if same_transport(Some(capture), Some(output)) {
            return Err("Capture and output share one cable transport; feedback route rejected.");
        }
        let find = |id: Option<&str>| self.endpoints.iter().find(|endpoint| Some(endpoint.id.as_str()) == id);
        for other in self.profile.channels.iter().filter(|other| other.enabled && other.bus != bus) {
            let current = self.channels[other.bus as usize].path.as_ref().map(|path| path.render.as_str());
            let other_capture = find(other.capture_endpoint_id.as_deref());
            let other_output = find(select_output(other, &self.endpoints, |_| true, current, false));
            if same_transport(Some(capture), other_capture) {
                return Err("Two channels cannot claim the same cable transport.");
            }
            if same_transport(Some(output), other_capture)
                || same_transport(Some(capture), other_output)
                || same_transport(Some(capture), find(current))
            {
                return Err("Cross-channel cable feedback or monitoring route rejected.");
            }
        }
        Ok((capture, output))
    }

    /// The channel's settings with the mixer's levels, on this output.
    fn effective(&self, bus: AudioBus, output: &str) -> DspSettings {
        let peer = if bus == AudioBus::Game { AudioBus::Chat } else { AudioBus::Game };
        let peer = self.channels[peer as usize].path.as_ref();
        let shared = peer.is_some_and(|peer| peer.render == output && peer.graph.failure().is_none());
        effective_settings(&self.profile, bus, output, shared)
    }

    /// False when a device didn't close.
    fn retire(&mut self, bus: AudioBus) -> bool {
        let channel = &mut self.channels[bus as usize];
        let Some(path) = channel.path.take() else { return true };
        match path.graph.close() {
            Ok(()) => true,
            Err(error) => {
                channel.stuck = true;
                self.last_error = Some(format!("Closing {}: {error}", bus.name()));
                false
            }
        }
    }

    fn stop_all(&mut self) {
        self.stop_stream();
        self.stream.last_failure = None;
        self.stop_test();
        // All of them fade together, so closing them one by one takes no longer than one.
        self.channels.iter_mut().filter_map(|channel| channel.path.as_mut()).for_each(|path| path.graph.begin_stop());
        for bus in AudioBus::ALL {
            self.retire(bus);
            self.channels[bus as usize].reason = None;
        }
    }

    pub(super) fn snapshot(&self) -> HostSnapshot {
        let channels: Vec<_> = AudioBus::ALL.into_iter().map(|bus| self.channel_status(bus)).collect();
        HostSnapshot {
            running: self.stream.is_running() || channels.iter().any(|channel| channel.state == ChannelState::Running),
            start_requested: self.running || self.stream.is_running(),
            profile: self.profile.clone(),
            channels,
            endpoints: self.endpoints.clone(),
            last_error: self.device_error.clone().or_else(|| self.last_error.clone()).or_else(|| self.profile_error.clone()),
            stream_mix: self.stream.status(),
            microphone_test: self.test.as_ref().map(|(probe, _)| probe.status()).or_else(|| self.last_test.clone()),
        }
    }

    fn channel_status(&self, bus: AudioBus) -> ChannelStatus {
        let channel = &self.channels[bus as usize];
        let reason = channel.reason.as_deref().unwrap_or("Stopped. Start explicitly to open configured audio paths.").to_owned();
        let Some(path) = &channel.path else {
            let waiting = self.running && self.profile.channels[bus].enabled;
            let state = if waiting { ChannelState::Unavailable } else { ChannelState::Stopped };
            return ChannelStatus { bus, state, reason, ..ChannelStatus::default() };
        };
        let status = path.graph.status();
        let (source, output) = (&status.sources[0], &status.outputs[0]);
        ChannelStatus {
            bus,
            state: if status.failure.is_none() { ChannelState::Running } else { ChannelState::Failed },
            active_capture_id: Some(path.capture.clone()),
            active_render_id: Some(path.render.clone()),
            reason,
            peak: Some(source.peak),
            path: Some(PathStatus {
                running: status.failure.is_none(),
                buffered_frames: source.queues[0].buffered,
                dropped_frames: source.queues[0].dropped,
                silent_frames: source.queues[0].silent,
                limited_samples: source.limited + output.limited,
                failure: status.failure.as_ref().map(|failure| failure.error.to_string()),
                output_peak: output.peak,
            }),
        }
    }
}

fn describe(failure: &Failure, output: &str) -> String {
    let what = if failure.endpoint.as_deref().is_some_and(|endpoint| endpoint != output) { "Source" } else { "Destination" };
    format!("{what} unavailable: {}", failure.error)
}

pub(super) fn is_sonar(endpoint: &Endpoint) -> bool {
    endpoint.name.to_lowercase().contains("sonar")
}

pub(super) fn same_transport(one: Option<&Endpoint>, other: Option<&Endpoint>) -> bool {
    let transport = |endpoint: Option<&Endpoint>| endpoint.and_then(|endpoint| endpoint.transport_id.clone());
    transport(one).is_some_and(|one| Some(one) == transport(other))
}

/// The output a channel should play on. `chosen` is true right after the person picked one.
fn select_output<'a>(
    channel: &'a ChannelProfile,
    endpoints: &[Endpoint],
    usable: impl Fn(&str) -> bool,
    current: Option<&'a str>,
    chosen: bool,
) -> Option<&'a str> {
    let eligible = |id: &&str| {
        !channel.excluded_output_ids.iter().any(|excluded| excluded == id)
            && usable(id)
            && endpoints.iter().any(|endpoint| endpoint.id == **id && !endpoint.is_capture && endpoint.is_active)
    };
    let wanted = channel.render_endpoint_id.as_deref().filter(eligible);
    let current = current.filter(eligible);
    if chosen && wanted.is_some() {
        return wanted;
    }
    if !channel.auto_return && current.is_some() {
        return current;
    }
    let listed = || channel.output_priority_ids.iter().map(String::as_str).find(eligible);
    if channel.manual_pin { wanted.or_else(listed) } else { listed().or(wanted) }.or(current)
}

/// The channel's settings with every level that applies to it. `peer_plays` is true while the other side of the game and
/// chat balance plays on the same output; without it there is nothing to balance against.
fn effective_settings(profile: &AudioProfile, bus: AudioBus, output: &str, peer_plays: bool) -> DspSettings {
    let channel = &profile.channels[bus];
    let (game, chat) = (&profile.channels[AudioBus::Game], &profile.channels[AudioBus::Chat]);
    let shared = peer_plays
        && game.enabled
        && chat.enabled
        && game.render_endpoint_id == chat.render_endpoint_id
        && game.render_endpoint_id.as_deref() == Some(output);
    let balance = if shared { balance(profile, bus) } else { 1.0 };
    let (master, master_mute) = if bus.is_playback() { (profile.master_gain_db, profile.master_mute) } else { (0.0, false) };
    DspSettings {
        gain_db: (channel.dsp.gain_db + channel.gain_db + master + balance_db(balance)).clamp(-80.0, 24.0),
        mute: channel.dsp.mute || channel.mute || master_mute || balance < SILENT_BALANCE,
        ..channel.dsp
    }
}

pub(super) const SILENT_BALANCE: f64 = 1e-7;

/// This channel's side of the game and chat balance.
pub(super) fn balance(profile: &AudioProfile, bus: AudioBus) -> f64 {
    let (game, chat) = chat_mix(profile.chat_mix).unwrap_or((1.0, 1.0));
    match bus {
        AudioBus::Game => game,
        AudioBus::Chat => chat,
        _ => 1.0,
    }
}

pub(super) fn balance_db(balance: f64) -> f64 {
    if balance > 0.0 { 20.0 * balance.log10() } else { -80.0 }
}

#[cfg(test)]
#[path = "mixer_tests.rs"]
mod tests;
