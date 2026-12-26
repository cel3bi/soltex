use crate::error::Result;
use crate::settings::{BAND_COUNT, DspSettings, EqBand, FilterType, within};
use std::f64::consts::PI;

/// Second-order filter coefficients with a0 = 1, from the RBJ audio EQ cookbook.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Coefficients {
    pub b: [f64; 3],
    pub a: [f64; 2],
}

impl Coefficients {
    /// The band's filter, whether or not it is bypassed.
    pub fn new(band: &EqBand, sample_rate: u32) -> Self {
        let w = 2.0 * PI * band.frequency_hz / f64::from(sample_rate);
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * band.q);
        let a = 10f64.powf(band.gain_db / 40.0);
        let beta = 2.0 * a.sqrt() * alpha;
        // 1 - cos(w) without cancellation at very low frequencies.
        let rest = 2.0 * (w / 2.0).sin() * (w / 2.0).sin();
        let (b, [a0, a1, a2]) = match band.kind {
            FilterType::Peak => ([1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a], [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a]),
            FilterType::LowPass => ([rest / 2.0, rest, rest / 2.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha]),
            FilterType::HighPass => ([(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha]),
            FilterType::Notch => ([1.0, -2.0 * cos, 1.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha]),
            FilterType::LowShelf => (
                [a * (a + 1.0 - (a - 1.0) * cos + beta), 2.0 * a * (a - 1.0 - (a + 1.0) * cos), a * (a + 1.0 - (a - 1.0) * cos - beta)],
                [a + 1.0 + (a - 1.0) * cos + beta, -2.0 * (a - 1.0 + (a + 1.0) * cos), a + 1.0 + (a - 1.0) * cos - beta],
            ),
            FilterType::HighShelf => (
                [a * (a + 1.0 + (a - 1.0) * cos + beta), -2.0 * a * (a - 1.0 + (a + 1.0) * cos), a * (a + 1.0 + (a - 1.0) * cos - beta)],
                [a + 1.0 - (a - 1.0) * cos + beta, 2.0 * (a - 1.0 - (a + 1.0) * cos), a + 1.0 - (a - 1.0) * cos - beta],
            ),
        };
        Self { b: b.map(|value| value / a0), a: [a1 / a0, a2 / a0] }
    }

    fn magnitude(&self, radians: f64) -> f64 {
        let (sin1, cos1) = radians.sin_cos();
        let (sin2, cos2) = (2.0 * radians).sin_cos();
        let size = |c0: f64, c1: f64, c2: f64| (c0 + c1 * cos1 + c2 * cos2).hypot(c1 * sin1 + c2 * sin2);
        size(self.b[0], self.b[1], self.b[2]) / size(1.0, self.a[0], self.a[1])
    }

    /// The numerator equals the denominator: the filter does nothing.
    fn is_flat(&self) -> bool {
        self.b == [1.0, self.a[0], self.a[1]]
    }

    #[cfg(test)]
    pub fn is_stable(&self) -> bool {
        self.a[1].abs() < 1.0 && self.a[0].abs() < 1.0 + self.a[1]
    }
}

/// The equalizer's exact effect in dB at each frequency (1 Hz up to just under half the sample rate), from the same
/// coefficients the running filters use. The rest of the processing depends on the sound and is not included.
pub fn frequency_response(settings: &DspSettings, sample_rate: u32, frequencies: &[f64]) -> Result<Vec<f64>> {
    settings.validate()?;
    let design = Design::new(&settings.fitted(sample_rate), sample_rate);
    frequencies
        .iter()
        .map(|&frequency| {
            within(frequency, 1.0, f64::from(sample_rate) * 0.499, "The frequency")?;
            let radians = 2.0 * PI * frequency / f64::from(sample_rate);
            let active = design.bands.iter().filter(|(_, active)| *active);
            Ok(20.0 * active.map(|(filter, _)| filter.magnitude(radians)).product::<f64>().max(1e-12).log10())
        })
        .collect()
}

/// Filters for all bands, and which of them are switched on.
#[derive(Clone, Copy)]
pub(super) struct Design {
    pub bands: [(Coefficients, bool); BAND_COUNT],
}

