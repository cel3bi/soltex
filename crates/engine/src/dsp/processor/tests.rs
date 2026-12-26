use super::super::frequency_response;
use super::*;
use crate::settings::*;
use crate::testing::*;

const SECOND: usize = RATE as usize;

pub(super) fn run(rate: u32, channels: usize, settings: &DspSettings, input: &[f32]) -> Vec<f32> {
    run_with(rate, channels, settings, input, |_, _| {})
}

/// Processes in blocks of 10 ms and calls `change` before each.
pub(super) fn run_with(
    rate: u32,
    channels: usize,
    settings: &DspSettings,
    input: &[f32],
    mut change: impl FnMut(&ProcessorControl, usize),
) -> Vec<f32> {
    let mut processor = Processor::new(rate, channels, settings).unwrap();
    let control = processor.control();
    let mut output = input.to_vec();
    for (number, block) in output.chunks_mut(rate as usize / 100 * channels).enumerate() {
        change(&control, number);
        processor.process(block);
    }
    output
}

pub(super) fn latency(rate: u32, settings: &DspSettings) -> usize {
    Processor::new(rate, 1, settings).unwrap().control().latency()
}

fn constant(value: f32, count: usize) -> Vec<f32> {
    vec![value; count]
}

#[track_caller]
pub(super) fn near(actual: f64, expected: f64, tolerance: f64) {
    assert!((actual - expected).abs() <= tolerance, "expected {expected} ± {tolerance}, got {actual}");
}

#[test]
fn neutral_settings_change_nothing_and_channels_stay_apart() {
    let input = tone(1000.0, 0.1, SECOND, RATE);
    assert!(run(RATE, 1, &unity(), &input) == input);
    let stereo: Vec<f32> = input.iter().flat_map(|&sample| [sample, 0.0]).collect();
    let output = run(RATE, 2, &with_band(&unity(), 5, EqBand::new(FilterType::Peak, 1000.0, 6.0, DEFAULT_Q)), &stereo);
    assert!(channel(&output, 2, 1).iter().all(|&sample| sample == 0.0));
    near(f64::from(run(RATE, 1, &DspSettings::default(), &[0.5])[0]), 0.250_593_6, 1e-6);
}

#[test]
fn level_is_in_decibels_and_mute_is_smooth() {
    let mut processor = Processor::new(RATE, 1, &DspSettings { gain_db: -6.0, ..unity() }).unwrap();
    let control = processor.control();
    let mut samples = constant(0.5, SECOND);
    processor.process(&mut samples);
    near(f64::from(samples[SECOND - 1]), 0.250_593_6, 1e-6);
    control.update(&DspSettings { mute: true, ..unity() }).unwrap();
    samples.fill(0.5);
    processor.process(&mut samples);
    assert!(samples[0] > 0.25 && samples[0] < 0.251 && samples[SECOND - 1].abs() < 1e-8);
    control.update(&unity()).unwrap();
    samples.fill(0.5);
    processor.process(&mut samples);
    assert!(samples[0] < 0.001);
    near(f64::from(samples[SECOND - 1]), 0.5, 1e-6);
}

/// The analog filters from the RBJ cookbook at the frequency the digital one maps to.
fn analog(band: &EqBand, frequency: f64, rate: u32) -> f64 {
    let rate = f64::from(rate);
    let w = (PI * frequency / rate).tan() / (PI * band.frequency_hz / rate).tan();
    let (a, q) = (10f64.powf(band.gain_db / 40.0), band.q);
    let (root, square) = (a.sqrt(), -w * w);
    // Each as (real, imaginary) of the numerator and the denominator.
    let (over, under) = match band.kind {
        FilterType::LowPass => ((1.0, 0.0), (square + 1.0, w / q)),
        FilterType::HighPass => ((square, 0.0), (square + 1.0, w / q)),
        FilterType::Notch => ((square + 1.0, 0.0), (square + 1.0, w / q)),
        FilterType::Peak => ((square + 1.0, w * a / q), (square + 1.0, w / (a * q))),
        FilterType::LowShelf => ((a * (square + a), a * root / q * w), (a * square + 1.0, root / q * w)),
        FilterType::HighShelf => ((a * (a * square + 1.0), a * root / q * w), (square + a, root / q * w)),
    };
    db(over.0.hypot(over.1) / under.0.hypot(under.1))
}

