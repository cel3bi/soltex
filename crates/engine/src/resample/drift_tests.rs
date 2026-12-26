//! Two devices on a virtual clock: packets that come late, clocks that differ, sources that pause and readers that stall.

use super::super::tests::VirtualClock;
use super::*;
use crate::testing::{Random, sharpest_bend};
use std::f64::consts::TAU;

const RATE: f64 = 48000.0;
/// The sharpest bend allowed in a 0.25 tone: -50 dB. A hard edge or a skipped frame is far above it, a fade below.
const CLICK: f64 = 0.25 * 0.003_162_277_7;

struct Plain(Arc<Bus>);

impl Input for Plain {
    fn read(&mut self, samples: &mut [f32]) -> usize {
        self.0.read(samples)
    }
}

struct Pair {
    clock: Arc<VirtualClock>,
    bus: Arc<Bus>,
    converter: DriftConverter<Plain>,
    sent: u64,
    past: [f64; 2],
    clicks: usize,
}

impl Pair {
    fn new() -> Self {
        let clock = Arc::new(VirtualClock::default());
        let bus = Arc::new(Bus::new(48000, 1, 9600, clock.clone()));
        let converter = DriftConverter::new(bus.clone(), Plain(bus.clone()), 1, 48000);
        Self { clock, bus, converter, sent: 0, past: [0.0; 2], clicks: 0 }
    }

    /// The next part of a 100 Hz tone, which goes on during `lost` packets as well.
    fn send(&mut self, time: f64, frames: usize, lost: bool) {
        let packet: Vec<f32> = (self.sent..).take(frames).map(|i| (0.25 * (TAU * 100.0 * i as f64 / RATE).sin()) as f32).collect();
        self.sent += frames as u64;
        if !lost {
            self.clock.set(time);
            self.bus.write(&packet);
        }
    }

    fn receive(&mut self, time: f64, frames: usize) -> Vec<f32> {
        self.clock.set(time);
        let mut output = vec![0.0; frames];
        self.converter.read(&mut output);
        for &sample in &output {
            let sample = f64::from(sample);
            let bend = sample - 2.0 * self.past[0] + self.past[1];
            self.past = [sample, self.past[0]];
            self.clicks += usize::from(time > 1.0 && bend.abs() > CLICK);
        }
        output
    }

    fn count(&self, counter: impl Fn(&DriftCounters) -> &AtomicU64) -> u64 {
        counter(&self.converter.counters).load(Relaxed)
    }
}

#[test]
fn starts_with_a_fade_once_enough_is_queued() {
    let mut pair = Pair::new();
    let packet = [0.5; 480];
    pair.bus.write(&packet);
    assert!(pair.receive(0.005, 480).iter().all(|&sample| sample == 0.0));
    assert_eq!(pair.count(|counters| &counters.silent), 480);
    for time in [0.010, 0.020] {
        pair.clock.set(time);
        pair.bus.write(&packet);
    }
    let output = pair.receive(0.025, 480);
    assert!(output[0].abs() < 0.01 && (output[479] - 0.5).abs() < 1e-6);
}

#[derive(Debug)]
struct Drift {
    mean: f64,
    spread: f64,
    lowest: f64,
    highest: f64,
}

/// Packets of 10 ms from a clock that is off by `ppm`, up to 2 ms late and now and then 6 ms.
fn drift(ppm: f64, seconds: f64, reader_stalls: Option<f64>, source_stalls: Option<f64>) -> (Pair, Drift) {
    let (mut pair, mut random) = (Pair::new(), Random::new(17));
    let (mut packet_due, mut read_due) = (0.0, 0.0047);
    let mut corrections = Vec::new();
    let (mut lowest, mut highest) = (f64::MAX, 0.0f64);
    let mut late = |due: f64| due + if random.next() < 0.003 { 0.006 } else { random.next() * 0.002 };
    let mut packet = late(0.0);
    let during = |stall: Option<f64>, length: f64, time: f64| stall.is_some_and(|start| (start..start + length).contains(&time));
    while read_due < seconds {
        if packet <= read_due {
            pair.send(packet, 480, during(source_stalls, 0.06, packet));
            packet_due += 0.010 / (1.0 + ppm * 1e-6);
            packet = late(packet_due);
            continue;
        }
        if !during(reader_stalls, 0.15, read_due) {
            let queued = pair.bus.buffered() as f64 / 48.0;
            pair.receive(read_due, 480);
            if read_due > 100.0 {
                corrections.push(pair.converter.correction_ppm());
                (lowest, highest) = (lowest.min(queued), highest.max(queued));
            }
        }
        read_due += 0.010;
    }
    let mean = corrections.iter().sum::<f64>() / corrections.len().max(1) as f64;
    let spread = corrections.iter().copied().fold(f64::MIN, f64::max) - corrections.iter().copied().fold(f64::MAX, f64::min);
    (pair, Drift { mean, spread, lowest, highest })
}

