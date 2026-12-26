use super::Bus;
use super::sinc::{Converter, Input};
use std::f64::consts::PI;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The rate never moves further than this from the nominal one.
const REACH: f64 = 0.005;
/// Natural frequency about 0.055 rad/s, damping about 0.9: a fill that is 1 ms off moves the rate by 100 ppm, so a late
/// packet changes the pitch by a few ppm at most. Wow becomes audible near 1000 ppm.
const PROPORTIONAL: f64 = 0.1;
const INTEGRAL: f64 = 0.003;
/// Calm time before some of the margin is given back, and how long a late packet is remembered.
const CALM: f64 = 10.0;
const REMEMBER: f64 = 120.0;
/// How many calm stretches the closest call is taken over: three minutes.
const STRETCHES: usize = 18;

/// What a [`DriftConverter`] had to do, readable from any thread.
#[derive(Default)]
pub(crate) struct DriftCounters {
    pub silent: AtomicU64,
    pub skipped: AtomicU64,
    /// Times the input ran out, also when the source just stopped, and how many of them were that.
    pub underruns: AtomicU64,
    pub pauses: AtomicU64,
    pub resyncs: AtomicU64,
}

/// Reads a [`Bus`] that another device's clock fills, at this device's pace. It trims the conversion ratio by at most
/// 0.5% to keep the bus near a small target, so clocks that differ cause neither gaps nor growing delay.
///
/// The target is the least that survives the real packet sizes: one read and one packet, 2 ms to fade in case the input
/// runs out, and a margin for late packets. The margin starts at 8 ms, covers the lateness the source really shows, grows
/// after a close call, and is given back little by little while nothing happens, down to 1 ms.
///
/// A source that falls silent is a pause and teaches nothing about lateness. When a read would leave less than the fade
/// needs, that read is faded out, so sound never stops on a hard edge. After a stall the backlog is skipped in a dip.
pub(crate) struct DriftConverter<I> {
    converter: Converter,
    input: I,
    bus: Arc<Bus>,
    counters: Arc<DriftCounters>,
    channels: usize,
    output_rate: f64,
    fade: usize,
    /// All in input frames.
    reserve: f64,
    lowest_target: f64,
    highest_target: f64,
    millisecond: f64,

    running: bool,
    primed: bool,
    paused: bool,
    fading_in: usize,
    target: f64,
    fill: f64,
    integrator: f64,
    correction: f64,
    clock: f64,
    read_size: f64,
    packet_size: f64,

    margin: f64,
    lateness: f64,
    since_late: f64,
    since_near_miss: f64,
    /// A larger margin to take on, if the source turns out to be late rather than gone; and its writes at that time.
    growth: f64,
    growth_writes: u64,
    calm: f64,
    closest: f64,
    closest_calls: [f64; STRETCHES],
    stretch: usize,
}

impl<I: Input> DriftConverter<I> {
    /// `input` must read from `bus`.
    pub fn new(bus: Arc<Bus>, input: I, channels: usize, output_rate: u32) -> Self {
        let converter = Converter::new(bus.rate(), output_rate, channels, REACH);
        let (rate, capacity) = (f64::from(bus.rate()), bus.capacity() as f64);
        let fade = (output_rate as usize / 500).max(1);
        let lowest_target = (rate * 0.004).min((capacity / 2.0).max(1.0)).floor();
        Self {
            input,
            counters: Arc::default(),
            channels,
            output_rate: f64::from(output_rate),
            fade,
            reserve: (fade as f64 * converter.nominal() * (1.0 + REACH)).ceil() + 1.0,
            lowest_target,
            highest_target: (capacity * 0.6).floor().max(lowest_target),
            millisecond: rate / 1000.0,
            running: false,
            primed: false,
            paused: false,
            fading_in: 0,
            target: 0.0,
            fill: 0.0,
            integrator: 0.0,
            correction: 0.0,
            clock: 0.0,
            read_size: 0.0,
            packet_size: 0.0,
            margin: rate * 0.008,
            lateness: 0.0,
            since_late: 0.0,
            since_near_miss: f64::MAX,
            growth: 0.0,
            growth_writes: 0,
            calm: 0.0,
            closest: f64::MAX,
            closest_calls: [f64::MAX; STRETCHES],
            stretch: 0,
            converter,
            bus,
        }
    }

    pub fn counters(&self) -> Arc<DriftCounters> {
        self.counters.clone()
    }

