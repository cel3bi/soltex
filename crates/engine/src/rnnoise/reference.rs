//! Comparison with the C library.
//!
//! `reference.bin` holds what soltex-rnnoise.dll 0.2 (AVX2) returned for [`signals`]: per frame the speech probability
//! and four output samples. `cargo test -p soltex-engine -- --ignored c_library` compares every sample with the DLL
//! itself when `SOLTEX_RNNOISE_DLL` names one, and rewrites the file when `SOLTEX_RNNOISE_WRITE` is also set.

use super::*;
use std::f64::consts::TAU;

const FRAMES: usize = 300;
const PICKED: [usize; 4] = [37, 161, 290, 451];
static STORED: &[u8] = include_bytes!("../../assets/rnnoise/reference.bin");

struct Random(u32);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        f64::from(self.0) / f64::from(u32::MAX) * 2.0 - 1.0
    }
}

/// A voice made of a gliding pulse train through three resonances, in syllables with pauses between them.
fn voice(samples: usize) -> Vec<f64> {
    let mut resonators = [(500.0, 80.0), (1500.0, 120.0), (2500.0, 160.0)].map(|(hz, width): (f64, f64)| {
        let radius = (-std::f64::consts::PI * width / 48000.0).exp();
        (2.0 * radius * (TAU * hz / 48000.0).cos(), -radius * radius, [0.0f64; 2])
    });
    let mut phase = 0.0;
    (0..samples)
        .map(|i| {
            let time = i as f64 / 48000.0;
            phase += (120.0 + 30.0 * (TAU * 0.7 * time).sin()) / 48000.0;
            let mut value = 0.0;
            if phase >= 1.0 {
                phase -= 1.0;
                value = 1.0;
            }
            for (a, b, past) in &mut resonators {
                let next = 0.05 * value + *a * past[0] + *b * past[1];
                *past = [next, past[0]];
                value = next * 4.0;
            }
            let syllable = (TAU * 3.0 * time).sin().max(0.0).sqrt();
            let pause = if (time * 0.8).fract() < 0.75 { 1.0 } else { 0.0 };
            value * syllable * pause
        })
        .collect()
}

pub(crate) fn signals() -> Vec<(&'static str, Vec<f32>)> {
    let samples = FRAMES * FRAME;
    let mut random = Random(0x2545_F491);
    let white: Vec<f64> = (0..samples).map(|_| random.next()).collect();
    let mut low = [0.0f64; 3];
    let pink: Vec<f64> = (0..samples)
        .map(|_| {
            let value = random.next();
            low[0] = 0.99765 * low[0] + value * 0.099_046;
            low[1] = 0.963 * low[1] + value * 0.296_516_4;
            low[2] = 0.57 * low[2] + value * 1.052_691_3;
            (low[0] + low[1] + low[2] + value * 0.1848) * 0.2
        })
        .collect();
    let mut speech = voice(samples);
    let peak = speech.iter().fold(0.0f64, |peak, value| peak.max(value.abs()));
    speech.iter_mut().for_each(|value| *value *= 0.3 / peak);
    let scaled = |make: &dyn Fn(usize) -> f64| (0..samples).map(|i| (make(i) * f64::from(SCALE)) as f32).collect::<Vec<_>>();
    vec![
        ("white noise at -30 dBFS", scaled(&|i| white[i] * 0.0548)),
        ("pink noise at -30 dBFS", scaled(&|i| pink[i] * 0.1)),
        ("speech-like", scaled(&|i| speech[i])),
        ("speech-like in noise", scaled(&|i| speech[i] + white[i] * 0.02 + pink[i] * 0.03)),
        // Noise, digital silence, a faint hum, a full-scale tone: every branch of the frame loop.
        (
            "silence, hum and full scale",
            scaled(&|i| match i / (samples / 5) {
                0 => white[i] * 0.03,
                1 => 0.0,
                2 => (TAU * 100.0 * i as f64 / 48000.0).sin() * 1e-6,
                3 => (TAU * 440.0 * i as f64 / 48000.0).sin(),
                _ => 0.0,
            }),
        ),
    ]
}

struct Difference {
    peak: f64,
    noise: f64,
    signal: f64,
    voice: f64,
    count: usize,
}

impl Difference {
    fn new() -> Self {
        Self { peak: 0.0, noise: 0.0, signal: 0.0, voice: 0.0, count: 0 }
    }

