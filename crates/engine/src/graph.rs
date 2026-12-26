//! Capture devices, each processed once and sent to one or more playback devices.
//!
//! Every device runs on its own thread and its own clock. A capture thread processes the sound and puts it into one queue
//! per playback device; the playback thread converts each queue to its own rate and pace, adds them up and guards the
//! result. No thread ever waits for another, so a playback device that hangs costs only its own sound.

use crate::devices::{Callback, Devices, Format, Stream};
use crate::dsp::{Processor, ProcessorControl, time_constant};
use crate::error::{Error, Result};
use crate::resample::sinc::Input;
use crate::resample::{Bus, DriftConverter, DriftCounters};
use crate::settings::{DspSettings, within};
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// What the devices buffer, and what a queue holds at most before its oldest sound is dropped.
const LATENCY_MS: u32 = 40;
const QUEUE_MS: u32 = 200;
/// How long to wait for playback to fade out and for the silence to reach the speakers; 60 ms are usual.
const FADE_PATIENCE: Duration = Duration::from_millis(110);
/// No packet for this long: the level meter shows silence.
const SILENT_AFTER: f64 = 0.25;
const ALL_INPUTS: u8 = u8::MAX;

/// How much of a source goes to one output.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Level {
    pub gain_db: f64,
    pub mute: bool,
}

impl Level {
    pub const FULL: Self = Self { gain_db: 0.0, mute: false };

