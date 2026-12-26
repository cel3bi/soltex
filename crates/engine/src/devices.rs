//! What the engine needs from audio devices. Everything above this also runs on pretend devices.

use crate::error::{Error, Result};
use crate::host::models::Endpoint;
use crate::resample::Clock;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Format {
    pub rate: u32,
    /// Capture devices may have up to eight, playback devices are used with one or two.
    pub channels: usize,
}

/// Gets captured sound, or fills the buffer with sound to play: whole interleaved frames, on the device's own thread.
pub(crate) type Callback = Box<dyn FnMut(&mut [f32]) + Send>;
/// Told when a started device stops by itself.
pub(crate) type Failed = Box<dyn FnOnce(Error) + Send>;

/// An opened device. Letting go of it stops and closes it.
pub(crate) trait Stream {
    fn format(&self) -> Format;
    /// Can be called once.
    fn start(&mut self, callback: Callback, failed: Failed) -> Result<()>;
    /// Returns once the device is closed and its callback can't run any more, or fails when a driver hangs.
    fn stop(&mut self) -> Result<()>;
}

/// The PC's audio devices, used from one thread.
pub(crate) trait Devices {
    /// Every device Windows knows. Cheap to call often; `fresh` asks Windows even when nothing seems to have changed.
    fn endpoints(&mut self, fresh: bool) -> Result<Vec<Endpoint>>;
    /// False while nobody needs to know about devices, so watching them costs nothing.
    fn set_observing(&mut self, observing: bool) -> Result<()>;
    fn capture(&self, id: &str, latency_ms: u32) -> Result<Box<dyn Stream>>;
    fn render(&self, id: &str, latency_ms: u32) -> Result<Box<dyn Stream>>;
    /// Times the packets between capture and playback.
    fn clock(&self) -> Arc<dyn Clock>;
}

#[cfg(test)]
#[path = "fake_devices.rs"]
pub(crate) mod fake;
