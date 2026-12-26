//! RNNoise on every channel of a processor, at any device rate.
//!
//! The network works on 10 ms frames at 48 kHz. Other rates are converted there and back with fixed-ratio filters whose
//! positions are exact fractions, so they never drift. The delay is a whole number of device frames: the least at which
//! every output sample is ready in time whatever the block size. The untouched signal is delayed by the same count and
//! mixed back in when the person limits the reduction.

use crate::dsp::{glide, time_constant};
use crate::resample::sinc::{Kernels, PHASES, apply};
use crate::rnnoise::{DELAY, Denoiser, FRAME, SCALE};
use crate::settings::NeuralSettings;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

const MODEL_RATE: u32 = 48000;
/// Filters for every position a ratio visits are prepared when they are no more than this many values.
const LARGEST_TABLE: usize = 1 << 17;

/// The filters at the positions of one exact ratio.
enum Positions {
    Prepared { width: usize, rows: Arc<[f64]> },
    Interpolated { kernels: Arc<Kernels>, scale: f64, current: Box<[f64]> },
}

impl Positions {
    fn new(step: f64, count: usize) -> Self {
        let kernels = Kernels::for_step(step);
        let (width, scale) = (kernels.width, PHASES as f64 / count as f64);
        if count * width > LARGEST_TABLE {
            return Self::Interpolated { kernels, scale, current: vec![0.0; width].into() };
        }
        /// By step and count.
        type Prepared = HashMap<(u64, usize), Arc<[f64]>>;
        static PREPARED: OnceLock<Mutex<Prepared>> = OnceLock::new();
        let mut prepared = PREPARED.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner);
        let rows = prepared.entry((step.to_bits(), count)).or_insert_with(|| {
            let mut rows = vec![0.0; count * width];
            for (position, row) in rows.chunks_exact_mut(width).enumerate() {
                kernels.at(position as f64 * scale, row);
            }
            rows.into()
        });
        Self::Prepared { width, rows: rows.clone() }
    }

    fn width(&self) -> usize {
        match self {
            Self::Prepared { width, .. } => *width,
            Self::Interpolated { kernels, .. } => kernels.width,
        }
    }

    #[inline(always)]
    fn at(&mut self, position: usize) -> &[f64] {
        match self {
            Self::Prepared { width, rows } => &rows[position * *width..(position + 1) * *width],
            Self::Interpolated { kernels, scale, current } => {
                kernels.at(position as f64 * *scale, current);
                current
            }
        }
    }
}

/// A ring that stores everything twice, so its most recent values are always one slice.
#[derive(Clone)]
struct Recent {
    values: Box<[f32]>,
    size: usize,
}

impl Recent {
    fn new(least: usize) -> Self {
        let size = least.next_power_of_two();
        Self { values: vec![0.0; 2 * size].into(), size }
    }

    #[inline(always)]
    fn put(&mut self, index: usize, value: f32) {
        let at = index & (self.size - 1);
        self.values[at] = value;
        self.values[at + self.size] = value;
    }

    /// The `count` values up to and including `index`, oldest first.
    #[inline(always)]
    fn up_to(&self, index: usize, count: usize) -> &[f32] {
        let end = (index & (self.size - 1)) + self.size + 1;
        &self.values[end - count..end]
    }
}

struct Channel {
    denoiser: Denoiser,
    input: Recent,
    dry: Recent,
    frame: Box<[f32; FRAME]>,
    cleaned: Box<[f32; FRAME]>,
    output: Recent,
}

impl Channel {
    fn copy(&mut self, from: &Self) {
        self.denoiser.copy_state(&from.denoiser);
        for (own, other) in [(&mut self.input, &from.input), (&mut self.dry, &from.dry), (&mut self.output, &from.output)] {
            own.values.copy_from_slice(&other.values);
        }
        self.frame.copy_from_slice(&from.frame[..]);
    }
}

