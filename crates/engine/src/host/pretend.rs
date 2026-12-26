//! An engine without sound, to test what is drawn from it. It confirms every change at once and opens no device.

use super::client::{Action, Engine};
use super::models::{ChannelState, ChannelStatus, HostSnapshot, MicrophoneTest, PathStatus, StreamMixStatus};
use super::service::{AudioService, Changed};
use crate::error::Result;
use std::sync::{Arc, Mutex, PoisonError};

/// Clones are the same engine.
#[derive(Clone, Default)]
pub struct PretendEngine(Arc<Mutex<HostSnapshot>>);

impl PretendEngine {
    pub fn new(host: HostSnapshot) -> Self {
        Self(Arc::new(Mutex::new(host)))
    }

    pub fn host(&self) -> HostSnapshot {
        self.change(|host| host.clone())
    }

    pub fn change<T>(&self, change: impl FnOnce(&mut HostSnapshot) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn service(&self, changed: Changed) -> AudioService {
        AudioService::with(Box::new(self.clone()), changed)
    }
}

/// Every channel that is on and has its devices runs.
fn follow(host: &mut HostSnapshot) {
    let channels = host.profile.channels.iter().map(|channel| {
        let devices = channel.capture_endpoint_id.clone().zip(channel.render_endpoint_id.clone());
        let blank = ChannelStatus { bus: channel.bus, ..ChannelStatus::default() };
        match devices.filter(|_| channel.enabled && host.start_requested) {
            Some((capture, render)) => ChannelStatus {
                state: ChannelState::Running,
                active_capture_id: Some(capture),
                active_render_id: Some(render),
                reason: "Running.".to_owned(),
                peak: Some(0.3),
                path: Some(PathStatus { running: true, output_peak: 0.25, ..PathStatus::default() }),
                ..blank
            },
            None => ChannelStatus { reason: "This channel is off.".to_owned(), ..blank },
        }
    });
    host.channels = channels.collect();
    host.running = host.channels.iter().any(|channel| channel.state == ChannelState::Running);
}

impl Engine for PretendEngine {
    fn request(&mut self, action: Action) -> Result<HostSnapshot> {
        Ok(self.change(|host| {
            match action {
                Action::Read => {}
                Action::Apply(profile) => host.profile = *profile,
                Action::Start => host.start_requested = true,
                Action::Stop => (host.start_requested, host.stream_mix) = (false, None),
                Action::StartStream => {
                    host.start_requested = true;
                    host.stream_mix =
                        Some(StreamMixStatus { running: true, personal_peak: 0.3, stream_peak: 0.2, ..StreamMixStatus::default() });
                }
                Action::StartTest(endpoint_id) => {
                    let heard = MicrophoneTest { peaks: vec![0.3, 0.001], sample_rate: 48_000, channels: 2, ..MicrophoneTest::default() };
                    host.microphone_test = Some(MicrophoneTest { endpoint_id, running: true, frames: 48_000, ..heard });
                }
                Action::StopTest => host.microphone_test = None,
            }
            follow(host);
            host.clone()
        }))
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }
}