    /// Fills `output` with whole interleaved frames: sound, or silence while there is none.
    pub fn read(&mut self, output: &mut [f32]) {
        let frames = output.len() / self.channels;
        if frames == 0 {
            return;
        }
        let seconds = frames as f64 / self.output_rate;
        let fill = self.bus.buffered();
        self.watch_source(seconds);
        if !self.running {
            // At first and after a pause: one read, one packet and the reserve, which survives any phase between the two
            // clocks. After running dry: the whole target, because the source is known to be late now.
            let start = self.start_level(frames);
            let ran_dry = self.primed && !self.paused;
            let level = if ran_dry { self.wanted_target().clamp(start, self.highest_target) } else { start };
            if (fill as f64) < level.floor() {
                output.fill(0.0);
                self.counters.silent.fetch_add(frames as u64, Relaxed);
                return;
            }
            (self.running, self.primed, self.paused) = (true, true, false);
            self.restart(fill);
            if ran_dry {
                self.target = level.floor();
            }
        }
        self.follow(fill, frames);
        let mut done = 0;
        if fill as f64 > self.target + self.target.max(60.0 * self.millisecond) {
            // This side stalled and a backlog built up.
            done = self.converter.produce(&mut self.input, &mut output[..frames.min(self.fade) * self.channels], fill);
            self.fade_out(&mut output[..done * self.channels]);
            let skipped = self.bus.discard((self.bus.buffered() as f64 - self.target).max(0.0) as usize);
            self.counters.skipped.fetch_add(skipped as u64, Relaxed);
            self.counters.resyncs.fetch_add(1, Relaxed);
            self.restart(self.bus.buffered());
        }
        let available = self.bus.buffered();
        let rest = frames - done;
        let mut left = available as f64 - self.converter.needs(rest) as f64;
        if left < self.reserve && rest > 1 {
            // Rather than run dry over a few frames, take this one read a little more slowly.
            let step = self.converter.step_that_fits(rest, available as f64 - self.reserve);
            if step < self.converter.step && step >= self.converter.nominal() * (1.0 - REACH) {
                self.converter.step = step;
                left = available as f64 - self.converter.needs(rest) as f64;
            }
        }
        // Decided on the read that would eat into the reserve, while there is still sound to fade.
        let runs_dry = left < self.reserve;
        self.learn(left, seconds, runs_dry);
        let made = self.converter.produce(&mut self.input, &mut output[done * self.channels..], available);
        self.fade_in(&mut output[done * self.channels..][..made * self.channels]);
        done += made;
        if runs_dry || done < frames {
            let (sound, silence) = output.split_at_mut(done * self.channels);
            self.fade_out(sound);
            silence.fill(0.0);
            self.counters.silent.fetch_add((frames - done) as u64, Relaxed);
            self.counters.underruns.fetch_add(1, Relaxed);
            self.grow_if_live(4.0 * self.millisecond);
            self.calm = 0.0;
            self.running = false;
        }
    }

    fn restart(&mut self, fill: usize) {
        self.converter.reset(true);
        self.fading_in = self.fade;
        self.fill = fill as f64;
    }

    /// How long without a packet means that the source paused.
    fn pause_after(&self) -> f64 {
        (4.0 * self.packet_size / self.millisecond / 1000.0).clamp(0.05, 0.25)
    }

    fn start_level(&self, frames: usize) -> f64 {
        let read = if self.read_size > 0.0 { self.read_size } else { frames as f64 * self.converter.nominal() };
        let packet = if self.packet_size > 0.0 { self.packet_size } else { f64::from(self.bus.packet()) };
        let level = (read + packet).max(self.lowest_target) + self.reserve + self.millisecond;
        level.clamp(self.lowest_target, self.highest_target).floor()
    }

    fn safety(&self) -> f64 {
        self.margin.max(self.lateness + self.millisecond / 2.0).min(50.0 * self.millisecond)
    }

    fn wanted_target(&self) -> f64 {
        let level = (self.read_size + self.packet_size).max(self.lowest_target) + self.reserve + self.safety();
        level.clamp(self.lowest_target, self.highest_target)
    }

    /// Follows how late the source is. The worst lateness is held as long as similar ones keep coming, because one that
    /// decayed and was refreshed by the next late packet would wobble the rate.
    fn watch_source(&mut self, seconds: f64) {
        let (pause, late) = (self.pause_after(), self.bus.take_lateness());
        let returned = late >= pause;
        self.since_late += seconds;
        if !returned && late > 0.0 {
            let late = late * self.millisecond * 1000.0;
            if late >= self.lateness * 0.75 {
                self.since_late = 0.0;
            }
            self.lateness = self.lateness.max(late);
        }
        if self.since_late > REMEMBER {
            self.lateness = (self.lateness - self.millisecond / 2.0 * seconds / CALM).max(0.0);
        }
        let quiet = returned || self.bus.since_write() >= pause;
        if self.growth > 0.0 {
            // A margin only helps against packets that do come.
            if quiet {
                self.growth = 0.0;
            } else if self.bus.writes() != self.growth_writes {
                self.margin = (self.margin + self.growth).min(50.0 * self.millisecond);
                (self.growth, self.calm) = (0.0, 0.0);
            }
        }
        if !self.running && quiet && self.primed && !self.paused {
            self.paused = true;
            self.counters.pauses.fetch_add(1, Relaxed);
        }
    }

    fn grow_if_live(&mut self, by: f64) {
        self.growth = self.growth.max(by);
        self.growth_writes = self.bus.writes();
    }

