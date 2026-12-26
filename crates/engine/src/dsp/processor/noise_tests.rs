//! Noise suppression, learned noise removal, and changes while sound is running.

use super::tests::{everything, latency, near, run, run_with};
use super::*;
use crate::settings::*;
use crate::testing::*;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

const SECOND: usize = RATE as usize;

fn suppressing(noise_floor_db: f64, reduction_db: f64, smooth_residual: bool) -> DspSettings {
    DspSettings { noise_suppression: SuppressorSettings { enabled: true, noise_floor_db, reduction_db, smooth_residual }, ..unity() }
}

fn neural(maximum_reduction_db: f64) -> DspSettings {
    DspSettings { neural_noise_removal: NeuralSettings { enabled: true, maximum_reduction_db }, ..unity() }
}

fn sum(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(a, b)| a + b).collect()
}

#[test]
fn suppressor_lowers_steady_noise_and_keeps_the_tone() {
    let settings = suppressing(-40.0, 24.0, false);
    // Flat noise, as in the measurement this is compared with.
    let mut random = Random::new(7261);
    let noise: Vec<f32> = (0..3 * SECOND).map(|_| (random.between(-1.0, 1.0) * 0.01 * 3f64.sqrt()) as f32).collect();
    let quieter = db(rms(&run(RATE, 1, &settings, &noise)[SECOND..]) / rms(&noise[SECOND..]));
    let clean = tone(1000.0, 0.1, 3 * SECOND, RATE);
    let output = run(RATE, 1, &settings, &sum(&noise, &clean));
    let delay = latency(RATE, &settings);
    let kept = db(amplitude(&output[SECOND..], 1000.0, RATE) / 0.1);
    let rest: Vec<f32> = output[SECOND..].iter().zip(&clean[SECOND - delay..]).map(|(output, clean)| output - clean).collect();
    let cleaner = db(0.01 / rms(&rest));
    println!("suppressor: noise {quieter:.2} dB, tone {kept:.4} dB, signal to noise {cleaner:.2} dB better, {delay} frames");
    assert!(quieter < -9.0 && kept.abs() < 0.01 && cleaner > 8.5 && delay == 1024);
}

#[test]
fn suppressor_without_reduction_is_a_plain_delay() {
    for rate in [8000, 16000, 44100, 48000, 96000, 192_000] {
        for smooth in [false, true] {
            let input = white(rate as usize, 0.05, 7);
            let mut processor = Processor::new(rate, 1, &suppressing(-40.0, 0.0, smooth)).unwrap();
            let delay = processor.control().latency();
            // Settings that change while it runs must not lose what it holds.
            let mut output = input.clone();
            for (number, block) in output.chunks_mut(137).enumerate() {
                if number == 20 {
                    processor.control().update(&suppressing(-45.0, 0.0, smooth)).unwrap();
                }
                processor.process(block);
            }
            assert!(output[..delay].iter().all(|sample| sample.abs() < 1e-7), "{rate} Hz");
            assert!(output[delay..].iter().zip(&input).all(|(output, input)| (output - input).abs() < 1e-6), "{rate} Hz");
        }
    }
}

/// How uneven the power in single frequencies is over time: about 9 for noise, far more for warbling leftovers.
fn unevenness(samples: &[f32]) -> f64 {
    const SIZE: usize = 512;
    let table: Vec<(f64, f64)> = (0..SIZE).map(|i| (TAU * i as f64 / SIZE as f64).sin_cos()).collect();
    let mut powers = Vec::new();
    for block in samples.as_chunks::<SIZE>().0 {
        for bin in (20..200).step_by(2) {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, &sample) in block.iter().enumerate() {
                let value = f64::from(sample) * (0.5 - 0.5 * table[i].1);
                let (sin, cos) = table[bin * i % SIZE];
                re += value * cos;
                im -= value * sin;
            }
            powers.push(re * re + im * im);
        }
    }
    let average = |value: &dyn Fn(f64) -> f64| powers.iter().map(|&power| value(power)).sum::<f64>() / powers.len() as f64;
    let mean = average(&|power| power);
    average(&|power| (power - mean).powi(4)) / average(&|power| (power - mean).powi(2)).powi(2)
}

