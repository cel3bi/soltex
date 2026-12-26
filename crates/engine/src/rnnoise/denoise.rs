use super::fft::{self, Complex};
use super::kernels::{Arithmetic, Avx2, Kernel, Portable};
use super::model::{BANDS, CONV1_IN, CONV1_OUT, Model, NEURONS, model};
use super::{FRAME, pitch};

const WINDOW: usize = 2 * FRAME;
const BINS: usize = FRAME + 1;
const FEATURES: usize = 2 * BANDS + 1;
/// Band edges in 50 Hz bins: narrow at the bottom, wide at the top, as hearing is.
const EDGES: [usize; BANDS + 2] = [
    0, 2, 4, 6, 8, 10, 12, 15, 18, 21, 24, 28, 32, 36, 41, 47, 53, 60, 68, 77, 87, 98, 110, 124, 140, 157, 176, 198, 223, 251, 282, 317,
    356, 400,
];

type Bands = [f32; BANDS];
type Spectrum = [Complex; BINS];

/// Everything remembered between frames.
#[derive(Clone)]
struct State {
    analysis: [f32; FRAME],
    synthesis: [f32; FRAME],
    history: [f32; pitch::HISTORY],
    gain: f32,
    period: usize,
    high_pass: [f32; 2],
    last_gains: Bands,
    conv1: [f32; 2 * CONV1_IN],
    conv2: [f32; 2 * CONV1_OUT],
    gru: [[f32; NEURONS]; 3],
    /// The previous frame: the network's gains arrive one frame late, so they apply to it.
    signal: Spectrum,
    pitched: Spectrum,
    signal_energy: Bands,
    pitched_energy: Bands,
    correlation: Bands,
}

/// Working memory, kept here so that a frame needs neither the allocator nor a deep stack.
#[derive(Clone)]
struct Work {
    transform: [Complex; WINDOW],
    signal: Spectrum,
    pitched: Spectrum,
    half: [f32; pitch::HALF],
    gate: [f32; 3 * NEURONS],
    recurrent: [f32; 3 * NEURONS],
}

/// Removes noise from one channel. Feed it 480-sample frames at 48 kHz, scaled to 16-bit values.
pub struct Denoiser {
    model: &'static Model,
    kernel: Kernel,
    state: Box<State>,
    work: Box<Work>,
}

impl Default for Denoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl Denoiser {
    /// Allocates and, the first time, unpacks the model: not for an audio thread.
    pub fn new() -> Self {
        Self::with_kernel(Kernel::best())
    }

    /// A fixed instruction set, for tests and measurements. Asking for AVX2 on a CPU without it gives the portable one.
    pub fn with_kernel(kernel: Kernel) -> Self {
        let kernel = if kernel == Kernel::Avx2 { Kernel::best() } else { kernel };
        Self { model: model(), kernel, state: Box::new(State::new()), work: Box::new(Work::new()) }
    }

    pub fn kernel(&self) -> Kernel {
        self.kernel
    }

    /// Forgets everything heard so far.
    pub fn reset(&mut self) {
        *self.state = State::new();
    }

    /// Continues from where another channel is.
    pub fn copy_state(&mut self, from: &Self) {
        self.state.clone_from(&from.state);
    }

    /// Cleans one frame and returns how likely it holds speech (0 to 1; 0 for near silence). The output is the input of
    /// two frames ago. Neither allocates nor blocks.
    pub fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> f32 {
        match self.kernel {
            Kernel::Portable => frame::<Portable>(self.model, &mut self.state, &mut self.work, input, output),
            // SAFETY: `with_kernel` only keeps `Avx2` when the CPU has it.
            Kernel::Avx2 => unsafe { frame_avx2(self.model, &mut self.state, &mut self.work, input, output) },
            #[cfg(test)]
            Kernel::Reference => frame::<super::kernels::Reference>(self.model, &mut self.state, &mut self.work, input, output),
        }
    }
}

impl State {
    fn new() -> Self {
        Self {
            analysis: [0.0; FRAME],
            synthesis: [0.0; FRAME],
            history: [0.0; pitch::HISTORY],
            gain: 0.0,
            period: 0,
            high_pass: [0.0; 2],
            last_gains: [0.0; BANDS],
            conv1: [0.0; 2 * CONV1_IN],
            conv2: [0.0; 2 * CONV1_OUT],
            gru: [[0.0; NEURONS]; 3],
            signal: [Complex::default(); BINS],
            pitched: [Complex::default(); BINS],
            signal_energy: [0.0; BANDS],
            pitched_energy: [0.0; BANDS],
            correlation: [0.0; BANDS],
        }
    }
}