    fn add(&mut self, ours: f32, theirs: f32) {
        let difference = f64::from(ours) - f64::from(theirs);
        self.peak = self.peak.max(difference.abs() / f64::from(SCALE));
        self.noise += difference * difference;
        self.signal += f64::from(theirs) * f64::from(theirs);
        self.count += 1;
    }

    /// The difference in dB full scale (RMS).
    fn level(&self) -> f64 {
        10.0 * (self.noise / self.count as f64 / f64::from(SCALE).powi(2) + 1e-30).log10()
    }

    /// The reference's own level over the difference, in dB.
    fn ratio(&self) -> f64 {
        10.0 * ((self.signal + 1e-30) / (self.noise + 1e-30)).log10()
    }
}

fn run(kernel: Kernel, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let mut denoiser = Denoiser::with_kernel(kernel);
    let mut output = vec![0.0f32; input.len()];
    let voice = input.as_chunks::<FRAME>().0.iter().zip(output.as_chunks_mut::<FRAME>().0).map(|(x, y)| denoiser.process(x, y)).collect();
    (output, voice)
}

#[test]
fn both_instruction_sets_give_the_same_bits() {
    if Kernel::best() != Kernel::Avx2 {
        return;
    }
    for (name, input) in signals() {
        let (a, voice_a) = run(Kernel::Portable, &input);
        let (b, voice_b) = run(Kernel::Avx2, &input);
        assert!(a.iter().zip(&b).all(|(a, b)| a.to_bits() == b.to_bits()), "{name}: output differs");
        assert!(voice_a.iter().zip(&voice_b).all(|(a, b)| a.to_bits() == b.to_bits()), "{name}: speech probability differs");
    }
}

#[test]
fn stays_close_to_the_stored_output_of_the_c_library() {
    let mut stored = STORED.as_chunks::<4>().0.iter().map(|bytes| f32::from_le_bytes(*bytes));
    for (name, input) in signals() {
        let (output, voice) = run(Kernel::best(), &input);
        let mut difference = Difference::new();
        for (frame, voice) in output.as_chunks::<FRAME>().0.iter().zip(voice) {
            difference.voice = difference.voice.max(f64::from((voice - stored.next().expect("a stored frame")).abs()));
            for at in PICKED {
                difference.add(frame[at], stored.next().expect("a stored sample"));
            }
        }
        println!(
            "  {name}: {:.1} dBFS, {:.1} dB below the signal, speech within {:.5}",
            difference.level(),
            difference.ratio(),
            difference.voice
        );
        assert!(difference.ratio() > 35.0 && difference.voice < 0.05, "{name}: {:.1} dB, {:.4}", difference.ratio(), difference.voice);
    }
    assert!(stored.next().is_none());
}

#[test]
#[ignore = "needs the C library: set SOLTEX_RNNOISE_DLL"]
fn matches_the_c_library() {
    let library = c::Library::load(&std::env::var("SOLTEX_RNNOISE_DLL").expect("SOLTEX_RNNOISE_DLL names soltex-rnnoise.dll"));
    println!("  the C library runs on kernel set {} (2 = AVX2)", library.arch());
    let mut picked = Vec::new();
    for (name, input) in signals() {
        let (theirs, their_voice) = library.run(&input);
        for (kernel, exact) in [(Kernel::Reference, true), (Kernel::Portable, false), (Kernel::best(), false)] {
            let (ours, our_voice) = run(kernel, &input);
            let mut difference = Difference::new();
            ours.iter().zip(&theirs).for_each(|(a, b)| difference.add(*a, *b));
            difference.voice = our_voice.iter().zip(&their_voice).fold(0.0, |worst, (a, b)| f64::from((a - b).abs()).max(worst));
            // The high-pass memory is flushed to zero in digital silence, where the library keeps counting down.
            let same = ours.iter().zip(&theirs).filter(|(a, b)| (**a - **b).abs() < 1e-12).count();
            println!(
                "  {name}, {kernel:?}: {:.1} dBFS RMS, {:.1} dB below the signal, peak {:.2e}, speech within {:.6}, {:.2}% of samples identical",
                difference.level(),
                difference.ratio(),
                difference.peak,
                difference.voice,
                same as f64 * 100.0 / ours.len() as f64
            );
            assert!(!exact || library.arch() != 2 || same == ours.len(), "{name}: the shared arithmetic no longer matches to the bit");
        }
        for (frame, voice) in theirs.as_chunks::<FRAME>().0.iter().zip(their_voice) {
            picked.extend(voice.to_le_bytes());
            picked.extend(PICKED.iter().flat_map(|&at| frame[at].to_le_bytes()));
        }
    }
    if std::env::var_os("SOLTEX_RNNOISE_WRITE").is_some() {
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/rnnoise/reference.bin"), picked).expect("the file is writable");
    }
}