    /// Learns from how much was left after a read. Less than 2 ms beyond the reserve asks for 1 ms more, once the target
    /// has taken in the previous step. Each calm stretch gives back at most half the room the closest call of the last
    /// three minutes left, so the margin settles just above what the devices need instead of hunting up and down.
    fn learn(&mut self, left: f64, seconds: f64, runs_dry: bool) {
        self.since_near_miss += seconds;
        self.calm += seconds;
        if runs_dry {
            (self.calm, self.closest) = (0.0, f64::MAX);
            return;
        }
        self.closest = self.closest.min(left);
        let settled = (self.target - self.wanted_target()).abs() < self.millisecond / 2.0;
        // Right after a restart the bus is still filling up, and a close call says nothing about the margin.
        let holding = self.fill >= self.target - self.millisecond;
        let near_miss = self.reserve + 2.0 * self.millisecond;
        if left < near_miss {
            (self.calm, self.closest) = (0.0, f64::MAX);
            if self.since_near_miss >= 1.0 && settled && holding {
                self.since_near_miss = 0.0;
                self.grow_if_live(self.millisecond);
            }
        } else if self.calm >= CALM {
            self.closest_calls[self.stretch] = self.closest;
            self.stretch = (self.stretch + 1) % STRETCHES;
            let closest = self.closest_calls.iter().copied().fold(f64::MAX, f64::min);
            let back = ((closest - near_miss - self.millisecond) / 2.0).min(self.millisecond);
            if back >= self.millisecond / 10.0 && settled {
                self.margin = (self.margin - back).max(self.millisecond);
            }
            (self.calm, self.closest) = (0.0, f64::MAX);
        }
    }

    /// Sets the conversion ratio so that the bus stays near its target.
    fn follow(&mut self, fill: usize, frames: usize) {
        let seconds = frames as f64 / self.output_rate;
        let average = |value: f64, new: f64| if value == 0.0 { new } else { value + (new - value) * 0.05 };
        let packet = f64::from(self.bus.packet());
        self.read_size = average(self.read_size, frames as f64 * self.converter.step);
        self.packet_size = average(self.packet_size, packet);
        let wanted = self.wanted_target();
        // Over 20 s: a margin that changes by 1 ms then moves the rate by about 25 ppm at most.
        self.target = if self.target == 0.0 { wanted } else { self.target + (wanted - self.target) * (seconds / 20.0).min(1.0) };
        // Packets come whole. Adding what a steady source would have sent since the last one removes the sawtooth that
        // appears while the two clocks slide past each other and would read as drift.
        let steady = fill as f64 + packet.min(self.bus.since_write() * self.millisecond * 1000.0);
        self.fill += (steady - self.fill) * seconds.min(1.0);
        let error = (self.fill - self.target) / (self.millisecond * 1000.0);
        // Three times as fast for the first 30 s, easing into the quiet pace by 90 s.
        self.clock += seconds;
        let speed = (3.0 - 2.0 * (self.clock - 30.0) / 60.0).clamp(1.0, 3.0);
        let proportional = PROPORTIONAL * speed * error;
        let integrator = (self.integrator + INTEGRAL * speed * speed * error * seconds).clamp(-REACH, REACH);
        // At the limit it only unwinds.
        if (proportional + integrator).abs() <= REACH || integrator.abs() < self.integrator.abs() {
            self.integrator = integrator;
        }
        self.correction = (proportional + self.integrator).clamp(-REACH, REACH);
        self.converter.step = self.converter.nominal() * (1.0 + self.correction);
    }

    fn fade_in(&mut self, output: &mut [f32]) {
        for frame in output.chunks_exact_mut(self.channels) {
            if self.fading_in == 0 {
                break;
            }
            let way = (self.fade - self.fading_in) as f64 / self.fade as f64;
            let gain = (0.5 - 0.5 * (PI * way).cos()) as f32;
            frame.iter_mut().for_each(|sample| *sample *= gain);
            self.fading_in -= 1;
        }
    }

    /// Fades the end of `output` to silence.
    fn fade_out(&self, output: &mut [f32]) {
        let frames = output.len() / self.channels;
        let length = frames.min(self.fade);
        for (number, frame) in output[(frames - length) * self.channels..].chunks_exact_mut(self.channels).enumerate() {
            let gain = (0.5 + 0.5 * (PI * (number + 1) as f64 / length as f64).cos()) as f32;
            frame.iter_mut().for_each(|sample| *sample *= gain);
        }
    }

    #[cfg(test)]
    pub fn target_ms(&self) -> f64 {
        self.target / self.millisecond
    }

    #[cfg(test)]
    pub fn delay_ms(&self) -> f64 {
        self.converter.delay() as f64 / self.millisecond
    }

    #[cfg(test)]
    pub fn correction_ppm(&self) -> f64 {
        self.correction * 1e6
    }
}

#[cfg(test)]
#[path = "drift_tests.rs"]
mod tests;