impl Work {
    fn new() -> Self {
        Self {
            transform: [Complex::default(); WINDOW],
            signal: [Complex::default(); BINS],
            pitched: [Complex::default(); BINS],
            half: [0.0; pitch::HALF],
            gate: [0.0; 3 * NEURONS],
            recurrent: [0.0; 3 * NEURONS],
        }
    }
}

/// # Safety
/// The CPU must have AVX2.
#[target_feature(enable = "avx2")]
unsafe fn frame_avx2(model: &Model, state: &mut State, work: &mut Work, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> f32 {
    frame::<Avx2>(model, state, work, input, output)
}

#[inline(always)]
fn frame<A: Arithmetic>(model: &Model, state: &mut State, work: &mut Work, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> f32 {
    let mut clean = [0.0f32; FRAME];
    high_pass(&mut state.high_pass, input, &mut clean);

    // Spectrum of the last two frames.
    transform(model, &mut work.transform, |i| if i < FRAME { state.analysis[i] } else { clean[i - FRAME] });
    state.analysis = clean;
    work.signal.copy_from_slice(&work.transform[..BINS]);
    let signal_energy = band_energy(&work.signal, &work.signal);

    // The same stretch one pitch period earlier: what is periodic in both is voice.
    state.history.copy_within(FRAME.., 0);
    state.history[pitch::HISTORY - FRAME..].copy_from_slice(&clean);
    pitch::downsample(&state.history, &mut work.half);
    let period = pitch::MAX_PERIOD - pitch::search(&work.half);
    (state.period, state.gain) = pitch::remove_doubling(&work.half, period, state.period, state.gain);
    let start = pitch::MAX_PERIOD - state.period;
    transform(model, &mut work.transform, |i| state.history[start + i]);
    work.pitched.copy_from_slice(&work.transform[..BINS]);
    let pitched_energy = band_energy(&work.pitched, &work.pitched);
    let mut correlation = band_energy(&work.signal, &work.pitched);
    for ((value, a), b) in correlation.iter_mut().zip(&signal_energy).zip(&pitched_energy) {
        *value = (f64::from(*value) / (0.001 + f64::from(a * b)).sqrt()) as f32;
    }

    let mut voice = 0.0;
    if let Some(features) = features(model, &signal_energy, &correlation, state.period) {
        let mut gains;
        (gains, voice) = network::<A>(model, state, work, &features);
        restore_pitch(state, &gains);
        for (gain, last) in gains.iter_mut().zip(&mut state.last_gains) {
            // Let a band close over a few frames, not at once.
            let slowest = 0.6 * *last;
            *gain = if *gain > slowest { *gain } else { slowest };
            *last = *gain;
        }
        let smooth = spread(&gains);
        for (value, gain) in state.signal.iter_mut().zip(&smooth) {
            value.re *= gain;
            value.im *= gain;
        }
    }

    synthesize(model, state, work, output);
    state.signal = work.signal;
    state.pitched = work.pitched;
    state.signal_energy = signal_energy;
    state.pitched_energy = pitched_energy;
    state.correlation = correlation;
    voice
}

#[inline(always)]
fn high_pass(memory: &mut [f32; 2], input: &[f32; FRAME], output: &mut [f32; FRAME]) {
    let (a, b) = ([-1.99599f32, 0.99600f32], [-2.0f64, 1.0]);
    let [mut m0, mut m1] = *memory;
    for (out, &x) in output.iter_mut().zip(input) {
        let y = x + m0;
        let (wide, fed) = (f64::from(x), f64::from(y));
        m0 = (f64::from(m1) + (b[0] * wide - f64::from(a[0]) * fed)) as f32;
        m1 = (b[1] * wide - f64::from(a[1]) * fed) as f32;
        *out = y;
    }
    // Digital silence would otherwise leave the filter counting in subnormal numbers, which are slow.
    *memory = [m0, m1].map(|value| if value.abs() < 1e-15 { 0.0 } else { value });
}

/// Windows 960 samples and transforms them.
#[inline(always)]
fn transform(model: &Model, output: &mut [Complex; WINDOW], input: impl Fn(usize) -> f32) {
    let window: &[f32; FRAME] = model.window[..].try_into().expect("half a window");
    fft::forward(model, output, |i| {
        let weight = if i < FRAME { window[i] } else { window[WINDOW - 1 - i] };
        Complex { re: input(i) * weight, im: 0.0 }
    });
}

/// Sums x·y over overlapping triangular bands.
#[inline(always)]
fn band_energy(x: &Spectrum, y: &Spectrum) -> Bands {
    let mut sum = [0.0f32; BANDS + 2];
    for (band, edge) in EDGES.windows(2).enumerate() {
        let size = edge[1] - edge[0];
        for j in 0..size {
            let share = j as f32 / size as f32;
            let (a, b) = (x[edge[0] + j], y[edge[0] + j]);
            let value = a.re * b.re + a.im * b.im;
            sum[band] += (1.0 - share) * value;
            sum[band + 1] += share * value;
        }
    }
    sum[1] = (sum[0] + sum[1]) * 2.0 / 3.0;
    sum[BANDS] = (sum[BANDS] + sum[BANDS + 1]) * 2.0 / 3.0;
    std::array::from_fn(|band| sum[band + 1])
}

/// Turns one gain per band into one per bin. Everything above 20 kHz is removed.
#[inline(always)]
fn spread(bands: &Bands) -> [f32; BINS] {
    let mut bins = [0.0f32; BINS];
    bins[..EDGES[1]].fill(bands[0]);
    for band in 1..BANDS {
        let size = EDGES[band + 1] - EDGES[band];
        for j in 0..size {
            let share = j as f32 / size as f32;
            bins[EDGES[band] + j] = (1.0 - share) * bands[band - 1] + share * bands[band];
        }
    }
    bins[EDGES[BANDS]..EDGES[BANDS + 1]].fill(bands[BANDS - 1]);
    bins
}

#[inline(always)]
fn cosine_transform(model: &Model, input: &Bands, output: &mut [f32]) {
    let mut sum = [0.0f32; BANDS];
    for (value, row) in input.iter().zip(model.dct.as_chunks::<BANDS>().0) {
        for (total, weight) in sum.iter_mut().zip(row) {
            *total += value * weight;
        }
    }
    let scale = (2.0f64 / 22.0).sqrt();
    for (out, total) in output.iter_mut().zip(sum) {
        *out = (f64::from(total) * scale) as f32;
    }
}

/// What the network listens to, or nothing when the frame is silent (which must not disturb what it remembers).
#[inline(always)]
fn features(model: &Model, energy: &Bands, correlation: &Bands, period: usize) -> Option<[f32; FEATURES]> {
    let (mut loudest, mut follow, mut total) = (-2.0f32, -2.0f32, 0.0f32);
    let mut levels = [0.0f32; BANDS];
    for (level, &value) in levels.iter_mut().zip(energy) {
        let log = (0.01 + f64::from(value)).log10() as f32;
        let masked = f64::from(follow) - 1.5;
        let above = if masked > f64::from(log) { masked } else { f64::from(log) };
        let floor = f64::from(loudest - 7.0);
        *level = if floor > above { floor } else { above } as f32;
        loudest = if loudest > *level { loudest } else { *level };
        follow = if masked > f64::from(*level) { masked as f32 } else { *level };
        total += value;
    }
    if total < 0.04 {
        return None;
    }
    let mut output = [0.0f32; FEATURES];
    cosine_transform(model, &levels, &mut output[..BANDS]);
    output[0] -= 12.0;
    output[1] -= 4.0;
    cosine_transform(model, correlation, &mut output[BANDS..2 * BANDS]);
    output[2 * BANDS] = (0.01 * (period as f64 - 300.0)) as f32;
    Some(output)
}

#[inline(always)]
fn network<A: Arithmetic>(model: &Model, state: &mut State, work: &mut Work, features: &[f32; FEATURES]) -> (Bands, f32) {
    let mut recent = [0.0f32; 3 * CONV1_IN];
    recent[..2 * CONV1_IN].copy_from_slice(&state.conv1);
    recent[2 * CONV1_IN..].copy_from_slice(features);
    let mut first = [0.0f32; CONV1_OUT];
    A::float_product(&model.conv1, &recent, &mut first);
    add(&mut first, &model.conv1.bias);
    A::tanh(&mut first);
    state.conv1.copy_from_slice(&recent[CONV1_IN..]);

    let mut recent = [0.0f32; NEURONS];
    recent[..2 * CONV1_OUT].copy_from_slice(&state.conv2);
    recent[2 * CONV1_OUT..].copy_from_slice(&first);
    let mut second = [0.0f32; NEURONS];
    integer_layer::<A>(&model.conv2, &recent, &mut second);
    A::tanh(&mut second);
    state.conv2.copy_from_slice(&recent[CONV1_OUT..]);

    let mut input = second;
    for ((input_layer, recurrent_layer), memory) in model.gru.iter().zip(&mut state.gru) {
        integer_layer::<A>(input_layer, &input, &mut work.gate);
        integer_layer::<A>(recurrent_layer, memory, &mut work.recurrent);
        let (gates, fresh) = work.gate.split_at_mut(2 * NEURONS);
        add(gates, &work.recurrent[..2 * NEURONS]);
        A::sigmoid(gates);
        let (update, reset) = gates.split_at(NEURONS);
        for ((value, old), reset) in fresh.iter_mut().zip(&work.recurrent[2 * NEURONS..]).zip(reset) {
            *value += old * reset;
        }
        A::tanh(fresh);
        for ((old, new), update) in memory.iter_mut().zip(fresh.iter()).zip(update) {
            *old = update * *old + (1.0 - update) * new;
        }
        input = *memory;
    }

    let mut gains = [0.0f32; BANDS];
    A::float_product(&model.gains, &input, &mut gains);
    add(&mut gains, &model.gains.bias);
    A::sigmoid(&mut gains);
    let mut voice = [0.0f32; 1];
    A::float_product(&model.voice, &input, &mut voice);
    add(&mut voice, &model.voice.bias);
    A::sigmoid(&mut voice);
    (gains, voice[0])
}

#[inline(always)]
fn integer_layer<A: Arithmetic>(layer: &super::model::IntegerLayer, input: &[f32; NEURONS], output: &mut [f32]) {
    let mut bytes = [0u8; NEURONS];
    A::quantize(input, &mut bytes);
    A::integer_product(layer, &bytes, output);
    add(output, &layer.bias);
    A::add_diagonal(&layer.diagonal, input, output);
}

#[inline(always)]
fn add(values: &mut [f32], other: &[f32]) {
    for (value, more) in values.iter_mut().zip(other) {
        *value += more;
    }
}

/// Puts back the harmonics the noise covered, by mixing in the signal of one period earlier.
#[inline(always)]
fn restore_pitch(state: &mut State, gains: &Bands) {
    let mut amount = [0.0f32; BANDS];
    for (band, value) in amount.iter_mut().enumerate() {
        let (periodic, gain) = (state.correlation[band], gains[band]);
        let mut share = if periodic > gain {
            1.0
        } else {
            let above = periodic * periodic * (1.0 - gain * gain);
            (f64::from(above) / (0.001 + f64::from(gain * gain * (1.0 - periodic * periodic)))) as f32
        };
        share = if 0.0 > share { 0.0 } else { share };
        share = if 1.0 < share { 1.0 } else { share }.sqrt();
        let ratio = (f64::from(state.signal_energy[band]) / (1e-8 + f64::from(state.pitched_energy[band]))).sqrt();
        *value = (f64::from(share) * ratio) as f32;
    }
    let amount = spread(&amount);
    for ((value, earlier), amount) in state.signal.iter_mut().zip(&state.pitched).zip(&amount) {
        value.re += amount * earlier.re;
        value.im += amount * earlier.im;
    }
    let changed = band_energy(&state.signal, &state.signal);
    let level =
        spread(&std::array::from_fn(|band| (f64::from(state.signal_energy[band]) / (1e-8 + f64::from(changed[band]))).sqrt() as f32));
    for (value, level) in state.signal.iter_mut().zip(&level) {
        value.re *= level;
        value.im *= level;
    }
}

#[inline(always)]
fn synthesize(model: &Model, state: &mut State, work: &mut Work, output: &mut [f32; FRAME]) {
    let signal = &state.signal;
    fft::forward(model, &mut work.transform, |i| {
        if i < BINS {
            signal[i]
        } else {
            let mirrored = signal[WINDOW - i];
            Complex { re: mirrored.re, im: -mirrored.im }
        }
    });
    // A forward transform read backwards is the inverse one.
    let sample = |i: usize| WINDOW as f32 * work.transform[(WINDOW - i) % WINDOW].re;
    for i in 0..FRAME {
        output[i] = sample(i) * model.window[i] + state.synthesis[i];
        state.synthesis[i] = sample(FRAME + i) * model.window[FRAME - 1 - i];
    }
}
