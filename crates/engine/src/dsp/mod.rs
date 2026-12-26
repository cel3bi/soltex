//! The sound processing of one channel strip, sample by sample, without allocating, locking or waiting.

mod biquad;
pub(crate) mod kaiser;
mod limiter;
mod processor;
mod stereo;
mod suppressor;

pub use biquad::frequency_response;
pub use processor::{Processor, ProcessorControl};

/// Values this close to their target become the target, so nothing decays into subnormal numbers, which are slow.
const SNAP: f64 = 1e-15;

/// One step of an exponential glide.
#[inline(always)]
pub(crate) fn glide(value: f64, target: f64, coefficient: f64) -> f64 {
    let next = target + (value - target) * coefficient;
    if (next - target).abs() < SNAP { target } else { next }
}

/// The per-sample coefficient of a glide with this time constant.
pub(crate) fn time_constant(milliseconds: f64, sample_rate: u32) -> f64 {
    (-1.0 / (milliseconds * 0.001 * f64::from(sample_rate))).exp()
}

pub(crate) fn linear(decibels: f64) -> f64 {
    10f64.powf(decibels / 20.0)
}

pub(crate) fn decibels(value: f64) -> f64 {
    20.0 * value.max(1e-12).log10()
}
