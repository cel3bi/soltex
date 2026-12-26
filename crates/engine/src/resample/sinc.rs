use crate::dsp::kaiser;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Positions between two input samples for which a filter is stored; anything between them is interpolated.
pub(crate) const PHASES: usize = 256;
const TAPS: f64 = 64.0;
const BETA: f64 = 9.0;

/// Kaiser-windowed sinc filters for one conversion ratio.
///
/// Row `r` holds the filter for a position `r / 256` past an input sample, oldest input first, and adds up to one.
pub(crate) struct Kernels {
    pub width: usize,
    rows: Box<[f32]>,
}

impl Kernels {
    /// The filters for reading `step` input samples per output sample. Builds them the first time: not for an audio
    /// thread.
    pub fn for_step(step: f64) -> Arc<Self> {
        // Up to the input's own limit when raising the rate, which makes an unchanged rate an exact delay. When lowering
        // it, -6 dB at 96% of the output's limit, so nothing audible folds back.
        let cutoff = if step <= 1.0 { 0.5 } else { 0.48 / step };
        let width = (TAPS * step.max(1.0) / 2.0).ceil() as usize * 2;
        /// By width and cutoff.
        type Built = HashMap<(usize, u64), Arc<Kernels>>;
        static BUILT: OnceLock<Mutex<Built>> = OnceLock::new();
        let mut built = BUILT.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner);
        built.entry((width, cutoff.to_bits())).or_insert_with(|| Arc::new(Self::build(width, cutoff))).clone()
    }

    fn build(width: usize, cutoff: f64) -> Self {
        let mut rows = Vec::with_capacity((PHASES + 1) * width);
        let half = width as f64 / 2.0;
        for phase in 0..=PHASES {
            let row: Vec<f64> = (0..width)
                .rev()
                .map(|k| {
                    let t = phase as f64 / PHASES as f64 - half + k as f64;
                    let x = 2.0 * cutoff * t;
                    let nearest = x.round();
                    // Exact zeros where sinc is zero keep an unchanged rate bit exact.
                    let sinc = if (x - nearest).abs() < 1e-9 { f64::from(u8::from(nearest == 0.0)) } else { (PI * x).sin() / (PI * x) };
                    if (t / half).abs() >= 1.0 { 0.0 } else { 2.0 * cutoff * sinc * kaiser::window(t / half, BETA) }
                })
                .collect();
            // Added from the newest input to the oldest, smallest first on both sides.
            let sum: f64 = row.iter().rev().sum();
            rows.extend(row.iter().map(|value| (value / sum) as f32));
        }
        Self { width, rows: rows.into() }
    }

    /// The filter at `phase` (0 up to 256), interpolated between the two stored neighbours.
    #[inline(always)]
    pub fn at(&self, phase: f64, output: &mut [f64]) {
        let row = phase as usize;
        let share = phase - row as f64;
        let (near, far) = self.rows[row * self.width..(row + 2).min(PHASES + 1) * self.width].split_at(self.width);
        if share == 0.0 {
            for (value, &near) in output.iter_mut().zip(near) {
                *value = f64::from(near);
            }
        } else {
            for ((value, &near), &far) in output.iter_mut().zip(near).zip(far) {
                *value = f64::from(near) + share * f64::from(far - near);
            }
        }
    }
}

/// The sum of kernel · samples.
#[inline(always)]
pub(crate) fn apply(kernel: &[f64], samples: &[f32]) -> f64 {
    let (kernel, last_kernel) = kernel.as_chunks::<4>();
    let (samples, last_samples) = samples.as_chunks::<4>();
    let mut sums = [0.0f64; 4];
    for (kernel, samples) in kernel.iter().zip(samples) {
        for i in 0..4 {
            sums[i] += kernel[i] * f64::from(samples[i]);
        }
    }
    let rest: f64 = last_kernel.iter().zip(last_samples).map(|(kernel, &sample)| kernel * f64::from(sample)).sum();
    (sums[0] + sums[1]) + (sums[2] + sums[3]) + rest
}

/// Where a [`Converter`] gets its input.
pub(crate) trait Input {
    /// Fills the start of `samples` with whole interleaved frames and returns how many samples that were.
    fn read(&mut self, samples: &mut [f32]) -> usize;
}

/// Frames made before looking for more input.
const CHUNK: usize = 256;