#[test]
#[ignore = "a measurement: run it alone, in release"]
fn cost_per_frame() {
    let input = &signals()[3].1;
    type Step<'a> = Box<dyn FnMut(&[f32; FRAME], &mut [f32; FRAME]) + 'a>;
    let time = |mut step: Step<'_>| {
        let mut output = [0.0f32; FRAME];
        let mut best = f64::MAX;
        for _ in 0..12 {
            let started = std::time::Instant::now();
            input.as_chunks::<FRAME>().0.iter().for_each(|frame| step(frame, &mut output));
            best = best.min(started.elapsed().as_secs_f64() * 1e6 / FRAMES as f64);
        }
        best
    };
    for kernel in [Kernel::Portable, Kernel::best()] {
        let mut denoiser = Denoiser::with_kernel(kernel);
        let cost = time(Box::new(move |x, y| {
            denoiser.process(x, y);
        }));
        println!("  {kernel:?}: {cost:.1} us per 10 ms frame ({:.2}% of a core)", cost / 100.0);
    }
    if let Ok(path) = std::env::var("SOLTEX_RNNOISE_DLL") {
        let library = c::Library::load(&path);
        let state = library.create();
        let cost = time(Box::new(|x, y| {
            library.process(state, x, y);
        }));
        println!("  C library: {cost:.1} us per 10 ms frame ({:.2}% of a core)", cost / 100.0);
        library.destroy(state);
    }
}

mod c {
    use super::FRAME;
    use std::ffi::c_void;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{HSTRING, PCSTR, s};

    type Export = unsafe extern "system" fn() -> isize;

    pub(super) struct Library {
        create: unsafe extern "C" fn(*const c_void) -> *mut c_void,
        destroy: unsafe extern "C" fn(*mut c_void),
        process: unsafe extern "C" fn(*mut c_void, *mut f32, *const f32) -> f32,
        arch: unsafe extern "C" fn() -> i32,
    }

    impl Library {
        pub(super) fn load(path: &str) -> Self {
            // SAFETY: the names and signatures are those of rnnoise.h 0.2; the library stays loaded until the test ends.
            unsafe {
                let module = LoadLibraryW(&HSTRING::from(path)).expect("the C library loads");
                let find = |name: PCSTR, module: HMODULE| GetProcAddress(module, name).expect("the C library exports it");
                Self {
                    create: std::mem::transmute::<Export, unsafe extern "C" fn(*const c_void) -> *mut c_void>(find(
                        s!("rnnoise_create"),
                        module,
                    )),
                    destroy: std::mem::transmute::<Export, unsafe extern "C" fn(*mut c_void)>(find(s!("rnnoise_destroy"), module)),
                    process: std::mem::transmute::<Export, unsafe extern "C" fn(*mut c_void, *mut f32, *const f32) -> f32>(find(
                        s!("rnnoise_process_frame"),
                        module,
                    )),
                    arch: std::mem::transmute::<Export, unsafe extern "C" fn() -> i32>(find(s!("rnn_select_arch"), module)),
                }
            }
        }

        pub(super) fn arch(&self) -> i32 {
            // SAFETY: takes nothing and returns a number.
            unsafe { (self.arch)() }
        }

        pub(super) fn create(&self) -> *mut c_void {
            // SAFETY: a null model asks for the built-in one.
            unsafe { (self.create)(std::ptr::null()) }
        }

        pub(super) fn destroy(&self, state: *mut c_void) {
            // SAFETY: `state` came from `create` and is not used again.
            unsafe { (self.destroy)(state) }
        }

        pub(super) fn process(&self, state: *mut c_void, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> f32 {
            // SAFETY: both buffers hold one frame and `state` is alive.
            unsafe { (self.process)(state, output.as_mut_ptr(), input.as_ptr()) }
        }

        pub(super) fn run(&self, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
            let state = self.create();
            let mut output = vec![0.0f32; input.len()];
            let frames = input.as_chunks::<FRAME>().0.iter().zip(output.as_chunks_mut::<FRAME>().0);
            let voice = frames.map(|(x, y)| self.process(state, x, y)).collect();
            self.destroy(state);
            (output, voice)
        }
    }
}
