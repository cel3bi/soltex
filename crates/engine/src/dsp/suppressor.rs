use crate::settings::SuppressorSettings;
use std::f64::consts::PI;
use std::sync::Arc;

/// How much of the previous frame's estimate the smooth rule keeps, and the least it believes in.
const PRIOR_WEIGHT: f64 = 0.98;
const MINIMUM_PRIOR: f64 = 0.003;

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f64,
    im: f64,
}

/// Windows, roots and order of one transform size, shared by the channels of a processor.
pub(super) struct Transform {
    window: Box<[f64]>,
    roots: Box<[Complex]>,
    order: Box<[u32]>,
}

impl Transform {
    /// For 20 ms or a little more at this rate.
    pub fn new(sample_rate: u32) -> Self {
        let size = (sample_rate.div_ceil(50) as usize).next_power_of_two();
        let bits = size.trailing_zeros();
        Self {
            window: (0..size).map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / size as f64).cos()).sqrt()).collect(),
            roots: (0..size / 2)
                .map(|i| {
                    let (sin, cos) = (-2.0 * PI * i as f64 / size as f64).sin_cos();
                    Complex { re: cos, im: sin }
                })
                .collect(),
            order: (0..size as u32).map(|i| i.reverse_bits() >> (32 - bits)).collect(),
        }
    }

    fn run<const INVERSE: bool>(&self, bins: &mut [Complex]) {
        for (i, &other) in self.order.iter().enumerate() {
            if other as usize > i {
                bins.swap(i, other as usize);
            }
        }
        let mut length = 2;
        while length <= bins.len() {
            let stride = bins.len() / length;
            for group in bins.chunks_exact_mut(length) {
                let (even, odd) = group.split_at_mut(length / 2);
                for ((even, odd), root) in even.iter_mut().zip(odd).zip(self.roots.iter().step_by(stride)) {
                    let sign = if INVERSE { -root.im } else { root.im };
                    let turned = Complex { re: odd.re * root.re - odd.im * sign, im: odd.re * sign + odd.im * root.re };
                    *odd = Complex { re: even.re - turned.re, im: even.im - turned.im };
                    *even = Complex { re: even.re + turned.re, im: even.im + turned.im };
                }
            }
            length *= 2;
        }
    }
}

/// Turns down, frequency by frequency, what does not rise above a noise level the person sets. One channel, in half
/// overlapping stretches of about 20 ms.
pub(super) struct Suppressor {
    transform: Arc<Transform>,
    input: Box<[f64]>,
    output: Box<[f64]>,
    bins: Box<[Complex]>,
    gains: Box<[f64]>,
    clean: Box<[f64]>,
    noise: f64,
    lowest: f64,
    smooth: bool,
    smoothing: f64,
    at: usize,
    until_transform: usize,
}

impl Suppressor {
    pub fn new(transform: Arc<Transform>, sample_rate: u32, settings: &SuppressorSettings) -> Self {
        let size = transform.window.len();
        let mut suppressor = Self {
            transform,
            input: vec![0.0; size].into(),
            output: vec![0.0; size].into(),
            bins: vec![Complex::default(); size].into(),
            gains: vec![1.0; size / 2 + 1].into(),
            clean: vec![0.0; size / 2 + 1].into(),
            noise: 0.0,
            lowest: 0.0,
            smooth: false,
            smoothing: (-(size as f64 / 2.0) / (0.04 * f64::from(sample_rate))).exp(),
            at: 0,
            until_transform: size / 2,
        };
        suppressor.configure(settings);
        suppressor
    }

    pub fn latency(&self) -> usize {
        self.input.len()
    }

    pub fn configure(&mut self, settings: &SuppressorSettings) {
        self.noise = 10f64.powf(settings.noise_floor_db / 10.0) * self.input.len() as f64 * 0.5;
        self.lowest = 10f64.powf(-settings.reduction_db / 20.0);
        self.smooth = settings.smooth_residual;
    }

    #[inline(always)]
    pub fn process(&mut self, sample: f64) -> f64 {
        let result = std::mem::take(&mut self.output[self.at]);
        self.input[self.at] = sample;
        self.at = (self.at + 1) & (self.input.len() - 1);
        self.until_transform -= 1;
        if self.until_transform == 0 {
            self.until_transform = self.input.len() / 2;
            self.stretch();
        }
        result
    }

    fn stretch(&mut self) {
        let size = self.input.len();
        let (newer, older) = self.input.split_at(self.at);
        for ((bin, sample), weight) in self.bins.iter_mut().zip(older.iter().chain(newer)).zip(&self.transform.window) {
            *bin = Complex { re: sample * weight, im: 0.0 };
        }
        self.transform.run::<false>(&mut self.bins);
        for i in 0..=size / 2 {
            let power = self.bins[i].re * self.bins[i].re + self.bins[i].im * self.bins[i].im;
            let gain = if self.smooth {
                // Mixing in the last estimate lets the gain move slowly where there is only noise: no stray tones.
                let above = (power / self.noise - 1.0).max(0.0);
                let prior = (PRIOR_WEIGHT * self.clean[i] / self.noise + (1.0 - PRIOR_WEIGHT) * above).max(MINIMUM_PRIOR);
                let gain = (prior / (1.0 + prior)).max(self.lowest);
                self.clean[i] = gain * gain * power;
                gain
            } else {
                let target = (1.0 - self.noise / power.max(1e-30)).max(0.0).sqrt().max(self.lowest);
                target + (self.gains[i] - target) * self.smoothing
            };
            self.gains[i] = gain;
            // The mirrored bin gets the same gain, which keeps the result real.
            for bin in [i, (size - i) % size].into_iter().take(if i == 0 || i == size / 2 { 1 } else { 2 }) {
                self.bins[bin].re *= gain;
                self.bins[bin].im *= gain;
            }
        }
        self.transform.run::<true>(&mut self.bins);
        let (newer, older) = self.output.split_at_mut(self.at);
        for ((sample, bin), weight) in older.iter_mut().chain(newer).zip(&self.bins).zip(&self.transform.window) {
            *sample += bin.re * weight / size as f64;
        }
    }

    #[cfg(test)]
    pub fn is_subnormal(&self) -> bool {
        self.input.iter().chain(&self.output).chain(&self.gains).chain(&self.clean).any(|value| value.is_subnormal())
    }
}
