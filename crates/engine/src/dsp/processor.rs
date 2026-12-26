use super::biquad::{Design, Equalizer};
use super::limiter::Limiter;
use super::stereo::Stereo;
use super::suppressor::{Suppressor, Transform};
use super::{decibels, glide, linear, time_constant};
use crate::error::{Error, Result};
use crate::mailbox::{Mailbox, Used};
use crate::neural::NeuralStage;
use crate::settings::{DspSettings, MAXIMUM_RATE, MINIMUM_RATE};
use std::f64::consts::PI;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

pub const MAXIMUM_CHANNELS: usize = 8;

/// Settings with everything they need, built ahead on a control thread.
struct Prepared {
    settings: DspSettings,
    design: Design,
    constants: Constants,
    neural: Option<NeuralStage>,
    suppressors: Option<Box<[Suppressor]>>,
    limiter: Option<Limiter>,
}

struct Constants {
    gain: f64,
    gain_smoothing: f64,
    compressor_attack: f64,
    compressor_release: f64,
    compressor_mix: f64,
    compressor_slope: f64,
    gate_attack: f64,
    gate_release: f64,
    gate_opens: f64,
    gate_closes: f64,
    gate_closed: f64,
    gate_hold: u32,
    expander_attack: f64,
    expander_release: f64,
}

impl Prepared {
    fn new(settings: &DspSettings, rate: u32, channels: usize, transform: &Arc<Transform>) -> Result<Self> {
        settings.validate()?;
        if settings.input_channel.is_some_and(|input| usize::from(input) >= channels) {
            return Err(Error::invalid("This device does not have the chosen input channel."));
        }
        let settings = settings.fitted(rate);
        let s = &settings;
        Ok(Self {
            design: Design::new(s, rate),
            constants: Constants {
                gain: if s.mute { 0.0 } else { linear(s.gain_db + s.headroom_db) },
                gain_smoothing: time_constant(s.gain_smoothing_ms, rate),
                compressor_attack: time_constant(s.compressor.attack_ms, rate),
                compressor_release: time_constant(s.compressor.release_ms, rate),
                compressor_mix: f64::from(u8::from(s.compressor.enabled)),
                compressor_slope: 1.0 - 1.0 / s.compressor.ratio,
                gate_attack: time_constant(s.gate.attack_ms, rate),
                gate_release: time_constant(s.gate.release_ms, rate),
                gate_opens: linear(s.gate.threshold_db),
                gate_closes: linear(s.gate.threshold_db - s.gate.hysteresis_db),
                gate_closed: linear(s.gate.closed_gain_db),
                gate_hold: (s.gate.hold_ms * f64::from(rate) / 1000.0) as u32,
                expander_attack: time_constant(s.noise_attenuation.attack_ms, rate),
                expander_release: time_constant(s.noise_attenuation.release_ms, rate),
            },
            neural: s
                .neural_noise_removal
                .enabled
                .then(|| NeuralStage::new(rate, channels, &s.neural_noise_removal, s.input_channel.is_some())),
            suppressors: s
                .noise_suppression
                .enabled
                .then(|| (0..channels).map(|_| Suppressor::new(transform.clone(), rate, &s.noise_suppression)).collect()),
            limiter: s.limiter.enabled.then(|| Limiter::new(rate, channels, s)),
            settings,
        })
    }

    fn neural_latency(&self) -> usize {
        self.neural.as_ref().map_or(0, NeuralStage::latency)
    }

    fn suppressor_latency(&self) -> usize {
        self.suppressors.as_ref().map_or(0, |suppressors| suppressors[0].latency())
    }

    fn limiter_latency(&self) -> usize {
        self.limiter.as_ref().map_or(0, Limiter::latency)
    }

    fn latency(&self) -> usize {
        self.neural_latency() + self.suppressor_latency() + self.limiter_latency()
    }
}

struct Shared {
    rate: u32,
    channels: usize,
    transform: Arc<Transform>,
    mailbox: Mailbox<Prepared>,
    latency: AtomicUsize,
    repaired: AtomicU64,
    limited: AtomicU64,
}

/// Changes a running [`Processor`] from any other thread, and reads its counters.
#[derive(Clone)]
pub struct ProcessorControl(Arc<Shared>);