#[test]
fn equalizer_and_its_curve_match_the_analog_filters() {
    let (mut worst_curve, mut worst_sound) = (0.0f64, 0.0f64);
    for rate in [44100, 48000, 88200, 96000, 192_000] {
        for kind in FilterType::ALL {
            let r = f64::from(rate);
            for (frequency, gain, q) in
                [(31.0, 12.0, 4.0), (1000.0, -9.0, 0.5), (r * 0.4, 6.0, 1.0), (125.0, 24.0, 20.0), (8000.0, -24.0, 0.1)]
            {
                let shaped = matches!(kind, FilterType::Peak | FilterType::LowShelf | FilterType::HighShelf);
                let band = EqBand::new(kind, frequency, if shaped { gain } else { 0.0 }, q);
                assert!(super::super::biquad::Coefficients::new(&band, rate).is_stable(), "{band:?} at {rate}");
                let settings = with_band(&unity(), 5, band);
                let highest = r * 0.499 * 0.98;
                let mut probes: Vec<f64> =
                    [0.1, 0.5, 0.9, 1.0, 1.1, 2.0, 10.0].map(|ratio| (frequency * ratio).clamp(15.0, highest)).to_vec();
                probes.push(highest.min(20000.0));
                let curve = frequency_response(&settings, rate, &probes).unwrap();
                for (&probe, curve) in probes.iter().zip(curve) {
                    let expected = analog(&band, probe, rate);
                    if expected > -60.0 {
                        worst_curve = worst_curve.max((curve - expected).abs());
                    }
                }
                if rate <= 48000 {
                    // Quiet enough that nothing reaches the ceiling, long enough for the sharpest band to settle.
                    let probe = (frequency * 1.1).min(highest);
                    let output = run(rate, 1, &settings, &tone(probe, 0.01, 2 * rate as usize, rate));
                    let expected = analog(&band, probe, rate);
                    if expected > -60.0 {
                        let measured = db(amplitude(&output[rate as usize..], probe, rate) / 0.01);
                        worst_sound = worst_sound.max((measured - expected).abs());
                    }
                }
            }
        }
    }
    println!("equalizer: curve within {worst_curve:.1e} dB, sound within {worst_sound:.4} dB of the analog filters");
    assert!(worst_curve < 1e-6 && worst_sound < 0.1);
}

#[test]
fn all_ten_bands_count_and_bypass_leaves_them_out() {
    let settings = DspSettings { bands: Bands([EqBand::new(FilterType::Peak, 1000.0, 1.0, 3.0); BAND_COUNT]), ..unity() };
    let level = |settings: &DspSettings| {
        let output = run(RATE, 1, settings, &tone(1000.0, 0.01, SECOND, RATE));
        db(amplitude(&output[SECOND / 2..], 1000.0, RATE) / 0.01)
    };
    near(level(&settings), 10.0, 0.03);
    near(frequency_response(&settings, RATE, &[1000.0]).unwrap()[0], 10.0, 1e-9);
    near(level(&DspSettings { eq_bypass: true, ..settings }), 0.0, 1e-6);
    let mut one_off = settings;
    one_off.bands[4].bypass = true;
    near(level(&one_off), 9.0, 0.03);
    assert_eq!(frequency_response(&DspSettings { eq_bypass: true, ..settings }, RATE, &[1000.0]).unwrap(), [0.0]);
    assert!(frequency_response(&settings, RATE, &[24000.0]).is_err());
}