#[test]
fn smooth_residual_leaves_no_warbling() {
    let level = linear(-50.0);
    let noise = white(4 * SECOND, level, 11);
    let mixture = sum(&white(4 * SECOND, level, 12), &tone(440.0, 0.03, 4 * SECOND, RATE));
    let measure = |smooth| {
        let settings = suppressing(-50.0, 18.0, smooth);
        let output = run(RATE, 1, &settings, &noise);
        let kept = db(amplitude(&run(RATE, 1, &settings, &mixture)[SECOND..3 * SECOND], 440.0, RATE) / 0.03);
        (db(rms(&output[SECOND..]) / rms(&noise[SECOND..])), unevenness(&output[SECOND..]), kept)
    };
    let (plain, smooth, input) = (measure(false), measure(true), unevenness(&noise[SECOND..]));
    println!(
        "suppressor unevenness: noise {input:.2}, plain {:.2} ({:.1} dB), smooth {:.2} ({:.1} dB)",
        plain.1, plain.0, smooth.1, smooth.0
    );
    assert!(plain.1 > 1.4 * input && smooth.1 < 1.2 * input);
    assert!(smooth.0 < plain.0 && smooth.2.abs() < 0.05);
}

#[test]
fn noise_removal_silences_steady_noise() {
    for rate in [44100, 48000, 96000] {
        for (name, make) in [("white", white as fn(usize, f64, u64) -> Vec<f32>), ("pink", pink)] {
            for level in [-30.0, -50.0] {
                let input = make(rate as usize * 6, linear(level), 31);
                let output = run(rate, 1, &neural(100.0), &input);
                let removed = db(rms(&output[2 * rate as usize..]) / rms(&input[2 * rate as usize..]));
                println!("noise removal at {rate} Hz, {name} noise at {level} dBFS: {removed:.1} dB");
                assert!(removed < -40.0, "{rate} Hz, {name}, {level} dBFS: {removed} dB");
            }
        }
    }
}

#[test]
fn noise_removal_stops_at_the_chosen_amount() {
    for rate in [44100, 48000] {
        let input = white(rate as usize * 4, 0.0316, 32);
        for cap in [3.0, 6.0, 12.0, 24.0, 40.0] {
            let output = run(rate, 1, &neural(cap), &input);
            near(-db(rms(&output[2 * rate as usize..]) / rms(&input[2 * rate as usize..])), cap, 0.5);
        }
    }
}

#[test]
fn noise_removal_is_exactly_as_late_as_it_says() {
    for (rate, known) in [
        (8000, Some(303)),
        (16000, None),
        (22050, None),
        (32000, None),
        (44100, Some(1386)),
        (48000, Some(1439)),
        (88200, None),
        (96000, Some(3006)),
        (192_000, Some(6012)),
    ] {
        // This quiet, the network hands its input through unchanged, so the delay can be measured on noise.
        let input = white(rate as usize * 3 / 2, 3e-7, 34);
        let output = run(rate, 1, &neural(100.0), &input);
        let delay = latency(rate, &neural(100.0));
        assert!(known.is_none_or(|known| delay == known), "{rate} Hz: {delay}");
        let from = rate as usize / 2;
        let alike =
            |lag: usize| -> f64 { output[from..].iter().zip(&input[from - lag..]).map(|(a, b)| f64::from(*a) * f64::from(*b)).sum() };
        let strongest = alike(delay);
        for lag in (0..rate as usize / 10).filter(|&lag| lag != delay && (lag.abs_diff(delay) < 200 || lag % 7 == 0)) {
            assert!(alike(lag) < strongest, "{rate} Hz: {lag} frames fit better than {delay}");
        }
        // Without any reduction it is the input itself.
        let output = run(rate, 1, &neural(0.0), &input);
        assert!(output[..delay].iter().all(|&sample| sample == 0.0) && output[delay..] == input[..input.len() - delay], "{rate} Hz");
    }
}