impl ProcessorControl {
    /// Checks the settings and hands them over; the newest ones are used from the next block on, without a click.
    /// Prepares filters and buffers, which can take a few milliseconds the first time a feature is switched on.
    pub fn update(&self, settings: &DspSettings) -> Result<()> {
        let prepared = Prepared::new(settings, self.0.rate, self.0.channels, &self.0.transform)?;
        self.0.mailbox.post(Box::new(prepared));
        Ok(())
    }

    /// Delay of the processing itself, in frames. Devices and buffers add theirs.
    pub fn latency(&self) -> usize {
        self.0.latency.load(Relaxed)
    }

    /// Input samples that were not usable numbers, or absurdly loud, and were repaired.
    pub fn repaired_samples(&self) -> u64 {
        self.0.repaired.load(Relaxed)
    }

    /// Samples that reached the output ceiling.
    pub fn limited_samples(&self) -> u64 {
        self.0.limited.load(Relaxed)
    }
}

/// A pause in the sound around a change that adds or removes delay, which cannot be blended.
struct Dip {
    /// Waiting for silence before it is used.
    next: Option<Box<Prepared>>,
    /// 1 is full level, 0 silent; the curve between is a raised cosine.
    level: f64,
    step: f64,
    /// Frames until the limiter, which sits behind the dip, holds only silence.
    flush: usize,
    /// Frames until the first real sound comes out of a stage that started empty.
    hold: usize,
}

/// One channel strip: noise removal, noise suppression, equalizer, gate, compressor, expander, stereo, level, limiter.
/// Owned by the thread that processes; [`Processor::control`] changes it from elsewhere.
pub struct Processor {
    shared: Arc<Shared>,
    used: Used<Prepared>,
    current: Box<Prepared>,
    dip: Dip,
    channels: usize,
    equalizers: Box<[Equalizer]>,
    equalizer_glide: u32,
    stereo: Stereo,
    detector: f64,
    detector_attack: f64,
    detector_release: f64,
    gate: f64,
    gate_open: bool,
    gate_hold: u32,
    expander: f64,
    compressor_detector: f64,
    compressor_mix: f64,
    compressor_threshold: f64,
    compressor_slope: f64,
    compressor_makeup: f64,
    control_smoothing: f64,
    gain: f64,
}

impl Processor {
    /// Slow: allocates everything the processing needs. Call it before the audio thread starts.
    pub fn new(sample_rate: u32, channels: usize, settings: &DspSettings) -> Result<Self> {
        if !(MINIMUM_RATE..=MAXIMUM_RATE).contains(&sample_rate) || !(1..=MAXIMUM_CHANNELS).contains(&channels) {
            return Err(Error::invalid(format!("Sound at {sample_rate} Hz with {channels} channels cannot be processed.")));
        }
        let transform = Arc::new(Transform::new(sample_rate));
        let current = Box::new(Prepared::new(settings, sample_rate, channels, &transform)?);
        let compressor = current.settings.compressor;
        Ok(Self {
            shared: Arc::new(Shared {
                rate: sample_rate,
                channels,
                transform,
                mailbox: Mailbox::default(),
                latency: AtomicUsize::new(current.latency()),
                repaired: AtomicU64::new(0),
                limited: AtomicU64::new(0),
            }),
            used: Used::default(),
            dip: Dip { next: None, level: 1.0, step: 1.0 / f64::from(sample_rate / 100), flush: 0, hold: 0 },
            channels,
            equalizers: vec![Equalizer::new(&current.design); channels].into(),
            equalizer_glide: sample_rate / 50,
            stereo: Stereo::new(sample_rate),
            detector: 0.0,
            detector_attack: time_constant(1.0, sample_rate),
            detector_release: time_constant(30.0, sample_rate),
            gate: 1.0,
            gate_open: true,
            gate_hold: 0,
            expander: 1.0,
            compressor_detector: 0.0,
            compressor_mix: current.constants.compressor_mix,
            compressor_threshold: compressor.threshold_db,
            compressor_slope: current.constants.compressor_slope,
            compressor_makeup: compressor.makeup_db,
            control_smoothing: time_constant(15.0, sample_rate),
            gain: current.constants.gain,
            current,
        })
    }