#[test]
fn equalizer_stays_stable_at_its_limits() {
    let mut random = Random::new(4242);
    for rate in [44100, 48000, 88200, 96000, 192_000] {
        let r = f64::from(rate);
        let band = |hz: f64, gain, q, kind| EqBand::new(kind, hz, gain, q);
        let quiet = DspSettings { headroom_db: -30.0, gain_db: -40.0, ..unity() };
        let bands = [
            band(10.0, 24.0, 20.0, FilterType::Peak),
            band(r * 0.49, 24.0, 20.0, FilterType::Peak),
            band(r * 0.49, -24.0, 0.1, FilterType::HighShelf),
            band(10.0, 24.0, 0.1, FilterType::LowShelf),
            band(r * 0.49, 0.0, 20.0, FilterType::LowPass),
            band(10.0, 0.0, 20.0, FilterType::HighPass),
            band(r * 0.49, 0.0, 20.0, FilterType::Notch),
            band(r * 0.25, -24.0, 20.0, FilterType::Peak),
            band(r * 0.1, 24.0, 20.0, FilterType::HighShelf),
            band(100.0, 24.0, 20.0, FilterType::LowShelf),
        ];
        let mut processor = Processor::new(rate, 1, &DspSettings { bands: Bands(bands), ..quiet }).unwrap();
        let control = processor.control();
        let dry = white(rate as usize / 20, 0.05, 3);
        let mut noise = dry.clone();
        for _ in 0..40 {
            noise.copy_from_slice(&dry);
            processor.process(&mut noise);
            let bands = std::array::from_fn(|_| EqBand {
                frequency_hz: 10.0 * (r * 0.049).powf(random.next()),
                gain_db: random.between(-24.0, 24.0),
                q: 0.1 * 200f64.powf(random.next()),
                kind: FilterType::ALL[(random.next() * 6.0) as usize],
                bypass: random.next() < 0.2,
            });
            control.update(&DspSettings { bands: Bands(bands), ..quiet }).unwrap();
        }
        processor.process(&mut white(rate as usize, 0.05, 9));
        // The output is always clamped, so a filter that ran away shows in the counters. 70 dB down, nothing regular can.
        assert_eq!((control.repaired_samples(), control.limited_samples()), (0, 0), "{rate} Hz");
    }
}

#[test]
fn compressor_follows_its_curve_and_times() {
    for (threshold_db, ratio, makeup_db) in [(-20.0, 4.0, 3.0), (-30.0, 10.0, 0.0), (-10.0, 2.0, 6.0)] {
        let compressor = CompressorSettings { enabled: true, threshold_db, ratio, attack_ms: 10.0, release_ms: 100.0, makeup_db };
        for step in 0..=12 {
            let input = -60.0 + 5.0 * f64::from(step);
            let expected = if input <= threshold_db { input } else { threshold_db + (input - threshold_db) / ratio } + makeup_db;
            if expected <= 0.0 {
                let settings = DspSettings { compressor, output_ceiling: 1.0, ..unity() };
                let output = run(RATE, 1, &settings, &constant(linear(input) as f32, 2 * SECOND));
                near(db(f64::from(output[2 * SECOND - 1])), expected, 0.01);
            }
        }
    }
    let compressor =
        CompressorSettings { enabled: true, threshold_db: -20.0, ratio: 4.0, attack_ms: 10.0, release_ms: 100.0, makeup_db: 0.0 };
    let input = [constant(0.5, SECOND), constant(0.01, SECOND)].concat();
    let output = run(RATE, 1, &DspSettings { compressor, ..unity() }, &input);
    assert!(output[0] > 0.49 && output[SECOND] < 0.004, "attack and release take time");
    near(f64::from(output[SECOND - 1]), 0.149_534_88, 2e-4);
    near(f64::from(output[2 * SECOND - 1]), 0.01, 1e-6);
}

#[test]
fn gate_holds_closes_and_opens_when_it_should() {
    let gate = GateSettings {
        enabled: true,
        threshold_db: -30.0,
        hysteresis_db: 6.0,
        attack_ms: 5.0,
        hold_ms: 100.0,
        release_ms: 20.0,
        closed_gain_db: -100.0,
    };
    let half = SECOND / 2;
    let input =
        [constant(0.1, half), constant(0.001, SECOND), constant(0.025, half), constant(0.1, half), constant(0.025, SECOND)].concat();
    let output = run(RATE, 1, &DspSettings { gate, ..unity() }, &input);
    let (quiet, between, loud) = (half, half + SECOND, SECOND + 2 * half);
    assert!(output[quiet + SECOND / 20] > 0.0009, "held open");
    assert!(output[between - 1] < 2e-8, "closed");
    assert!(output[loud - 1] < 1e-6, "stays closed below the opening level");
    assert!(output[loud] < 0.001 && output[loud + half - 1] > 0.099, "opens over the attack time");
    near(f64::from(output[output.len() - 1]), 0.025, 1e-6);

    let gate = GateSettings { attack_ms: 1.0, closed_gain_db: -80.0, ..gate };
    let input = [constant(0.1, half), constant(0.001, half), constant(0.1, half)].concat();
    let output = run(RATE, 1, &DspSettings { gate, ..unity() }, &input);
    let milliseconds = |frames: usize| frames as f64 * 1000.0 / f64::from(RATE);
    let closed = milliseconds(output[half..].iter().position(|&sample| sample < 0.0005).unwrap());
    // The detector needs 30 ms · ln(10^0.5) to fall 10 dB, then the hold, then the release to -6 dB.
    let expected = 30.0 * 10f64.sqrt().ln() + 100.0 + 20.0 * 2f64.ln();
    let opened = milliseconds(output[2 * half..].iter().position(|&sample| sample > 0.05).unwrap());
    println!("gate: -6 dB after {closed:.1} ms (expected {expected:.1}), open again in {opened:.2} ms");
    near(closed, expected, 2.0);
    assert!(opened < 2.0);
}