#[test]
fn noise_removal_keeps_running_through_other_changes() {
    let rate = 44100;
    let mono = pink(rate as usize * 2, 0.03, 36);
    let stereo = spread(&mono, 2);
    let settings = neural(30.0);
    let steady = run(rate, 2, &settings, &stereo);
    let changed = run_with(rate, 2, &settings, &stereo, |control, block| {
        if block % 25 == 10 {
            let compressor = CompressorSettings { threshold_db: -20.0 - (block % 7) as f64, ..Default::default() };
            control.update(&DspSettings { compressor, ..settings }).unwrap();
        }
    });
    assert!(changed == steady);
    // One input for both channels is cleaned once, and splits up again without a seam.
    let selected = run(rate, 2, &DspSettings { input_channel: Some(0), ..settings }, &stereo);
    assert!(selected == spread(&run(rate, 1, &settings, &mono), 2));
    let switching = run_with(rate, 2, &settings, &stereo, |control, block| {
        if block % 20 == 7 {
            control.update(&DspSettings { input_channel: (block % 40 == 7).then_some(0), ..settings }).unwrap();
        }
    });
    assert!(switching == steady);
    let capped = run_with(rate, 2, &settings, &stereo, |control, block| {
        if block == 100 {
            control.update(&neural(6.0)).unwrap();
        }
    });
    let first = 100 * 441 * 2;
    assert!(capped[..first] == steady[..first] && (capped[first] - steady[first]).abs() < 0.01);
    for rate in [44100, 48000] {
        assert!(run(rate, 2, &neural(100.0), &vec![0.0; rate as usize]).iter().all(|&sample| sample == 0.0));
    }
}

/// Speech is what must survive: the made-up voice the network is compared on, with noise in and between the words.
#[test]
fn noise_removal_keeps_a_voice() {
    let signals = crate::rnnoise::reference_signals();
    let samples = |name: &str| -> Vec<f32> {
        let (_, samples) = signals.iter().find(|(signal, _)| *signal == name).unwrap();
        samples.iter().map(|sample| sample / crate::rnnoise::SCALE).collect()
    };
    let (clean, noisy) = (samples("speech-like"), samples("speech-like in noise"));
    let output = run(RATE, 1, &neural(100.0), &noisy);
    let delay = latency(RATE, &neural(100.0));
    let energy = |samples: &[f32]| samples.iter().map(|&sample| f64::from(sample).powi(2)).sum::<f64>();
    let loudest = clean.chunks(960).map(energy).fold(0.0, f64::max);
    let (mut spoken, mut kept, mut noise, mut left) = (0.0, 0.0, 0.0, 0.0);
    for (number, frame) in clean.as_chunks::<960>().0.iter().enumerate().skip(50) {
        let start = number * 960;
        let Some(output) = output.get(start + delay..start + delay + 960) else { break };
        if energy(frame) > loudest * 1e-2 {
            spoken += energy(frame);
            kept += energy(output);
        } else if energy(frame) < loudest * 1e-7 {
            noise += energy(&noisy[start..start + 960]);
            left += energy(output);
        }
    }
    let (kept, left) = (10.0 * (kept / spoken).log10(), 10.0 * (left / noise).log10());
    println!("noise removal: a voice changes by {kept:.2} dB, the noise between words by {left:.1} dB");
    assert!(kept.abs() < 3.0 && left < -20.0);
}

type Change = Box<dyn FnMut(&ProcessorControl, usize)>;

