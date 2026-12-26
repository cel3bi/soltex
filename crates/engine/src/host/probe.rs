//! The microphone test: opens one input, measures it, and keeps nothing but the numbers.

use super::models::MicrophoneTest;
use crate::devices::{Devices, Format, Stream};
use crate::error::Result;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

const MOST_INPUTS: usize = 8;

pub(super) struct Probe {
    endpoint: String,
    stream: Box<dyn Stream>,
    levels: Arc<Levels>,
}

#[derive(Default)]
struct Levels {
    frames: AtomicU64,
    peaks: [AtomicU32; MOST_INPUTS],
    rms: [AtomicU32; MOST_INPUTS],
    failure: OnceLock<String>,
}

impl Probe {
    pub fn start(devices: &dyn Devices, endpoint: &str) -> Result<Self> {
        let mut stream = devices.capture(endpoint, 40)?;
        let levels = Arc::new(Levels::default());
        let (measured, failed) = (levels.clone(), levels.clone());
        let channels = stream.format().channels.clamp(1, MOST_INPUTS);
        stream.start(
            Box::new(move |samples| measured.measure(samples, channels)),
            Box::new(move |error| _ = failed.failure.set(error.message().to_owned())),
        )?;
        Ok(Self { endpoint: endpoint.to_owned(), stream, levels })
    }

    pub fn status(&self) -> MicrophoneTest {
        let Format { rate, channels } = self.stream.format();
        let frames = self.levels.frames.load(Relaxed);
        // Nothing is measured until the first packet.
        let read = |levels: &[AtomicU32]| {
            let count = if frames > 0 { channels } else { 0 };
            levels.iter().take(count).map(|level| f32::from_bits(level.load(Relaxed))).collect()
        };
        let error = self.levels.failure.get().cloned();
        MicrophoneTest {
            endpoint_id: self.endpoint.clone(),
            running: error.is_none(),
            sample_rate: rate,
            channels,
            frames,
            peaks: read(&self.levels.peaks),
            rms: read(&self.levels.rms),
            error,
        }
    }

    pub fn stop(&mut self) -> Result<()> {
        self.stream.stop()
    }
}

impl Levels {
    fn measure(&self, samples: &[f32], channels: usize) {
        let frames = samples.len() / channels;
        if frames == 0 {
            return;
        }
        for channel in 0..channels {
            let (mut peak, mut energy) = (0.0f32, 0.0f64);
            for sample in samples.iter().skip(channel).step_by(channels).filter(|sample| sample.is_finite()) {
                peak = peak.max(sample.abs());
                energy += f64::from(*sample) * f64::from(*sample);
            }
            self.peaks[channel].store(peak.to_bits(), Relaxed);
            self.rms[channel].store(((energy / frames as f64).sqrt() as f32).to_bits(), Relaxed);
        }
        self.frames.fetch_add(frames as u64, Relaxed);
    }
}