#[test]
fn expander_lowers_only_the_quiet() {
    let noise_attenuation = |maximum_attenuation_db| ExpanderSettings {
        enabled: true,
        threshold_db: -40.0,
        ratio: 2.0,
        maximum_attenuation_db,
        attack_ms: 5.0,
        release_ms: 50.0,
    };
    let input = [constant(0.001, SECOND), constant(0.1, SECOND)].concat();
    let output = run(RATE, 1, &DspSettings { noise_attenuation: noise_attenuation(24.0), ..unity() }, &input);
    near(f64::from(output[SECOND - 1]), 0.0001, 1e-7);
    near(f64::from(output[2 * SECOND - 1]), 0.1, 1e-6);
    let output = run(RATE, 1, &DspSettings { noise_attenuation: noise_attenuation(12.0), ..unity() }, &input[..SECOND]);
    near(f64::from(output[SECOND - 1]), 0.000_251_188_6, 1e-7);
}

#[test]
fn bad_input_is_repaired_and_forgotten() {
    let mut processor = Processor::new(RATE, 1, &unity()).unwrap();
    let mut bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, -f32::MAX, 2.0, -2.0];
    processor.process(&mut bad);
    assert!(bad.iter().all(|sample| sample.abs() <= 0.98));
    assert_eq!((processor.control().repaired_samples(), processor.control().limited_samples()), (5, 4));
    let mut clean = constant(0.1, SECOND / 10);
    processor.process(&mut clean);
    near(f64::from(clean[clean.len() - 1]), 0.1, 1e-7);
    // A block that is not whole frames is a device fault: what is left over is silence, not a panic.
    let mut odd = [0.1; 3];
    Processor::new(RATE, 2, &unity()).unwrap().process(&mut odd);
    assert_eq!(odd, [0.1, 0.1, 0.0]);
}

/// Everything switched on at once.
pub(super) fn everything() -> DspSettings {
    DspSettings {
        gate: GateSettings { enabled: true, threshold_db: -50.0, ..Default::default() },
        compressor: CompressorSettings { enabled: true, makeup_db: 3.0, ..Default::default() },
        noise_attenuation: ExpanderSettings { enabled: true, ..Default::default() },
        noise_suppression: SuppressorSettings { enabled: true, ..Default::default() },
        neural_noise_removal: NeuralSettings { enabled: true, maximum_reduction_db: 18.0 },
        stereo: StereoSettings { enabled: true, width: 1.2, crossfeed: 0.4, ..Default::default() },
        limiter: LimiterSettings { enabled: true, ..Default::default() },
        ..colourful()
    }
}

#[test]
fn block_size_does_not_matter() {
    for rate in [44100, 48000, 96000] {
        let mut input = pink(rate as usize * 2, 0.05, 35);
        input.iter_mut().zip(spread(&tone(180.0, 0.1, rate as usize, rate), 2)).for_each(|(sample, tone)| *sample += tone);
        let mut whole = input.clone();
        Processor::new(rate, 2, &everything()).unwrap().process(&mut whole);
        for block in [1, 7, 127, 480, 1000, 4096] {
            let (mut processor, mut split) = (Processor::new(rate, 2, &everything()).unwrap(), input.clone());
            split.chunks_mut(2 * block).for_each(|block| processor.process(block));
            assert!(split == whole, "{rate} Hz in blocks of {block}");
        }
    }
}

#[test]
fn settings_from_another_thread_arrive_whole() {
    let mut processor = Processor::new(RATE, 2, &unity()).unwrap();
    let control = processor.control();
    let changes = std::thread::spawn(move || {
        for i in 0..200 {
            control.update(&DspSettings { gain_db: if i % 2 == 0 { -12.0 } else { 0.0 }, ..unity() }).unwrap();
        }
    });
    for _ in 0..300 {
        let mut block = constant(0.1, 512);
        processor.process(&mut block);
        assert!(block.iter().all(|sample| (0.025..=0.100_001).contains(sample)));
    }
    changes.join().unwrap();
}