/// Switches to `settings` after a second.
fn to(settings: DspSettings) -> Change {
    Box::new(move |control, block| {
        if block == 100 {
            control.update(&settings).unwrap();
        }
    })
}

/// New settings every 10 ms for 0.4 s, as when a slider is dragged.
fn dragged(settings: impl Fn(f64) -> DspSettings + 'static) -> Change {
    Box::new(move |control, block| {
        if (100..140).contains(&block) {
            control.update(&settings((block - 99) as f64 / 40.0)).unwrap();
        }
    })
}

#[test]
fn no_change_makes_a_click() {
    let peak = |hz, gain, q| with_band(&unity(), 2, EqBand::new(FilterType::Peak, hz, gain, q));
    let compressor =
        CompressorSettings { enabled: true, threshold_db: -30.0, ratio: 4.0, attack_ms: 10.0, release_ms: 120.0, makeup_db: 0.0 };
    let compressed = |compressor| DspSettings { compressor, ..unity() };
    let louder = CompressorSettings { makeup_db: 6.0, ..compressor };
    let limited = DspSettings { limiter: LimiterSettings { enabled: true, ..Default::default() }, ..unity() };
    let gate = GateSettings { enabled: true, threshold_db: -6.0, ..Default::default() };
    let wide = StereoSettings { enabled: true, width: 2.0, ..Default::default() };
    let mut without_high_pass = colourful();
    without_high_pass.bands[0].bypass = true;
    let high_pass = with_band(&unity(), 2, EqBand::new(FilterType::HighPass, 125.0, 0.0, FRAC_1_SQRT_2));
    let scenarios: [(&str, DspSettings, usize, Change); 18] = [
        ("band up 9 dB", unity(), 1, to(peak(125.0, 9.0, 1.4))),
        ("band edited", colourful(), 1, to(with_band(&colourful(), 7, EqBand::new(FilterType::Peak, 3000.0, 6.0, 1.0)))),
        ("band level dragged", unity(), 1, dragged(move |way| peak(125.0, 12.0 * way, 1.4))),
        ("band frequency dragged", unity(), 1, dragged(move |way| peak(60.0 * (400f64 / 60.0).powf(way), 9.0, 2.0))),
        ("equalizer bypassed", colourful(), 1, to(DspSettings { eq_bypass: true, ..colourful() })),
        ("high-pass bypassed", colourful(), 1, to(without_high_pass)),
        ("peak becomes high-pass", peak(125.0, 9.0, 1.4), 1, to(high_pass)),
        ("compressor on", compressed(CompressorSettings { enabled: false, ..louder }), 1, to(compressed(louder))),
        ("make-up", compressed(compressor), 1, to(compressed(louder))),
        ("threshold", compressed(compressor), 1, to(compressed(CompressorSettings { threshold_db: -50.0, ..compressor }))),
        ("suppression on", unity(), 1, to(suppressing(-60.0, 12.0, false))),
        ("suppression off", suppressing(-60.0, 12.0, false), 1, to(unity())),
        ("limiter on", unity(), 1, to(limited)),
        ("limiter off", limited, 1, to(unity())),
        ("mute", unity(), 1, to(DspSettings { mute: true, ..unity() })),
        ("gain up 6 dB", unity(), 1, to(DspSettings { gain_db: 6.0, ..unity() })),
        ("gate on", unity(), 1, to(DspSettings { gate, ..unity() })),
        ("width", unity(), 2, to(DspSettings { stereo: wide, ..unity() })),
    ];
    let mut worst = (f64::MIN, "");
    for (name, start, channels, change) in scenarios {
        let input = spread(&tone(100.0, 0.25, 200 * 480, RATE), channels);
        let output = run_with(RATE, channels, &start, &input, change);
        let part = |from: usize, to: usize| sharpest_bend(&output[from * channels..to * channels], channels);
        let (steady, change) = (part(60 * 480, 99 * 480), part(100 * 480 - 4, 160 * 480));
        let excess = db(change / steady);
        if excess > worst.0 {
            worst = (excess, name);
        }
        assert!(excess <= 12.0 && db(change / 0.25) <= -60.0, "{name}: {excess:.1} dB sharper than before, {:.1} dB", db(change / 0.25));
    }
    println!("changes: the sharpest is \"{}\", {:.1} dB above the steady tone", worst.1, worst.0);
}