#[test]
fn clocks_that_differ_cause_no_gaps_and_no_growing_delay() {
    for ppm in [100.0, -100.0, 1000.0, -1000.0] {
        let (pair, result) = drift(ppm, 150.0, None, None);
        println!(
            "clocks {ppm} ppm apart: followed at {:.1} ppm (within {:.1}), {:.1} to {:.1} ms queued",
            result.mean, result.spread, result.lowest, result.highest
        );
        assert_eq!((pair.bus.dropped(), pair.count(|c| &c.underruns), pair.count(|c| &c.skipped), pair.clicks), (0, 0, 0, 0));
        assert!((result.mean - ppm).abs() < (ppm.abs() * 0.05).max(5.0) && result.spread < 60.0, "{result:?}");
        assert!(result.lowest > 10.0 && result.highest < 60.0, "{result:?}");
    }
}

#[test]
fn stalls_on_either_side_are_covered_by_fades() {
    let (pair, _) = drift(50.0, 30.0, Some(15.0), None);
    assert!(pair.count(|c| &c.skipped) > 0);
    assert_eq!((pair.count(|c| &c.resyncs), pair.bus.dropped(), pair.clicks), (1, 0, 0));
    // The source stalls at every millisecond of a packet, so the input runs out at every point of a read.
    for offset in 0..10 {
        let (pair, _) = drift(50.0, 30.0, None, Some(15.0 + f64::from(offset) * 0.001));
        assert_eq!((pair.count(|c| &c.underruns), pair.clicks, pair.bus.dropped()), (1, 0, 0), "{offset} ms into a packet");
    }
}

/// How the two devices behave in [`steady`].
struct Devices {
    name: &'static str,
    ppm: f64,
    /// Packets come up to this many ms late, and with a chance of 0.3% another 6 ms.
    jitter: f64,
    spikes: bool,
    /// Instead of 10 ms packets, whatever piled up between two wake-ups of 10 ms, or of the 15.6 ms system timer.
    source_wakes: Option<f64>,
    /// Instead of reads of 10 ms, a queue refilled to 20 ms at each wake-up.
    reader_wakes: Option<f64>,
}

const QUIET: Devices = Devices { name: "quiet PC", ppm: 37.0, jitter: 1.0, spikes: false, source_wakes: None, reader_wakes: None };

fn wake(random: &mut Random, period: f64) -> f64 {
    if period < 0.015 { period + random.next() * 0.001 } else { period + (random.next() - 0.5) * 0.001 }
}

/// Runs ten minutes and returns, in ms and over the last five: the target, the delay added, and the target at the start.
fn steady(devices: &Devices) -> (Pair, f64, f64, f64) {
    let (mut pair, mut random) = (Pair::new(), Random::new(17));
    let rate = RATE * (1.0 + devices.ppm * 1e-6);
    let late =
        |random: &mut Random| random.next() * devices.jitter / 1000.0 + if devices.spikes && random.next() < 0.003 { 0.006 } else { 0.0 };
    let (mut packet_due, mut read_due, mut made, mut queue, mut last_read) = (0.0, 0.0047, 0.0, 0.0, 0.0047);
    let mut packet = devices.source_wakes.map_or(0.0, |period| wake(&mut random, period));
    let (mut last, mut area, mut targets, mut early) = (0.0, 0.0, Vec::new(), Vec::new());
    while read_due < 600.0 {
        let now = f64::min(packet, read_due);
        if now > 300.0 {
            area += pair.bus.buffered() as f64 * (now - f64::max(last, 300.0));
        }
        last = now;
        if packet <= read_due {
            if let Some(period) = devices.source_wakes {
                let frames = (rate * now - made) as usize;
                made += frames as f64;
                pair.send(now, frames, false);
                packet = now + wake(&mut random, period);
            } else {
                pair.send(now, 480, false);
                packet_due += 480.0 / rate;
                packet = packet_due + late(&mut random);
            }
            continue;
        }
        let frames = if devices.reader_wakes.is_some() {
            queue = f64::max(0.0, queue - RATE * (now - last_read));
            last_read = now;
            let frames = (960.0 - queue).round().clamp(0.0, 960.0);
            queue += frames;
            frames as usize
        } else {
            480
        };
        pair.receive(now, frames);
        let target = pair.converter.target_ms();
        if now > 300.0 {
            targets.push(target);
        } else if (5.0..15.0).contains(&now) {
            early.push(target);
        }
        read_due += devices.reader_wakes.map_or(0.010, |period| wake(&mut random, period));
    }
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
    let added = area / 300.0 / 48.0 + pair.converter.delay_ms();
    (pair, mean(&targets), added, mean(&early))
}

#[test]
fn delay_settles_just_above_what_the_devices_need() {
    for (devices, target_limit, added_limit) in [
        (QUIET, 26.5, 17.0),
        (Devices { name: "late packets", ppm: 100.0, jitter: 2.0, spikes: true, ..QUIET }, 31.5, 22.0),
        (Devices { name: "reader on a 10 ms timer", reader_wakes: Some(0.010), ..QUIET }, 27.0, 17.0),
        (Devices { name: "reader on the system timer", reader_wakes: Some(0.015_625), ..QUIET }, 32.0, 20.0),
        (Devices { name: "source on a 10 ms timer", source_wakes: Some(0.010), ..QUIET }, 27.0, 18.0),
        (Devices { name: "source on the system timer", source_wakes: Some(0.015_625), ..QUIET }, 32.5, 20.0),
    ] {
        let (pair, target, added, early) = steady(&devices);
        println!("{}: holds {target:.1} ms ({early:.1} at first), adds {added:.1} ms", devices.name);
        assert_eq!((pair.count(|c| &c.underruns), pair.clicks), (0, 0), "{}", devices.name);
        assert!(target <= target_limit && added <= added_limit && early <= 36.0, "{}", devices.name);
    }
}