#[test]
fn processing_never_touches_the_memory_allocator() {
    for rate in [44100, 48000] {
        let mut processor = Processor::new(rate, 2, &everything()).unwrap();
        let control = processor.control();
        let input = pink(rate as usize / 50, 0.05, 40);
        let mut block = input.clone();
        let quieter = DspSettings { gain_db: -3.0, ..everything() };
        let shared = DspSettings { input_channel: Some(1), ..everything() };
        for settings in [unity(), everything(), quieter, shared, everything(), DspSettings::default(), quieter] {
            // Handing the settings over allocates here, on the control side; using them must not.
            control.update(&settings).unwrap();
            let count = memory_use(|| {
                for _ in 0..60 {
                    block.copy_from_slice(&input);
                    processor.process(&mut block);
                }
            });
            assert_eq!(count, 0);
        }
    }
}

#[test]
fn the_chain_adds_no_distortion_or_noise() {
    let armed = DspSettings {
        gate: GateSettings { enabled: true, threshold_db: -70.0, ..Default::default() },
        noise_attenuation: ExpanderSettings { enabled: true, threshold_db: -80.0, ..Default::default() },
        limiter: LimiterSettings { enabled: true, ..Default::default() },
        ..colourful()
    };
    let mut worst = f64::MIN;
    for settings in [DspSettings::default(), colourful(), armed] {
        for frequency in [100.0, 1000.0, 10000.0] {
            let output = run(RATE, 1, &settings, &tone(frequency, 0.5, 2 * SECOND, RATE));
            worst = worst.max(distortion(&output[SECOND..], frequency, RATE));
        }
    }
    println!("chain: distortion and noise {worst:.1} dB");
    assert!(worst < -120.0);
    assert!(run(RATE, 2, &everything(), &vec![0.0; 2 * SECOND]).iter().all(|&sample| sample == 0.0));
}

#[test]
fn silence_leaves_nothing_slow_behind() {
    let settings = DspSettings {
        compressor: CompressorSettings { enabled: true, threshold_db: -30.0, release_ms: 5000.0, ..Default::default() },
        gain_smoothing_ms: 2000.0,
        neural_noise_removal: NeuralSettings::default(),
        ..everything()
    };
    let mut processor = Processor::new(RATE, 2, &settings).unwrap();
    processor.process(&mut spread(&tone(76.4, 0.5, SECOND, RATE), 2));
    processor.control().update(&DspSettings { mute: true, ..settings }).unwrap();
    let mut block = [0.0f32; 960];
    // Four minutes: longer than any of the times above needs to reach zero.
    for i in 0..24000 {
        block.fill(0.0);
        processor.process(&mut block);
        assert!(i % 500 != 0 || !processor.is_subnormal(), "after {i} blocks");
    }
    assert!(!processor.is_subnormal());
}

// ---- Limiter ----

fn limiting(output_ceiling: f64, enabled: bool) -> DspSettings {
    DspSettings { output_ceiling, limiter: LimiterSettings { enabled, ..Default::default() }, ..unity() }
}

#[test]
fn limiter_is_a_plain_delay_until_it_is_needed() {
    let settings = limiting(0.98, true);
    let input = white(SECOND, 0.1, 21);
    let output = run(RATE, 1, &settings, &input);
    let delay = latency(RATE, &settings);
    assert_eq!((delay, latency(RATE, &unity())), (74, 0));
    assert!(output[..delay].iter().all(|&sample| sample == 0.0) && output[delay..] == input[..SECOND - delay]);
}

