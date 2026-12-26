//! Signals and measurements shared by the tests, and a count of memory use per thread.

use crate::settings::{Bands, DspSettings, EqBand, FilterType};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f64::consts::{FRAC_1_SQRT_2, PI, TAU};

pub const RATE: u32 = 48000;

struct Counting;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    let _ = COUNT.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every call goes to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller keeps the contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        count();
        // SAFETY: the caller keeps the contract.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// How often this thread allocated or freed memory while `work` ran.
pub fn memory_use(work: impl FnOnce()) -> u64 {
    let before = COUNT.get();
    work();
    COUNT.get() - before
}

pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    /// 0 up to 1.
    pub fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn between(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.next()
    }

    pub fn gaussian(&mut self) -> f64 {
        (-2.0 * (1.0 - self.next()).ln()).sqrt() * (TAU * self.next()).cos()
    }
}

fn scaled(values: &[f64], level: f64) -> Vec<f32> {
    let actual = (values.iter().map(|value| value * value).sum::<f64>() / values.len() as f64).sqrt();
    values.iter().map(|value| (value * level / actual) as f32).collect()
}

/// White noise with this RMS level.
pub fn white(frames: usize, level: f64, seed: u64) -> Vec<f32> {
    let mut random = Random::new(seed);
    scaled(&(0..frames).map(|_| random.gaussian()).collect::<Vec<_>>(), level)
}

/// Pink noise (Paul Kellett's filter) with this RMS level.
pub fn pink(frames: usize, level: f64, seed: u64) -> Vec<f32> {
    const POLES: [(f64, f64); 6] = [
        (0.99886, 0.055_517_9),
        (0.99332, 0.075_075_9),
        (0.969, 0.153_852),
        (0.8665, 0.310_485_6),
        (0.55, 0.532_952_2),
        (-0.7616, -0.016_898),
    ];
    let (mut random, mut states, mut last) = (Random::new(seed), [0.0; 6], 0.0);
    let values: Vec<f64> = (0..frames)
        .map(|_| {
            let white = random.gaussian();
            for (state, (pole, share)) in states.iter_mut().zip(POLES) {
                *state = *state * pole + white * share;
            }
            let value = states.iter().sum::<f64>() + last + white * 0.5362;
            last = white * 0.115_926;
            value
        })
        .collect();
    scaled(&values, level)
}

pub fn tone(frequency: f64, amplitude: f64, frames: usize, rate: u32) -> Vec<f32> {
    (0..frames).map(|i| (amplitude * (TAU * frequency * i as f64 / f64::from(rate)).sin()) as f32).collect()
}

/// The same signal on every one of `channels`.
pub fn spread(samples: &[f32], channels: usize) -> Vec<f32> {
    samples.iter().flat_map(|&sample| std::iter::repeat_n(sample, channels)).collect()
}

pub fn channel(samples: &[f32], channels: usize, index: usize) -> Vec<f32> {
    samples.iter().skip(index).step_by(channels).copied().collect()
}

pub fn db(ratio: f64) -> f64 {
    20.0 * ratio.max(1e-30).log10()
}

pub fn rms(samples: &[f32]) -> f64 {
    (samples.iter().map(|&sample| f64::from(sample).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
}

/// A tone's amplitude, measured through a 4-term Blackman-Harris window (leakage below -92 dB).
pub fn amplitude(samples: &[f32], frequency: f64, rate: u32) -> f64 {
    let (mut sine, mut cosine, mut weights) = (0.0, 0.0, 0.0);
    for (i, &sample) in samples.iter().enumerate() {
        let t = TAU * i as f64 / (samples.len() - 1) as f64;
        let weight = 0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos();
        let (sin, cos) = (TAU * frequency * i as f64 / f64::from(rate)).sin_cos();
        sine += weight * f64::from(sample) * sin;
        cosine += weight * f64::from(sample) * cos;
        weights += weight;
    }
    2.0 * sine.hypot(cosine) / weights
}

/// Everything that is not the tone (or a constant), against the tone, in dB.
pub fn distortion(samples: &[f32], frequency: f64, rate: u32) -> f64 {
    let angle = |i: usize| (TAU * frequency * i as f64 / f64::from(rate)).sin_cos();
    let (mut ss, mut sc, mut cc, mut ys, mut yc, mut sum) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (i, &sample) in samples.iter().enumerate() {
        let ((s, c), y) = (angle(i), f64::from(sample));
        ss += s * s;
        sc += s * c;
        cc += c * c;
        ys += y * s;
        yc += y * c;
        sum += y;
    }
    let determinant = ss * cc - sc * sc;
    let (a, b) = ((ys * cc - yc * sc) / determinant, (yc * ss - ys * sc) / determinant);
    let constant = sum / samples.len() as f64;
    let (mut rest, mut signal) = (0.0, 0.0);
    for (i, &sample) in samples.iter().enumerate() {
        let (s, c) = angle(i);
        let fit = a * s + b * c;
        rest += (f64::from(sample) - fit - constant).powi(2);
        signal += fit * fit;
    }
    10.0 * (rest / signal).max(1e-30).log10()
}

/// The highest point of the curve through the samples, looking at four points per sample.
pub fn true_peak(samples: &[f32]) -> f64 {
    let mut kernels = [[0.0f64; 32]; 4];
    for (quarter, kernel) in kernels.iter_mut().enumerate() {
        for (k, weight) in kernel.iter_mut().enumerate() {
            let t = k as f64 - 15.0 - quarter as f64 / 4.0;
            let sinc = if t.abs() < 1e-12 { 1.0 } else { (PI * t).sin() / (PI * t) };
            *weight = sinc * (0.5 + 0.5 * (PI * t / 17.0).cos());
        }
    }
    let mut peak = 0.0f64;
    for window in samples.windows(32) {
        for kernel in &kernels {
            peak = peak.max(window.iter().zip(kernel).map(|(&sample, weight)| f64::from(sample) * weight).sum::<f64>().abs());
        }
    }
    peak
}

/// The sharpest bend in one channel: what a click has far more of than the music around it.
pub fn sharpest_bend(samples: &[f32], channels: usize) -> f64 {
    (2 * channels..samples.len())
        .map(|i| (f64::from(samples[i]) - 2.0 * f64::from(samples[i - channels]) + f64::from(samples[i - 2 * channels])).abs())
        .fold(0.0, f64::max)
}

pub fn largest_step(samples: &[f32]) -> f64 {
    samples.windows(2).map(|pair| (f64::from(pair[1]) - f64::from(pair[0])).abs()).fold(0.0, f64::max)
}

/// Default settings without the 6 dB of headroom.
pub fn unity() -> DspSettings {
    DspSettings { headroom_db: 0.0, ..DspSettings::default() }
}

pub fn with_band(settings: &DspSettings, index: usize, band: EqBand) -> DspSettings {
    let mut settings = *settings;
    settings.bands[index] = band;
    settings
}

/// An equalizer that uses four kinds of band.
pub fn colourful() -> DspSettings {
    let mut bands = Bands(crate::settings::flat_bands());
    bands[0] = EqBand::new(FilterType::HighPass, 80.0, 0.0, FRAC_1_SQRT_2);
    bands[3] = EqBand::new(FilterType::LowShelf, 200.0, 3.0, FRAC_1_SQRT_2);
    bands[7] = EqBand::new(FilterType::Peak, 3000.0, 4.0, 1.0);
    bands[9] = EqBand::new(FilterType::HighShelf, 10000.0, 2.0, FRAC_1_SQRT_2);
    DspSettings { bands, ..unity() }
}
