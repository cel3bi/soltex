use super::kaiser;
use crate::settings::DspSettings;
use std::f64::consts::PI;
use std::sync::OnceLock;

const TAPS: usize = 8;
/// The detector looks this many frames behind the newest one, to see both sides of the gap between two samples.
const DETECTOR_DELAY: usize = TAPS / 2 - 1;

/// Looks ahead and turns down smoothly before a peak, all channels together, instead of clipping it. Below the ceiling it
/// is an exact delay.
///
/// The gain is the lowest one any frame in the look-ahead needs, recovers exponentially, and is then averaged over the
/// same stretch: a straight ramp that arrives exactly on the peak.
pub(super) struct Limiter {
    channels: usize,
    lookahead: usize,
    sample_rate: u32,
    /// Three filters that estimate the signal a quarter, half and three quarters of the way between two samples.
    between: &'static [[f64; TAPS]; 3],
    delayed: Box<[f64]>,
    delayed_at: usize,
    recent: Box<[[f64; 2 * TAPS]]>,
    recent_at: usize,
    /// Frames whose needed gain is lower than that of every later one, oldest first.
    minima: Box<[(f64, u64)]>,
    head: usize,
    count: usize,
    frame: u64,
    average: Box<[f64]>,
    average_at: usize,
    sum: f64,
    released: f64,
    threshold: f64,
    release: f64,
    true_peak: bool,
}

impl Limiter {
    pub fn new(sample_rate: u32, channels: usize, settings: &DspSettings) -> Self {
        let lookahead = ((f64::from(sample_rate) * 0.0015).round() as usize).max(8);
        let mut limiter = Self {
            channels,
            lookahead,
            sample_rate,
            between: between(),
            delayed: vec![0.0; (lookahead + DETECTOR_DELAY) * channels].into(),
            delayed_at: 0,
            recent: vec![[0.0; 2 * TAPS]; channels].into(),
            recent_at: 0,
            minima: vec![(1.0, 0); lookahead].into(),
            head: 0,
            count: 0,
            frame: 0,
            average: vec![1.0; lookahead].into(),
            average_at: 0,
            sum: lookahead as f64,
            released: 1.0,
            threshold: 1.0,
            release: 0.0,
            true_peak: true,
        };
        limiter.configure(settings);
        limiter
    }

    pub fn configure(&mut self, settings: &DspSettings) {
        self.threshold = settings.output_ceiling;
        self.true_peak = settings.limiter.true_peak;
        self.release = super::time_constant(settings.limiter.release_ms, self.sample_rate);
    }

    pub fn latency(&self) -> usize {
        self.lookahead - 1 + DETECTOR_DELAY
    }

    /// Replaces one frame with the delayed and limited one.
    #[inline(always)]
    pub fn process(&mut self, frame: &mut [f64]) {
        let mut peak = 0.0f64;
        for (recent, &sample) in self.recent.iter_mut().zip(frame.iter()) {
            // Stored twice, so the last eight samples are always one slice.
            (recent[self.recent_at], recent[self.recent_at + TAPS]) = (sample, sample);
            let last: &[f64; TAPS] = recent[self.recent_at + 1..].first_chunk().expect("eight samples");
            peak = peak.max(last[TAPS / 2].abs());
            if self.true_peak {
                for taps in self.between {
                    peak = peak.max(taps.iter().zip(last).fold(0.0, |sum, (tap, sample)| sum + tap * sample).abs());
                }
            }
        }
        self.recent_at = (self.recent_at + 1) % TAPS;
        let needed = if peak > self.threshold { self.threshold / peak } else { 1.0 };

        // Entries that left the look-ahead go first: while the needed gain rises, every entry stays, and adding before
        // removing would need one slot more than there is.
        let wrap = |at: usize| if at >= self.lookahead { at - self.lookahead } else { at };
        while self.count > 0 && self.minima[self.head].1 + self.lookahead as u64 <= self.frame {
            self.head = wrap(self.head + 1);
            self.count -= 1;
        }
        while self.count > 0 && self.minima[wrap(self.head + self.count - 1)].0 >= needed {
            self.count -= 1;
        }
        self.minima[wrap(self.head + self.count)] = (needed, self.frame);
        self.count += 1;
        self.frame += 1;

        let lowest = self.minima[self.head].0;
        self.released = if lowest < self.released { lowest } else { super::glide(self.released, lowest, self.release) };
        self.sum += self.released - self.average[self.average_at];
        self.average[self.average_at] = self.released;
        self.average_at = wrap(self.average_at + 1);
        if self.average_at == 0 {
            // Adding afresh now and then keeps rounding from piling up over days.
            self.sum = self.average.iter().sum();
        }
        let gain = (self.sum / self.lookahead as f64).min(1.0);

        let slot = self.delayed_at * self.channels;
        self.delayed[slot..slot + self.channels].copy_from_slice(frame);
        self.delayed_at = (self.delayed_at + 1) % (self.lookahead + DETECTOR_DELAY);
        let slot = self.delayed_at * self.channels;
        for (sample, delayed) in frame.iter_mut().zip(&self.delayed[slot..]) {
            *sample = delayed * gain;
        }
    }

    #[cfg(test)]
    pub fn is_subnormal(&self) -> bool {
        self.delayed.iter().chain(self.recent.iter().flatten()).any(|value| value.is_subnormal())
    }
}

fn between() -> &'static [[f64; TAPS]; 3] {
    static FILTERS: OnceLock<[[f64; TAPS]; 3]> = OnceLock::new();
    FILTERS.get_or_init(|| {
        std::array::from_fn(|position| {
            let taps: [f64; TAPS] = std::array::from_fn(|k| {
                let t = k as f64 - DETECTOR_DELAY as f64 - (position + 1) as f64 / 4.0;
                let x = t / (TAPS / 2) as f64;
                if x.abs() >= 1.0 { 0.0 } else { (PI * t).sin() / (PI * t) * kaiser::window(x, 5.0) }
            });
            let sum: f64 = taps.iter().sum();
            taps.map(|tap| tap / sum)
        })
    })
}