#[test]
fn a_source_that_pauses_does_not_teach_a_longer_delay() {
    const CYCLES: usize = 20;
    for (empty_packets, reader) in [(false, None), (true, None), (true, Some(0.015_625))] {
        let (mut pair, mut random) = (Pair::new(), Random::new(5));
        let (mut packet_due, mut read_due, mut queue, mut last_read) = (0.0, 0.0047, 0.0, 0.0047);
        let mut packet = 0.0;
        let (mut targets, mut returns) = (vec![0.0; CYCLES], Vec::new());
        let (mut cycle, mut waiting) = (0, None);
        while read_due < CYCLES as f64 * 3.5 {
            if packet <= read_due {
                // 3 s of sound, then half a second of nothing.
                if packet_due % 3.5 < 3.0 {
                    pair.send(packet, 480, false);
                } else if empty_packets {
                    pair.send(packet, 0, false);
                }
                packet_due += 0.010;
                packet = packet_due + random.next() * 0.001;
                continue;
            }
            if (read_due / 3.5) as usize != cycle {
                cycle += 1;
                waiting = Some(pair.count(|c| &c.silent));
            }
            if read_due % 3.5 < 3.0 {
                targets[cycle] = pair.converter.target_ms();
            }
            let mut frames = 480;
            if reader.is_some() {
                queue = f64::max(0.0, queue - RATE * (read_due - last_read));
                last_read = read_due;
                frames = (960.0 - queue).round() as usize;
                queue += frames as f64;
            }
            let silent = pair.count(|c| &c.silent);
            pair.receive(read_due, frames);
            if frames > 0
                && pair.count(|c| &c.silent) == silent
                && let Some(start) = waiting.take()
            {
                returns.push((silent - start) as f64 / 48.0);
            }
            read_due += reader.map_or(0.010, |period| wake(&mut random, period));
        }
        let growth = targets[1..].iter().copied().fold(f64::MIN, f64::max) - targets[1];
        let slowest = returns.iter().copied().fold(f64::MIN, f64::max);
        println!("20 pauses: delay grows {growth:.2} ms, sound returns within {slowest:.1} ms");
        assert!(growth < 0.5 && slowest <= 35.0 && returns.len() == CYCLES - 1);
        assert_eq!((pair.count(|c| &c.pauses), pair.count(|c| &c.underruns), pair.clicks), (CYCLES as u64, CYCLES as u64, 0));
    }
}

/// A steady level stops after a last packet of every length, so the input ends at every position of a read.
#[test]
fn running_dry_is_always_a_full_fade() {
    let fade = Pair::new().converter.fade;
    // The sharpest bend of a raised cosine of that length.
    let smooth = 0.5 * (PI / fade as f64).powi(2) / 2.0;
    for tail in (0..480).step_by(2) {
        let mut pair = Pair::new();
        let (mut output, mut number) = (Vec::new(), 0);
        loop {
            let read_due = 0.0047 + 0.010 * f64::from(number);
            if read_due > 3.3 {
                break;
            }
            pair.clock.set(0.010 * f64::from(number));
            match number {
                0..300 => pair.bus.write(&[0.5; 480]),
                300 => pair.bus.write(&[0.5; 480][..tail]),
                _ => {}
            }
            let block = pair.receive(read_due, 480);
            if read_due > 2.9 {
                output.extend(block);
            }
            number += 1;
        }
        let last = output.iter().rposition(|sample| (sample - 0.5).abs() < 1e-5).unwrap();
        let silent = last + output[last..].iter().position(|&sample| sample == 0.0).unwrap();
        assert!(output[silent..].iter().all(|&sample| sample == 0.0), "{tail} frames");
        assert!(silent - last > fade - 1, "{tail} frames: faded over {}", silent - last - 1);
        assert!(sharpest_bend(&output, 1) <= smooth * 1.05, "{tail} frames");
    }
}

#[test]
fn reading_never_touches_the_memory_allocator() {
    let clock = Arc::new(VirtualClock::default());
    let bus = Arc::new(Bus::new(44100, 2, 8820, clock.clone()));
    let mut converter = DriftConverter::new(bus.clone(), Plain(bus.clone()), 2, 48000);
    let (input, mut output) = ([0.1; 882], [0.0; 960]);
    let count = crate::testing::memory_use(|| {
        for i in 0..2000 {
            clock.set(f64::from(i) * 0.010);
            // Now and then nothing comes, so the fades and the restart are covered too.
            if i % 300 < 290 {
                bus.write(&input);
            }
            converter.read(&mut output);
        }
    });
    assert_eq!(count, 0);
}