    pub fn control(&self) -> ProcessorControl {
        ProcessorControl(self.shared.clone())
    }

    /// Processes whole interleaved frames in place. Never allocates, frees, waits or fails.
    pub fn process(&mut self, interleaved: &mut [f32]) {
        if let Some(next) = self.shared.mailbox.collect(&mut self.used) {
            let same_delay = next.neural.is_some() == self.current.neural.is_some()
                && next.suppressors.is_some() == self.current.suppressors.is_some()
                && next.limiter.is_some() == self.current.limiter.is_some();
            // A change that still waited for silence is replaced by this newer one.
            if let Some(replaced) = self.dip.next.take() {
                self.used.put(replaced);
            }
            if same_delay {
                self.apply(next);
            } else {
                self.dip.next = Some(next);
            }
        }
        let (mut repaired, mut limited) = (0, 0);
        let mut frames = interleaved.chunks_exact_mut(self.channels);
        for frame in &mut frames {
            self.advance_dip();
            self.process_frame(frame, &mut repaired, &mut limited);
        }
        frames.into_remainder().fill(0.0);
        if repaired > 0 {
            self.shared.repaired.fetch_add(repaired, Relaxed);
        }
        if limited > 0 {
            self.shared.limited.fetch_add(limited, Relaxed);
        }
    }

    #[inline(always)]
    fn advance_dip(&mut self) {
        let dip = &mut self.dip;
        if dip.next.is_none() {
            if dip.hold > 0 {
                dip.hold -= 1;
            } else if dip.level < 1.0 {
                dip.level = (dip.level + dip.step).min(1.0);
            }
            return;
        }
        if dip.level > 0.0 {
            dip.level = (dip.level - dip.step).max(0.0);
            if dip.level > 0.0 {
                return;
            }
            dip.flush = self.current.limiter_latency();
        } else {
            dip.flush = dip.flush.saturating_sub(1);
        }
        if dip.flush == 0
            && let Some(next) = dip.next.take()
        {
            self.apply(next);
        }
    }

    /// Switches to new settings. Stages that keep running keep their sound; ones that start are empty.
    fn apply(&mut self, mut next: Box<Prepared>) {
        let current = &mut *self.current;
        let before = current.latency();
        for equalizer in &mut self.equalizers {
            equalizer.glide_to(&next.design, self.equalizer_glide);
        }
        let settings = next.settings;
        // The suppressor sits behind the noise removal: when that comes or goes, what it holds is differently delayed and
        // must not be joined to what follows, so it starts afresh as well.
        let restart = next.neural.is_some() != current.neural.is_some();
        if let (Some(new), Some(running)) = (&mut next.suppressors, &mut current.suppressors)
            && !restart
        {
            std::mem::swap(new, running);
            for suppressor in new {
                suppressor.configure(&settings.noise_suppression);
            }
        }
        if let (Some(new), Some(running)) = (&mut next.neural, &mut current.neural) {
            std::mem::swap(new, running);
            new.configure(&settings.neural_noise_removal, settings.input_channel.is_some());
        }
        if let (Some(new), Some(running)) = (&mut next.limiter, &mut current.limiter) {
            std::mem::swap(new, running);
            new.configure(&settings);
        }
        let empty = if restart { next.neural_latency() + next.suppressor_latency() } else { 0 };
        self.dip.hold = self.dip.hold.max(empty).max(next.latency().saturating_sub(before));
        self.shared.latency.store(next.latency(), Relaxed);
        self.used.put(std::mem::replace(&mut self.current, next));
    }