pub(crate) struct NeuralStage {
    channels: Box<[Channel]>,
    /// Device rate : 48 kHz, reduced.
    device: usize,
    model: usize,
    /// Into the network and out of it; none when the device already runs at 48 kHz.
    convert: Option<(Positions, Positions)>,
    latency: usize,
    /// Frames from the device so far, and how far the next 48 kHz sample lies past the current one, in 1/`model`.
    taken: usize,
    ahead: usize,
    filled: usize,
    written: usize,
    /// The place in the network's output the next device frame reads, whole and in 1/`device`. Negative at the start.
    read: isize,
    read_part: usize,
    dry_share: f64,
    dry_target: f64,
    smoothing: f64,
    /// All channels carry the same input, so it is cleaned once.
    shared: bool,
}

impl NeuralStage {
    /// Allocates everything, and builds the filters the first time a rate is used: not for an audio thread.
    pub fn new(sample_rate: u32, channels: usize, settings: &NeuralSettings, shared: bool) -> Self {
        let divisor = greatest_common_divisor(sample_rate, MODEL_RATE);
        let (device, model) = ((sample_rate / divisor) as usize, (MODEL_RATE / divisor) as usize);
        let convert = (sample_rate != MODEL_RATE).then(|| {
            let step = f64::from(sample_rate) / f64::from(MODEL_RATE);
            (Positions::new(step, model), Positions::new(1.0 / step, device))
        });
        let (width_in, width_out) = convert.as_ref().map_or((1, 1), |(a, b)| (a.width(), b.width()));
        let (half_in, half_out) = (width_in / 2, width_out / 2);
        let plan = plan(sample_rate, device, model, half_in, half_out);
        let start = (half_in as isize - plan.delay as isize) * model as isize + ((DELAY + half_out) * device) as isize;
        let channel = || Channel {
            denoiser: Denoiser::new(),
            input: Recent::new(width_in.max(2)),
            dry: Recent::new(plan.delay + 1),
            frame: Box::new([0.0; FRAME]),
            cleaned: Box::new([0.0; FRAME]),
            output: Recent::new(width_out + plan.trail + 1),
        };
        Self {
            channels: (0..channels).map(|_| channel()).collect(),
            device,
            model,
            convert,
            latency: plan.delay,
            taken: 0,
            ahead: 0,
            filled: 0,
            written: 0,
            read: start.div_euclid(device as isize),
            read_part: start.rem_euclid(device as isize) as usize,
            dry_share: dry_share(settings),
            dry_target: dry_share(settings),
            smoothing: time_constant(15.0, sample_rate),
            shared: shared && channels > 1,
        }
    }

    pub fn latency(&self) -> usize {
        self.latency
    }

    /// New settings while running. When channels stop sharing one input they continue from the first one's state, which
    /// is exactly the state they would have had.
    pub fn configure(&mut self, settings: &NeuralSettings, shared: bool) {
        self.dry_target = dry_share(settings);
        let shared = shared && self.channels.len() > 1;
        if self.shared && !shared {
            let (first, others) = self.channels.split_at_mut(1);
            for other in others {
                other.copy(&first[0]);
            }
        }
        self.shared = shared;
    }

    /// Replaces one device frame with the delayed, cleaned one.
    #[inline]
    pub fn process(&mut self, samples: &mut [f64]) {
        let active = if self.shared { 1 } else { self.channels.len() };
        let now = self.taken;
        for (channel, &sample) in self.channels[..active].iter_mut().zip(samples.iter()) {
            channel.input.put(now, sample as f32);
            channel.dry.put(now, sample as f32);
        }
        // Every 48 kHz sample that falls between this device sample and the next.
        while self.ahead < self.model {
            match &mut self.convert {
                None => {
                    for (channel, &sample) in self.channels[..active].iter_mut().zip(samples.iter()) {
                        channel.frame[self.filled] = sample as f32 * SCALE;
                    }
                }
                Some((into, _)) => {
                    let kernel = into.at(self.ahead);
                    for channel in &mut self.channels[..active] {
                        let sum = apply(kernel, channel.input.up_to(now, kernel.len()));
                        channel.frame[self.filled] = (sum * f64::from(SCALE)) as f32;
                    }
                }
            }
            self.filled += 1;
            if self.filled == FRAME {
                self.clean(active);
            }
            self.ahead += self.device;
        }
        self.ahead -= self.model;
        self.taken = now.wrapping_add(1);

        self.dry_share = glide(self.dry_share, self.dry_target, self.smoothing);
        let kernel = self.convert.as_mut().map(|(_, out)| out.at(self.read_part));
        for (channel, sample) in self.channels[..active].iter().zip(samples.iter_mut()) {
            let wet = match (usize::try_from(self.read), kernel) {
                (Err(_), _) => 0.0,
                (Ok(at), None) => f64::from(channel.output.up_to(at, 1)[0]),
                (Ok(at), Some(kernel)) => apply(kernel, channel.output.up_to(at, kernel.len())),
            };
            let dry = f64::from(channel.dry.up_to(now.wrapping_sub(self.latency), 1)[0]);
            // Exactly the network's output at 0 and exactly the input at 1.
            *sample = (1.0 - self.dry_share) * wet + self.dry_share * dry;
        }
        let first = samples[0];
        samples[active..].fill(first);
        self.read_part += self.model;
        while self.read_part >= self.device {
            self.read_part -= self.device;
            self.read += 1;
        }
    }