/// Converts between two rates. `step` may be changed between calls to follow a drifting clock.
pub(crate) struct Converter {
    kernels: Arc<Kernels>,
    channels: usize,
    kernel: Box<[f64]>,
    /// The recent input, one channel after the other, `length` frames each.
    history: Box<[f32]>,
    length: usize,
    incoming: Box<[f32]>,
    filled: usize,
    /// The newest input frame the next output frame uses, and how far past it that lies.
    position: f64,
    nominal: f64,
    pub step: f64,
}

impl Converter {
    /// `reach` is how far `step` may move from the nominal ratio, as a share of it.
    pub fn new(from: u32, to: u32, channels: usize, reach: f64) -> Self {
        let nominal = f64::from(from) / f64::from(to);
        let kernels = Kernels::for_step(nominal);
        let width = kernels.width;
        // A restart skips half a kernel, which then has to be read as well.
        let most = width / 2 + (CHUNK as f64 * nominal * (1.0 + reach)).ceil() as usize + 8;
        let length = width + most;
        let mut converter = Self {
            channels,
            kernel: vec![0.0; width].into(),
            history: vec![0.0; length * channels].into(),
            length,
            incoming: vec![0.0; most * channels].into(),
            filled: 0,
            position: 0.0,
            nominal,
            step: nominal,
            kernels,
        };
        converter.reset(false);
        converter
    }

    pub fn nominal(&self) -> f64 {
        self.nominal
    }

    /// Input frames between a sound going in and coming out.
    pub fn delay(&self) -> usize {
        self.kernels.width / 2
    }

    /// Forgets the past. `skip_delay` also skips the half kernel that would only blend the new sound into that silence, so
    /// the next output frame is the first new input frame and a fade-in starts on real sound.
    pub fn reset(&mut self, skip_delay: bool) {
        self.filled = self.kernels.width - 1;
        for channel in self.history.chunks_exact_mut(self.length) {
            channel[..self.filled].fill(0.0);
        }
        self.position = (self.filled + if skip_delay { self.delay() } else { 0 }) as f64;
    }

    /// New input frames that making `frames` output frames takes.
    #[inline]
    pub fn needs(&self, frames: usize) -> usize {
        if frames == 0 { 0 } else { ((self.position + (frames - 1) as f64 * self.step) as usize + 1).saturating_sub(self.filled) }
    }

    /// The largest step with which `frames` output frames take no more than `input` new frames.
    pub fn step_that_fits(&self, frames: usize, input: f64) -> f64 {
        (self.filled as f64 + input - 1.0 - self.position) / (frames - 1) as f64
    }

    /// Makes up to `output` frames, taking at most `budget` input frames, and returns how many frames it made.
    pub fn produce(&mut self, input: &mut impl Input, output: &mut [f32], mut budget: usize) -> usize {
        let mut done = 0;
        for output in output.chunks_mut(CHUNK * self.channels) {
            let frames = output.len() / self.channels;
            let wanted = self.needs(frames).min(budget);
            let got = self.pull(input, wanted);
            budget = if got < wanted { 0 } else { budget - got };
            let mut possible = frames;
            if self.needs(frames) > 0 {
                possible = 0;
                while self.needs(possible + 1) == 0 {
                    possible += 1;
                }
            }
            self.generate(&mut output[..possible * self.channels]);
            self.compact();
            done += possible;
            if possible < frames {
                break;
            }
        }
        done
    }

    fn pull(&mut self, input: &mut impl Input, frames: usize) -> usize {
        let mut got = 0;
        while got < frames {
            let samples = &mut self.incoming[..(frames - got) * self.channels];
            let count = input.read(samples) / self.channels;
            if count == 0 {
                break;
            }
            for (channel, history) in self.history.chunks_exact_mut(self.length).enumerate() {
                let samples = samples[channel..].iter().step_by(self.channels);
                history[self.filled..self.filled + count].iter_mut().zip(samples).for_each(|(to, &from)| *to = from);
            }
            self.filled += count;
            got += count;
        }
        got
    }

    fn generate(&mut self, output: &mut [f32]) {
        let width = self.kernels.width;
        for frame in output.chunks_exact_mut(self.channels) {
            let newest = self.position as usize;
            self.kernels.at((self.position - newest as f64) * PHASES as f64, &mut self.kernel);
            for (sample, history) in frame.iter_mut().zip(self.history.chunks_exact(self.length)) {
                *sample = apply(&self.kernel, &history[newest + 1 - width..=newest]) as f32;
            }
            self.position += self.step;
        }
    }