    #[inline(always)]
    fn process_frame(&mut self, frame: &mut [f32], repaired: &mut u64, limited: &mut u64) {
        let Prepared { settings, constants, neural, suppressors, limiter, .. } = &mut *self.current;
        let mut work = [0.0f64; MAXIMUM_CHANNELS];
        let work = &mut work[..self.channels];
        for (channel, value) in work.iter_mut().enumerate() {
            let sample = f64::from(frame[settings.input_channel.map_or(channel, usize::from)]);
            // One absurd value would ring on in the filters.
            *value = if sample.is_finite() { sample.clamp(-8.0, 8.0) } else { 0.0 };
            *repaired += u64::from(*value != sample);
        }
        if let Some(neural) = neural {
            neural.process(work);
        }
        if let Some(suppressors) = suppressors {
            for (value, suppressor) in work.iter_mut().zip(suppressors) {
                *value = suppressor.process(*value);
            }
        }
        let mut peak = 0.0f64;
        for (value, equalizer) in work.iter_mut().zip(&mut self.equalizers) {
            *value = equalizer.process(*value);
            peak = peak.max(value.abs());
        }

        // All channels share one level, so the stereo image does not move.
        self.detector = glide(self.detector, peak, if peak > self.detector { self.detector_attack } else { self.detector_release });
        let rising = peak > self.compressor_detector;
        let detector_speed = if rising { constants.compressor_attack } else { constants.compressor_release };
        self.compressor_detector = glide(self.compressor_detector, peak, detector_speed);

        if self.detector >= constants.gate_opens {
            (self.gate_open, self.gate_hold) = (true, constants.gate_hold);
        } else if self.gate_hold > 0 {
            self.gate_hold -= 1;
        } else if self.detector < constants.gate_closes {
            self.gate_open = false;
        }
        let gate = if !settings.gate.enabled || self.gate_open { 1.0 } else { constants.gate_closed };
        self.gate = glide(self.gate, gate, if gate > self.gate { constants.gate_attack } else { constants.gate_release });

        let expander = &settings.noise_attenuation;
        if expander.enabled {
            let below = (decibels(self.detector) - expander.threshold_db) * (expander.ratio - 1.0);
            let target = linear(below.clamp(-expander.maximum_attenuation_db, 0.0));
            let speed = if target > self.expander { constants.expander_attack } else { constants.expander_release };
            self.expander = glide(self.expander, target, speed);
        } else if self.expander != 1.0 {
            self.expander = glide(self.expander, 1.0, constants.expander_attack);
        }

        // The compressor's own controls glide, so switching it on or moving them does not jump.
        self.compressor_mix = glide(self.compressor_mix, constants.compressor_mix, self.control_smoothing);
        self.compressor_threshold = glide(self.compressor_threshold, settings.compressor.threshold_db, self.control_smoothing);
        self.compressor_slope = glide(self.compressor_slope, constants.compressor_slope, self.control_smoothing);
        self.compressor_makeup = glide(self.compressor_makeup, settings.compressor.makeup_db, self.control_smoothing);
        let mut gain = self.gate * self.expander;
        if self.compressor_mix != 0.0 {
            let above = (decibels(self.compressor_detector) - self.compressor_threshold).max(0.0);
            gain *= linear(self.compressor_mix * (self.compressor_makeup - above * self.compressor_slope));
        }
        self.gain = glide(self.gain, constants.gain, constants.gain_smoothing);
        gain *= self.gain;
        if self.dip.level < 1.0 {
            gain *= 0.5 - 0.5 * (PI * self.dip.level).cos();
        }

        if let Ok(pair) = <&mut [f64; 2]>::try_from(&mut *work) {
            *pair = self.stereo.process(*pair, &settings.stereo);
        }
        let ceiling = settings.output_ceiling;
        for value in work.iter_mut() {
            *value *= gain;
            if !value.is_finite() {
                *value = 0.0;
                *repaired += 1;
            }
            *limited += u64::from(value.abs() > ceiling);
        }
        if let Some(limiter) = limiter {
            limiter.process(work);
        }
        for (sample, value) in frame.iter_mut().zip(work) {
            *sample = value.clamp(-ceiling, ceiling) as f32;
        }
    }

    #[cfg(test)]
    fn is_subnormal(&self) -> bool {
        let smoothed = [self.detector, self.compressor_detector, self.gate, self.expander, self.gain, self.compressor_mix];
        smoothed.iter().any(|value| value.is_subnormal())
            || self.equalizers.iter().any(Equalizer::is_subnormal)
            || self.stereo.is_subnormal()
            || self.current.limiter.as_ref().is_some_and(Limiter::is_subnormal)
            || self.current.suppressors.iter().flatten().any(Suppressor::is_subnormal)
    }
}

#[cfg(test)]
mod noise_tests;
#[cfg(test)]
mod tests;