    fn clean(&mut self, active: usize) {
        for channel in &mut self.channels[..active] {
            channel.denoiser.process(&channel.frame, &mut channel.cleaned);
            for (i, &value) in channel.cleaned.iter().enumerate() {
                let value = value / SCALE;
                channel.output.put(self.written + i, if value.is_finite() { value } else { 0.0 });
            }
        }
        self.written += FRAME;
        self.filled = 0;
    }
}

/// How much of the untouched signal to mix in so that nothing is turned down by more than the chosen amount.
fn dry_share(settings: &NeuralSettings) -> f64 {
    if settings.maximum_reduction_db >= 100.0 { 0.0 } else { 10f64.powf(-settings.maximum_reduction_db / 20.0) }
}

fn greatest_common_divisor(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { greatest_common_divisor(b, a % b) }
}

#[derive(Clone, Copy)]
struct Plan {
    /// Device frames from input to output.
    delay: usize,
    /// How far behind the newest cleaned sample the output may read.
    trail: usize,
}

/// The least delay at which the output never needs a cleaned sample that does not exist yet.
///
/// Frame `f` completes with 48 kHz sample 480·f + 479, on the device frame that sample falls on. The output at device
/// frame `n` reads the network's stream at ((n - delay + half_in)·model + (960 + half_out)·device) / device, which makes
/// the whole path exactly `delay` long. The pattern repeats, so walking one round of it finds the worst case.
fn plan(sample_rate: u32, device: usize, model: usize, half_in: usize, half_out: usize) -> Plan {
    static PLANS: Mutex<Vec<(u32, Plan)>> = Mutex::new(Vec::new());
    let mut plans = PLANS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, plan)) = plans.iter().find(|(rate, _)| *rate == sample_rate) {
        return *plan;
    }
    let [wide_device, wide_model, half_in, half_out, frame, model_delay] =
        [device, model, half_in, half_out, FRAME, DELAY].map(|value| value as i64);
    let horizon = 2 * i64::from(sample_rate / greatest_common_divisor(sample_rate, 100)) + 8 * frame;
    let walk = |visit: &mut dyn FnMut(i64, i64)| {
        let mut frames = 0;
        for n in 0..horizon {
            while ((frame * frames + frame - 1) * wide_device).div_euclid(wide_model) <= n {
                frames += 1;
            }
            visit(n, frame * frames);
        }
    };
    let mut delay = i64::MIN;
    walk(&mut |n, available| {
        let needed = (n + half_in) * wide_model + (model_delay + half_out - available) * wide_device;
        delay = delay.max(needed.div_euclid(wide_model) + 1);
    });
    let mut trail = 0;
    walk(&mut |n, available| {
        let index = ((n - delay + half_in) * wide_model + (model_delay + half_out) * wide_device).div_euclid(wide_device);
        if index >= 0 {
            trail = trail.max(available - 1 - index);
        }
    });
    let plan = Plan { delay: delay as usize, trail: trail as usize };
    plans.push((sample_rate, plan));
    plan
}