impl Design {
    pub fn new(settings: &DspSettings, sample_rate: u32) -> Self {
        Self {
            bands: std::array::from_fn(|i| {
                (Coefficients::new(&settings.bands[i], sample_rate), !settings.eq_bypass && !settings.bands[i].bypass)
            }),
        }
    }
}

/// A direct form I filter. It remembers actual input and output, so new coefficients keep the signal's history; they are
/// reached in a straight line, which stays inside the stable (convex) region and does not click.
#[derive(Clone, Copy)]
struct Biquad {
    now: Coefficients,
    step: Coefficients,
    target: Coefficients,
    remaining: u32,
    flat: bool,
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    fn new(target: Coefficients) -> Self {
        Self { now: target, step: target, target, remaining: 0, flat: target.is_flat(), x: [0.0; 2], y: [0.0; 2] }
    }

    fn glide_to(&mut self, target: Coefficients, frames: u32) {
        if target == self.target {
            return;
        }
        self.target = target;
        self.flat = false;
        self.remaining = frames.max(1);
        let share = 1.0 / f64::from(self.remaining);
        self.step.b = std::array::from_fn(|i| (target.b[i] - self.now.b[i]) * share);
        self.step.a = std::array::from_fn(|i| (target.a[i] - self.now.a[i]) * share);
    }

    #[inline(always)]
    fn process(&mut self, input: f64) -> f64 {
        if self.remaining > 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.now = self.target;
                self.flat = self.now.is_flat();
            } else {
                for i in 0..3 {
                    self.now.b[i] += self.step.b[i];
                }
                for i in 0..2 {
                    self.now.a[i] += self.step.a[i];
                }
            }
        } else if self.flat {
            self.x = [input, self.x[0]];
            self.y = [input, self.y[0]];
            return input;
        }
        let Coefficients { b, a } = self.now;
        let mut output = b[0] * input + b[1] * self.x[0] + b[2] * self.x[1] - a[0] * self.y[0] - a[1] * self.y[1];
        if !output.is_finite() {
            (self.x, self.y) = ([0.0; 2], [0.0; 2]);
            return 0.0;
        }
        if output.abs() < 1e-30 {
            output = 0.0;
        }
        self.x = [input, self.x[0]];
        self.y = [output, self.y[0]];
        output
    }
}

#[derive(Clone, Copy)]
struct Band {
    filter: Biquad,
    wet: f64,
    step: f64,
}

/// The ten bands of one channel. A bypassed band keeps running, so its history is right when it comes back; switching it
/// fades between dry and filtered sound.
#[derive(Clone)]
pub(super) struct Equalizer {
    bands: [Band; BAND_COUNT],
}

impl Equalizer {
    pub fn new(design: &Design) -> Self {
        Self {
            bands: design.bands.map(|(filter, active)| Band { filter: Biquad::new(filter), wet: f64::from(u8::from(active)), step: 0.0 }),
        }
    }

    pub fn glide_to(&mut self, design: &Design, frames: u32) {
        for (band, (filter, active)) in self.bands.iter_mut().zip(&design.bands) {
            band.filter.glide_to(*filter, frames);
            let step = 1.0 / f64::from(frames);
            band.step = match (*active, band.wet) {
                (true, wet) if wet < 1.0 => step,
                (false, wet) if wet > 0.0 => -step,
                _ => 0.0,
            };
        }
    }

    #[inline(always)]
    pub fn process(&mut self, mut sample: f64) -> f64 {
        for band in &mut self.bands {
            let filtered = band.filter.process(sample);
            if band.step != 0.0 {
                band.wet += band.step;
                if !(0.0..1.0).contains(&band.wet) || band.wet == 0.0 {
                    (band.wet, band.step) = (band.wet.clamp(0.0, 1.0), 0.0);
                }
            }
            if band.wet == 1.0 {
                sample = filtered;
            } else if band.wet != 0.0 {
                let share = band.wet * band.wet * (3.0 - 2.0 * band.wet);
                sample = filtered * share + sample * (1.0 - share);
            }
        }
        sample
    }

    #[cfg(test)]
    pub fn is_subnormal(&self) -> bool {
        self.bands.iter().any(|band| band.filter.x.iter().chain(&band.filter.y).any(|value| value.is_subnormal()))
    }
}