#[test]
fn limiter_holds_the_ceiling_between_samples_too() {
    let loud = tone(100.0, 0.89 * 2.0, 2 * SECOND, RATE);
    let (hard, smooth) = (run(RATE, 1, &limiting(0.89, false), &loud), run(RATE, 1, &limiting(0.89, true), &loud));
    let (hard, clean) = (distortion(&hard[SECOND..], 100.0, RATE), distortion(&smooth[SECOND..], 100.0, RATE));
    assert!(clean < -35.0 && hard > -20.0 && true_peak(&smooth) <= 0.89 * 1.005, "{clean} dB against {hard} dB");
    // On its own, before the final clamp that would hide a miss.
    let mut worst = 0.0f64;
    for between in [false, true] {
        for frequency in [50.0, 63.0, 80.0, 100.0] {
            for drive in [1.2, 2.0, 4.0] {
                let mut settings = limiting(0.89, true);
                settings.limiter.true_peak = between;
                let mut limiter = Limiter::new(RATE, 1, &settings);
                let mut output = Vec::with_capacity(SECOND);
                for sample in tone(frequency, 0.89 * drive, SECOND, RATE) {
                    let mut frame = [f64::from(sample)];
                    limiter.process(&mut frame);
                    assert!(frame[0].abs() <= 0.89 * (1.0 + 1e-9), "{frequency} Hz, {drive}x: {}", frame[0]);
                    output.push(frame[0] as f32);
                }
                if between {
                    worst = worst.max(true_peak(&output) / 0.89);
                }
            }
        }
    }
    println!("limiter: twice the ceiling gives {clean:.1} dB distortion ({hard:.1} dB when cut off); true peak {worst:.4} x ceiling");
    assert!(worst <= 1.005);
    let mut burst = tone(5000.0, 0.3, SECOND, RATE);
    burst[24000..24480].iter_mut().for_each(|sample| *sample *= 4.0);
    let mut processor = Processor::new(RATE, 1, &limiting(0.89, true)).unwrap();
    processor.process(&mut burst);
    assert!(true_peak(&burst) <= 0.89 * 1.005 && processor.control().limited_samples() > 0);
}

// ---- Stereo and input ----

#[test]
fn stereo_controls_do_what_they_say() {
    let process = |stereo: StereoSettings, frequency: f64| {
        let input: Vec<f32> = tone(frequency, 0.1, SECOND, RATE).iter().flat_map(|&sample| [sample, 0.0]).collect();
        let output = run(RATE, 2, &DspSettings { stereo: StereoSettings { enabled: true, ..stereo }, ..unity() }, &input);
        (channel(&output[SECOND..], 2, 0), channel(&output[SECOND..], 2, 1))
    };
    let off = StereoSettings::default();
    for stereo in [StereoSettings { width: 0.0, ..off }, StereoSettings { mono: true, ..off }] {
        let (left, right) = process(stereo, 300.0);
        assert!(left.iter().zip(&right).all(|(left, right)| (left - right).abs() < 1e-7) && rms(&left) > 0.03);
    }
    let (left, right) = process(StereoSettings { swap_channels: true, ..off }, 300.0);
    assert!(left.iter().all(|sample| sample.abs() < 1e-7) && rms(&right) > 0.07);
    let (left, _) = process(StereoSettings { pan: 1.0, ..off }, 300.0);
    assert!(rms(&left) < 1e-7);
    let crossed = |frequency| rms(&process(StereoSettings { crossfeed: 1.0, ..off }, frequency).1);
    assert!(crossed(100.0) > 0.03 && db(crossed(8000.0) / crossed(100.0)) < -18.0, "only the low end crosses over");
    let mono = white(SECOND, 0.05, 3);
    let stereo = StereoSettings { enabled: true, width: 2.0, pan: 1.0, crossfeed: 1.0, swap_channels: false, mono: true };
    assert!(run(RATE, 1, &DspSettings { stereo, ..unity() }, &mono) == mono);
}

#[test]
fn one_input_can_feed_every_channel() {
    for (input, expected) in [(0, [0.2, 0.2, 0.1, 0.1]), (1, [-0.4, -0.4, -0.3, -0.3])] {
        assert_eq!(run(RATE, 2, &DspSettings { input_channel: Some(input), ..unity() }, &[0.2, -0.4, 0.1, -0.3]), expected);
    }
    let missing = Processor::new(RATE, 2, &DspSettings { input_channel: Some(2), ..unity() });
    assert_eq!(missing.err().unwrap().to_string(), "This device does not have the chosen input channel.");
    assert!(Processor::new(7999, 1, &unity()).is_err() && Processor::new(RATE, 9, &unity()).is_err());
}

#[test]
fn slow_devices_accept_the_default_equalizer() {
    let input = tone(1000.0, 0.1, 16000, 16000);
    assert!(run(16000, 1, &unity(), &input) == input);
    Processor::new(8000, 1, &everything()).unwrap();
}