    fn gain(&self) -> Result<f64> {
        within(self.gain_db, -80.0, 12.0, "The mix level")?;
        Ok(if self.mute { 0.0 } else { 10f64.powf(self.gain_db / 20.0) })
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) struct SourceSpec {
    pub capture: String,
    pub dsp: DspSettings,
    /// One for each output.
    pub levels: Vec<Level>,
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) struct OutputSpec {
    pub render: String,
    pub ceiling: f64,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct QueueStatus {
    pub buffered: usize,
    pub dropped: u64,
    pub silent: u64,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub(crate) struct SourceStatus {
    /// The level that came in with the last packet, before any processing.
    pub peak: f32,
    pub frames: u64,
    pub limited: u64,
    pub queues: Vec<QueueStatus>,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct OutputStatus {
    /// The level that went out with the last block.
    pub peak: f32,
    pub limited: u64,
}

/// A device that could not be opened, or stopped working.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Failure {
    /// Which device, when the fault is one device's.
    pub endpoint: Option<String>,
    pub error: Error,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self { endpoint: None, error }
    }
}

impl Failure {
    fn of(endpoint: &str) -> impl Fn(Error) -> Self + '_ {
        |error| Self { endpoint: Some(endpoint.to_owned()), error }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) struct GraphStatus {
    pub failure: Option<Failure>,
    pub sources: Vec<SourceStatus>,
    pub outputs: Vec<OutputStatus>,
}

struct Source {
    endpoint: String,
    stream: Box<dyn Stream>,
    /// The device's callback, until it starts.
    ready: Option<Callback>,
    control: ProcessorControl,
    shared: Arc<SourceShared>,
    queues: Vec<Queue>,
}

struct Queue {
    bus: Arc<Bus>,
    counters: Arc<DriftCounters>,
    gain: Arc<AtomicU64>,
}

struct SourceShared {
    peak: AtomicU32,
    frames: AtomicU64,
    /// The hardware input every channel uses, on devices with more than two.
    input: AtomicU8,
}

struct Output {
    endpoint: String,
    stream: Box<dyn Stream>,
    ready: Option<Callback>,
    shared: Arc<OutputShared>,
}

#[derive(Default)]
struct OutputShared {
    peak: AtomicU32,
    limited: AtomicU64,
    ceiling: AtomicU32,
    /// The device has asked for sound at least once.
    playing: AtomicBool,
    fade: AtomicBool,
    /// Frames of silence since it faded out.
    silence: AtomicU64,
}

/// Dropping it fades out and stops the devices.
pub(crate) struct Graph {
    sources: Vec<Source>,
    outputs: Vec<Output>,
    failure: Arc<Mutex<Option<Failure>>>,
    failed: Arc<dyn Fn() + Send + Sync>,
    stopping: Option<Instant>,
}

impl Graph {
    /// Opens the devices without starting them. `failed` is called when a device stops working while running, from that
    /// device's thread.
    pub fn open(
        devices: &dyn Devices,
        sources: &[SourceSpec],
        outputs: &[OutputSpec],
        failed: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, Failure> {
        let clock = devices.clock();
        let mut mixes = Vec::with_capacity(outputs.len());
        for output in outputs {
            within(output.ceiling, 0.01, 1.0, "Output ceiling")?;
            let stream = devices.render(&output.render, LATENCY_MS).map_err(Failure::of(&output.render))?;
            let mix = Mix::new(stream.format(), output.ceiling);
            mixes.push((&output.render, stream, mix));
        }
        let mut playing = Vec::with_capacity(sources.len());
        for source in sources {
            let gains = source.levels.iter().map(Level::gain).collect::<Result<Vec<_>>>()?;
            let failure = Failure::of(&source.capture);
            let stream = devices.capture(&source.capture, LATENCY_MS).map_err(&failure)?;
            let Format { rate, channels: device_channels } = stream.format();
            let channels = device_channels.min(2);
            let shared = Arc::new(SourceShared {
                peak: AtomicU32::new(0),
                frames: AtomicU64::new(0),
                input: AtomicU8::new(chosen_input(device_channels, &source.dsp).map_err(&failure)?),
            });
            let processor = Processor::new(rate, channels, &for_processor(device_channels, &source.dsp)).map_err(&failure)?;
            let control = processor.control();
            let mut queues = Vec::with_capacity(gains.len());
            for (gain, (_, _, mix)) in gains.into_iter().zip(&mut mixes) {
                let bus = Arc::new(Bus::new(rate, channels, (rate * QUEUE_MS / 1000) as usize, clock.clone()));
                let gain = Arc::new(AtomicU64::new(gain.to_bits()));
                let counters = mix.add(bus.clone(), gain.clone());
                queues.push(Queue { bus, counters, gain });
            }
            let buses = queues.iter().map(|queue| queue.bus.clone()).collect();
            let mut capture = Capture { device_channels, channels, processor, buses, shared: shared.clone() };
            let ready: Callback = Box::new(move |samples| capture.process(samples));
            playing.push(Source { endpoint: source.capture.clone(), stream, ready: Some(ready), control, shared, queues });
        }
        let outputs = mixes.into_iter().map(|(endpoint, stream, mut mix)| {
            let shared = mix.shared.clone();
            let ready: Callback = Box::new(move |samples| mix.render(samples));
            Output { endpoint: endpoint.clone(), stream, ready: Some(ready), shared }
        });
        Ok(Self { outputs: outputs.collect(), sources: playing, failure: Arc::default(), failed, stopping: None })
    }

    /// Starts every device, once. Playback goes first, so nothing that is captured has to wait.
    pub fn start(&mut self) -> Result<(), Failure> {
        let outputs = self.outputs.iter_mut().map(|output| (&output.endpoint, &mut output.stream, &mut output.ready));
        let sources = self.sources.iter_mut().map(|source| (&source.endpoint, &mut source.stream, &mut source.ready));
        for (endpoint, stream, ready) in outputs.chain(sources) {
            let Some(callback) = ready.take() else { continue };
            let failed = {
                let (failure, failed, endpoint) = (self.failure.clone(), self.failed.clone(), endpoint.clone());
                move |error| {
                    lock(&failure).get_or_insert(Failure { endpoint: Some(endpoint), error });
                    failed();
                }
            };
            stream.start(callback, Box::new(failed)).map_err(Failure::of(endpoint))?;
        }
        Ok(())
    }

    pub fn update_source(&self, source: usize, dsp: &DspSettings, levels: &[Level]) -> Result<()> {
        let source = &self.sources[source];
        let channels = source.stream.format().channels;
        // Everything is checked before anything changes.
        let gains = levels.iter().map(Level::gain).collect::<Result<Vec<_>>>()?;
        let input = chosen_input(channels, dsp)?;
        source.control.update(&for_processor(channels, dsp))?;
        source.shared.input.store(input, Relaxed);
        for (queue, gain) in source.queues.iter().zip(gains) {
            queue.gain.store(gain.to_bits(), Relaxed);
        }
        Ok(())
    }

    pub fn set_ceiling(&self, output: usize, ceiling: f64) -> Result<()> {
        within(ceiling, 0.01, 1.0, "Output ceiling")?;
        self.outputs[output].shared.ceiling.store((ceiling as f32).to_bits(), Relaxed);
        Ok(())
    }

    pub fn status(&self) -> GraphStatus {
        let source = |source: &Source| SourceStatus {
            peak: if source.queues.iter().any(|queue| queue.bus.since_write() < SILENT_AFTER) {
                f32::from_bits(source.shared.peak.load(Relaxed))
            } else {
                0.0
            },
            frames: source.shared.frames.load(Relaxed),
            limited: source.control.limited_samples(),
            queues: source
                .queues
                .iter()
                .map(|queue| QueueStatus {
                    buffered: queue.bus.buffered(),
                    dropped: queue.bus.dropped() + queue.counters.skipped.load(Relaxed),
                    silent: queue.counters.silent.load(Relaxed),
                })
                .collect(),
        };
        let output = |output: &Output| OutputStatus {
            peak: f32::from_bits(output.shared.peak.load(Relaxed)),
            limited: output.shared.limited.load(Relaxed),
        };
        GraphStatus {
            failure: self.failure(),
            sources: self.sources.iter().map(source).collect(),
            outputs: self.outputs.iter().map(output).collect(),
        }
    }

    /// What went wrong while running.
    pub fn failure(&self) -> Option<Failure> {
        lock(&self.failure).clone()
    }

    /// Starts fading to silence, without waiting, so several graphs can be stopped together.
    pub fn begin_stop(&mut self) {
        self.stopping.get_or_insert_with(Instant::now);
        for output in &self.outputs {
            output.shared.fade.store(true, Relaxed);
        }
    }

    /// Fades out, waits until only silence is left in the devices' buffers, and closes every device. Fails when a driver
    /// doesn't let go of its device.
    pub fn close(mut self) -> Result<()> {
        self.stop()
    }

    fn stop(&mut self) -> Result<()> {
        self.begin_stop();
        let audible = |output: &Output| {
            let queued = u64::from(output.stream.format().rate * LATENCY_MS / 1000);
            output.shared.playing.load(Relaxed) && output.shared.silence.load(Relaxed) < queued
        };
        while self.failure().is_none()
            && self.outputs.iter().any(audible)
            && self.stopping.is_some_and(|begun| begun.elapsed() < FADE_PATIENCE)
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        let sources = self.sources.drain(..).map(|source| source.stream);
        let outputs = self.outputs.drain(..).map(|output| output.stream);
        // Every device is closed, whatever happens to another.
        let closed: Vec<_> = sources.chain(outputs).map(|mut stream| stream.stop()).collect();
        closed.into_iter().collect()
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// On a device with more than two channels, the one input that is used (all of them: the first two).
fn chosen_input(channels: usize, dsp: &DspSettings) -> Result<u8> {
    match dsp.input_channel {
        Some(input) if usize::from(input) >= channels => Err(Error::invalid("This device does not have the chosen input channel.")),
        Some(input) if channels > 2 => Ok(input),
        _ => Ok(ALL_INPUTS),
    }
}

/// The settings for the pair of channels that is left of such a device.
fn for_processor(channels: usize, dsp: &DspSettings) -> DspSettings {
    if channels > 2 { DspSettings { input_channel: None, ..*dsp } } else { *dsp }
}

/// A capture thread's part.
struct Capture {
    device_channels: usize,
    channels: usize,
    processor: Processor,
    buses: Vec<Arc<Bus>>,
    shared: Arc<SourceShared>,
}

impl Capture {
    fn process(&mut self, samples: &mut [f32]) {
        let peak = samples.iter().filter(|sample| sample.is_finite()).fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        self.shared.peak.store(peak.to_bits(), Relaxed);
        let frames = samples.len() / self.device_channels;
        if self.device_channels > 2 {
            let input = self.shared.input.load(Relaxed);
            let [left, right] = if input == ALL_INPUTS { [0, 1] } else { [usize::from(input); 2] };
            for frame in 0..frames {
                let from = frame * self.device_channels;
                (samples[2 * frame], samples[2 * frame + 1]) = (samples[from + left], samples[from + right]);
            }
        }
        let samples = &mut samples[..frames * self.channels];
        self.processor.process(samples);
        for bus in &self.buses {
            bus.write(samples);
        }
        self.shared.frames.fetch_add(frames as u64, Relaxed);
    }
}

/// Reads one queue at its level in the mix.
struct QueueReader {
    bus: Arc<Bus>,
    target: Arc<AtomicU64>,
    gain: f64,
    smoothing: f64,
    /// For a stereo source that goes to a mono device.
    pairs: Option<Box<[f32; 512]>>,
}

impl Input for QueueReader {
    fn read(&mut self, samples: &mut [f32]) -> usize {
        let (count, channels) = match &mut self.pairs {
            None => (self.bus.read(samples), self.bus.channels()),
            Some(pairs) => {
                let count = samples.len().min(pairs.len() / 2);
                let count = self.bus.read(&mut pairs[..2 * count]) / 2;
                for (sample, pair) in samples.iter_mut().zip(pairs[..2 * count].as_chunks().0) {
                    let [left, right] = pair;
                    *sample = 0.5 * left + 0.5 * right;
                }
                (count, 1)
            }
        };
        let target = f64::from_bits(self.target.load(Relaxed));
        if self.gain != 1.0 || target != 1.0 {
            for frame in samples[..count].chunks_exact_mut(channels) {
                self.gain = crate::dsp::glide(self.gain, target, self.smoothing);
                frame.iter_mut().for_each(|sample| *sample *= self.gain as f32);
            }
        }
        count
    }
}

/// A playback thread's part: every source at this device's pace, added up, kept below the ceiling, faded at the ends.
struct Mix {
    rate: u32,
    channels: usize,
    sources: Vec<(DriftConverter<QueueReader>, usize)>,
    scratch: Box<[f32]>,
    shared: Arc<OutputShared>,
    /// 5 ms at the start and at the end.
    fade: usize,
    faded_in: usize,
    faded_out: usize,
}

impl Mix {
    fn new(Format { rate, channels }: Format, ceiling: f64) -> Self {
        Self {
            rate,
            channels,
            sources: Vec::new(),
            // As much as a device ever asks for at once: 40 ms and a period.
            scratch: vec![0.0; rate as usize / 10 * channels].into(),
            shared: Arc::new(OutputShared { ceiling: AtomicU32::new((ceiling as f32).to_bits()), ..Default::default() }),
            fade: rate as usize / 200,
            faded_in: 0,
            faded_out: 0,
        }
    }

    fn add(&mut self, bus: Arc<Bus>, gain: Arc<AtomicU64>) -> Arc<DriftCounters> {
        let channels = bus.channels().min(self.channels);
        let reader = QueueReader {
            gain: f64::from_bits(gain.load(Relaxed)),
            target: gain,
            smoothing: time_constant(20.0, bus.rate()),
            pairs: (bus.channels() > channels).then(|| Box::new([0.0; 512])),
            bus: bus.clone(),
        };
        let converter = DriftConverter::new(bus, reader, channels, self.rate);
        let counters = converter.counters();
        self.sources.push((converter, channels));
        counters
    }

    fn render(&mut self, output: &mut [f32]) {
        self.shared.playing.store(true, Relaxed);
        if self.faded_out == self.fade {
            output.fill(0.0);
            self.shared.silence.fetch_add((output.len() / self.channels) as u64, Relaxed);
            return;
        }
        let ceiling = f32::from_bits(self.shared.ceiling.load(Relaxed));
        let (mut peak, mut limited) = (0.0f32, 0);
        for output in output.chunks_mut(self.scratch.len()) {
            let frames = output.len() / self.channels;
            output.fill(0.0);
            for (converter, channels) in &mut self.sources {
                let samples = &mut self.scratch[..frames * *channels];
                converter.read(samples);
                if *channels == self.channels {
                    output.iter_mut().zip(samples).for_each(|(sum, sample)| *sum += *sample);
                } else {
                    // One channel plays on both sides.
                    for (frame, sample) in output.chunks_exact_mut(self.channels).zip(samples) {
                        frame.iter_mut().for_each(|sum| *sum += *sample);
                    }
                }
            }
            for sample in output.iter_mut() {
                limited += u64::from(sample.abs() > ceiling);
                *sample = if sample.is_finite() { sample.clamp(-ceiling, ceiling) } else { 0.0 };
                peak = peak.max(sample.abs());
            }
        }
        self.shared.peak.store(peak.to_bits(), Relaxed);
        if limited > 0 {
            self.shared.limited.fetch_add(limited, Relaxed);
        }
        self.fade_ends(output);
    }

    fn fade_ends(&mut self, output: &mut [f32]) {
        let curve = |position: usize| 0.5 - 0.5 * (PI * position as f64 / self.fade as f64).cos();
        if self.faded_in < self.fade {
            for frame in output.chunks_exact_mut(self.channels).take(self.fade - self.faded_in) {
                self.faded_in += 1;
                let gain = curve(self.faded_in) as f32;
                frame.iter_mut().for_each(|sample| *sample *= gain);
            }
        }
        if self.shared.fade.load(Relaxed) {
            for frame in output.chunks_exact_mut(self.channels) {
                self.faded_out = (self.faded_out + 1).min(self.fade);
                let gain = curve(self.fade - self.faded_out) as f32;
                frame.iter_mut().for_each(|sample| *sample *= gain);
            }
        }
    }
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;