    /// Moves what is still needed to the front.
    fn compact(&mut self) {
        let done = (self.position as usize + 1 - self.kernels.width).min(self.filled);
        if done > 0 {
            for history in self.history.chunks_exact_mut(self.length) {
                history.copy_within(done..self.filled, 0);
            }
            self.filled -= done;
            self.position -= done as f64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    struct Samples<'a>(&'a [f32]);

    impl Input for Samples<'_> {
        fn read(&mut self, samples: &mut [f32]) -> usize {
            let count = samples.len().min(self.0.len());
            let (now, later) = self.0.split_at(count);
            samples[..count].copy_from_slice(now);
            self.0 = later;
            count
        }
    }

    fn convert(from: u32, to: u32, channels: usize, input: &[f32]) -> Vec<f32> {
        let (mut converter, mut input) = (Converter::new(from, to, channels, 0.0), Samples(input));
        let (mut output, mut block) = (Vec::new(), vec![0.0; 480 * channels]);
        loop {
            let frames = converter.produce(&mut input, &mut block, usize::MAX);
            output.extend_from_slice(&block[..frames * channels]);
            if frames < 480 {
                return output;
            }
        }
    }

    #[test]
    fn passes_the_audible_range_and_nothing_else() {
        for (from, to) in [
            (44100, 48000),
            (48000, 44100),
            (96000, 48000),
            (88200, 48000),
            (48000, 96000),
            (44100, 96000),
            (96000, 44100),
            (192_000, 48000),
        ] {
            let measure = |frequency: f64| {
                let output = convert(from, to, 1, &tone(frequency, 0.5, 2 * from as usize + 400, from));
                output[to as usize..2 * to as usize].to_vec()
            };
            let (mut ripple, mut worst) = (0.0f64, f64::MIN);
            for frequency in [20.0, 100.0, 1000.0, 5000.0, 10000.0, 15000.0, 19000.0] {
                let output = measure(frequency);
                ripple = ripple.max(db(amplitude(&output, frequency, to) / 0.5).abs());
                if frequency <= 15000.0 {
                    worst = worst.max(distortion(&output, frequency, to));
                }
            }
            let mut folded = f64::MIN;
            for share in [0.55, 0.625, 0.75] {
                let (frequency, rate) = (share * f64::from(to), f64::from(to));
                let alias = (rate * (frequency / rate).round() - frequency).abs();
                if frequency < f64::from(from) / 2.0 && from > to && alias <= 20000.0 {
                    folded = folded.max(db(amplitude(&measure(frequency), alias, to) / 0.5));
                }
            }
            let folded_text = if folded > f64::MIN { format!(", folding {folded:.0} dB") } else { String::new() };
            println!("{from} to {to} Hz: level within {ripple:.5} dB to 19 kHz, distortion and noise {worst:.1} dB{folded_text}");
            assert!(ripple < 0.01 && worst < -95.0 && folded < -85.0);
        }
    }

    #[test]
    fn an_unchanged_rate_is_a_plain_delay() {
        let input = white(48000, 0.3, 77);
        let output = convert(48000, 48000, 2, &input);
        let delay = Converter::new(48000, 48000, 2, 0.0).delay();
        assert_eq!(delay, 32);
        assert!(output[..2 * delay].iter().all(|&sample| sample == 0.0) && output[2 * delay..] == input[..output.len() - 2 * delay]);
        assert_eq!(output.len(), input.len());
    }

    #[test]
    fn channels_do_not_mix() {
        let input: Vec<f32> = tone(1000.0, 0.5, 44100, 44100).iter().flat_map(|&sample| [sample, 0.0]).collect();
        let output = convert(44100, 48000, 2, &input);
        assert!(channel(&output, 2, 1).iter().all(|&sample| sample == 0.0));
        assert!(channel(&output, 2, 0) == convert(44100, 48000, 1, &channel(&input, 2, 0)));
    }

    #[test]
    #[ignore = "measures time; run alone in release mode"]
    fn conversion_cost() {
        for (from, to) in [(44100, 48000), (48000, 48000), (96000, 48000), (48000, 96000)] {
            let input = white(from as usize * 20, 0.1, 5);
            let best = (0..5)
                .map(|_| {
                    let clock = std::time::Instant::now();
                    std::hint::black_box(convert(from, to, 2, &input));
                    clock.elapsed().as_secs_f64()
                })
                .fold(f64::MAX, f64::min);
            println!("{from} to {to} Hz, stereo: {:.2}% of a core", best / 10.0 * 100.0);
        }
    }
}
