use super::{glide, time_constant};
use crate::settings::StereoSettings;
use std::f64::consts::{FRAC_PI_2, PI};

/// Width, balance, swap, mono and a gentle headphone crossfeed for a stereo pair. Every control glides over 10 ms.
pub(super) struct Stereo {
    /// Each side, low-passed, on its way to the other ear.
    crossing: Box<[[f64; 2]]>,
    at: usize,
    low: [f64; 2],
    low_pass: f64,
    smoothing: f64,
    width: f64,
    pan: f64,
    crossfeed: f64,
    swap: f64,
    mono: f64,
}

impl Stereo {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            crossing: vec![[0.0; 2]; ((f64::from(sample_rate) * 0.0003).round() as usize).max(1)].into(),
            at: 0,
            low: [0.0; 2],
            low_pass: (-2.0 * PI * 700.0 / f64::from(sample_rate)).exp(),
            smoothing: time_constant(10.0, sample_rate),
            width: 1.0,
            pan: 0.0,
            crossfeed: 0.0,
            swap: 0.0,
            mono: 0.0,
        }
    }

    #[inline(always)]
    pub fn process(&mut self, [left, right]: [f64; 2], settings: &StereoSettings) -> [f64; 2] {
        let on = |value: f64, off: f64| if settings.enabled { value } else { off };
        let choice = |chosen: bool| if settings.enabled && chosen { 1.0 } else { 0.0 };
        self.width = glide(self.width, on(settings.width, 1.0), self.smoothing);
        self.pan = glide(self.pan, on(settings.pan, 0.0), self.smoothing);
        self.crossfeed = glide(self.crossfeed, on(settings.crossfeed, 0.0), self.smoothing);
        self.swap = glide(self.swap, choice(settings.swap_channels), self.smoothing);
        self.mono = glide(self.mono, choice(settings.mono), self.smoothing);
        let middle = (left + right) * 0.5;
        let side = (left - right) * 0.5 * self.width * (1.0 - self.mono) * (1.0 - 2.0 * self.swap);
        let (mut left, mut right) = (middle + side, middle - side);
        // Runs while off too, so switching it on does not start from an empty delay.
        self.low = [glide(self.low[0], left, self.low_pass), glide(self.low[1], right, self.low_pass)];
        let [late_left, late_right] = std::mem::replace(&mut self.crossing[self.at], self.low);
        self.at = (self.at + 1) % self.crossing.len();
        if self.crossfeed != 0.0 {
            // Divided by the sum, so bass that is in both sides does not get louder.
            left = (left + self.crossfeed * late_right) / (1.0 + self.crossfeed);
            right = (right + self.crossfeed * late_left) / (1.0 + self.crossfeed);
        }
        if self.pan > 0.0 {
            left *= (self.pan * FRAC_PI_2).cos();
        } else if self.pan < 0.0 {
            right *= (-self.pan * FRAC_PI_2).cos();
        }
        [left, right]
    }

    #[cfg(test)]
    pub fn is_subnormal(&self) -> bool {
        self.crossing.iter().flatten().chain(&self.low).any(|value| value.is_subnormal())
    }
}