#[test]
fn switching_noise_removal_makes_no_click() {
    // 100 Hz passes the network, so it sounds before and after; 1 kHz is removed, so a change of the cap is all there is.
    let suppressed = suppressing(-60.0, 12.0, false);
    let both = DspSettings { neural_noise_removal: neural(100.0).neural_noise_removal, ..suppressed };
    let with_limiter = DspSettings { limiter: LimiterSettings { enabled: true, ..Default::default() }, ..neural(100.0) };
    let mut worst = (f64::MIN, f64::MIN);
    for (name, start, change, frequency) in [
        ("on", unity(), neural(100.0), 100.0),
        ("off", neural(100.0), unity(), 100.0),
        ("on before the suppressor", suppressed, both, 100.0),
        ("off before the suppressor", both, suppressed, 100.0),
        ("on with the limiter", unity(), with_limiter, 100.0),
        ("cap 100 to 0", neural(100.0), neural(0.0), 1000.0),
        ("cap 0 to 100", neural(0.0), neural(100.0), 1000.0),
        ("cap 100 to 12", neural(100.0), neural(12.0), 1000.0),
    ] {
        let output = run_with(RATE, 1, &start, &tone(frequency, 0.25, 220 * 480, RATE), to(change));
        let part = &output[100 * 480 - 4..180 * 480];
        let angle = TAU * frequency / f64::from(RATE);
        let bend = db(sharpest_bend(part, 1) / (0.25 * angle * angle));
        let step = db(largest_step(part) / (0.25 * 2.0 * (angle / 2.0).sin()));
        worst = (worst.0.max(bend), worst.1.max(step));
        assert!(bend <= 6.0 && step <= 1.0, "{name}: bend {bend:.1} dB, step {step:.2} dB above the tone's own");
    }
    println!("noise removal changes: bend {:.1} dB, step {:.2} dB above the tone's own", worst.0, worst.1);
}

#[test]
fn a_newer_change_replaces_one_that_still_waits() {
    let mut processor = Processor::new(RATE, 1, &unity()).unwrap();
    let control = processor.control();
    let mut block = [0.1; 48];
    for settings in [neural(100.0), suppressing(-60.0, 12.0, false), neural(50.0), unity()] {
        control.update(&settings).unwrap();
        processor.process(&mut block);
    }
    let mut output = vec![0.1; SECOND];
    processor.process(&mut output);
    assert_eq!(control.latency(), 0);
    near(f64::from(output[SECOND - 1]), 0.1, 1e-7);
}

#[test]
#[ignore = "measures time; run alone in release mode"]
fn processing_cost() {
    let input = pink(10 * SECOND, 0.03, 41);
    for (name, rate, settings) in [
        ("plain chain", 48000, colourful()),
        ("noise removal", 48000, neural(100.0)),
        ("noise removal", 44100, neural(100.0)),
        ("noise removal", 96000, neural(100.0)),
        ("everything", 48000, everything()),
    ] {
        let mut processor = Processor::new(rate, 1, &settings).unwrap();
        let mut samples = input.clone();
        let mut best = f64::MAX;
        for _ in 0..5 {
            samples.copy_from_slice(&input);
            let clock = std::time::Instant::now();
            samples.chunks_mut(rate as usize / 100).for_each(|block| processor.process(block));
            best = best.min(clock.elapsed().as_secs_f64());
        }
        println!("{name} at {rate} Hz: {:.2}% of a core per channel", best / (samples.len() as f64 / f64::from(rate)) * 100.0);
    }
}
