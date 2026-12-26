use super::Clock;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

const NANOSECONDS: f64 = 1e9;
/// Writes closer together than this are one delivery cut into pieces.
const ONE_PACKET: u64 = 1_000_000;

/// The queue between a capture thread, which writes, and a render thread, which reads. When it is full the oldest frames
/// make room. Neither side waits for the other.
///
/// It also times the deliveries, because the reader has to tell a late packet from a source that stopped.
pub(crate) struct Bus {
    rate: u32,
    channels: usize,
    capacity: u64,
    clock: Arc<dyn Clock>,
    samples: Box<[AtomicU32]>,
    /// Frames ever written, and ever taken or dropped.
    written: AtomicU64,
    taken: AtomicU64,
    dropped: AtomicU64,
    writes: AtomicU64,
    /// The packet being delivered: when it began, when its last piece came (0: nothing yet), and its frames.
    packet_began: AtomicU64,
    last_write: AtomicU64,
    packet_frames: AtomicU32,
    latest: AtomicU64,
}

impl Bus {
    pub fn new(rate: u32, channels: usize, capacity: usize, clock: Arc<dyn Clock>) -> Self {
        let zero = || AtomicU64::new(0);
        Self {
            rate,
            channels,
            capacity: capacity as u64,
            clock,
            samples: (0..capacity * channels).map(|_| AtomicU32::new(0)).collect(),
            written: zero(),
            taken: zero(),
            dropped: zero(),
            writes: zero(),
            packet_began: zero(),
            last_write: zero(),
            packet_frames: AtomicU32::new(0),
            latest: zero(),
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn capacity(&self) -> usize {
        self.capacity as usize
    }

    pub fn buffered(&self) -> usize {
        // Read in this order, the difference can only come out too large by what was just dropped, never negative.
        let taken = self.taken.load(Ordering::Acquire);
        self.written.load(Ordering::Acquire).saturating_sub(taken).min(self.capacity) as usize
    }

    /// Frames that were overwritten before anyone read them.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Deliveries so far, not counting empty ones.
    pub fn writes(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }

    /// Frames in the most recent packet.
    pub fn packet(&self) -> u32 {
        self.packet_frames.load(Ordering::Relaxed)
    }

    /// Seconds since the last delivery, 0 before the first.
    pub fn since_write(&self) -> f64 {
        match self.last_write.load(Ordering::Relaxed) {
            0 => 0.0,
            last => self.clock.now().saturating_sub(last) as f64 / NANOSECONDS,
        }
    }

    /// The worst lateness in seconds since the last call: how long after the previous packet's sound had run out a packet
    /// came. A long one means that the source paused.
    pub fn take_lateness(&self) -> f64 {
        self.latest.swap(0, Ordering::Relaxed) as f64 / NANOSECONDS
    }

    /// Capture thread: adds whole interleaved frames.
    pub fn write(&self, mut samples: &[f32]) {
        let mut frames = (samples.len() / self.channels) as u64;
        // An idle source may send empty packets. They must not make it look alive.
        if frames == 0 {
            return;
        }
        self.time_packet(frames as u32);
        let start = self.written.load(Ordering::Relaxed);
        if frames > self.capacity {
            let skipped = frames - self.capacity;
            samples = &samples[skipped as usize * self.channels..];
            self.dropped.fetch_add(skipped, Ordering::Relaxed);
            frames = self.capacity;
        }
        let end = start + frames;
        let keep_from = end.saturating_sub(self.capacity);
        let taken = self.taken.fetch_max(keep_from, Ordering::AcqRel);
        self.dropped.fetch_add(keep_from.saturating_sub(taken), Ordering::Relaxed);
        // A reader that sees any of the samples below also sees that the old ones were given up above.
        fence(Ordering::Release);
        for (position, frame) in (start..end).zip(samples.chunks_exact(self.channels)) {
            let at = (position % self.capacity) as usize * self.channels;
            for (slot, sample) in self.samples[at..at + self.channels].iter().zip(frame) {
                slot.store(sample.to_bits(), Ordering::Relaxed);
            }
        }
        self.written.store(end, Ordering::Release);
        self.writes.fetch_add(1, Ordering::Relaxed);
    }

    fn time_packet(&self, frames: u32) {
        let now = self.clock.now().max(1);
        let last = self.last_write.load(Ordering::Relaxed);
        if last != 0 && now >= last && now - last < ONE_PACKET {
            self.packet_frames.fetch_add(frames, Ordering::Relaxed);
        } else {
            if last != 0 {
                let sound = f64::from(self.packet()) / f64::from(self.rate) * NANOSECONDS;
                let late = now.saturating_sub(self.packet_began.load(Ordering::Relaxed)) as f64 - sound;
                self.latest.fetch_max(late.max(0.0) as u64, Ordering::Relaxed);
            }
            self.packet_began.store(now, Ordering::Relaxed);
            self.packet_frames.store(frames, Ordering::Relaxed);
        }
        self.last_write.store(now, Ordering::Relaxed);
    }

    /// Render thread: takes up to as many whole frames as fit, and returns how many samples that were.
    pub fn read(&self, output: &mut [f32]) -> usize {
        let wanted = (output.len() / self.channels) as u64;
        loop {
            let from = self.taken.load(Ordering::Acquire);
            let frames = self.written.load(Ordering::Acquire).saturating_sub(from).min(wanted);
            for (number, frame) in output.chunks_exact_mut(self.channels).take(frames as usize).enumerate() {
                let at = ((from + number as u64) % self.capacity) as usize * self.channels;
                for (sample, slot) in frame.iter_mut().zip(&self.samples[at..at + self.channels]) {
                    *sample = f32::from_bits(slot.load(Ordering::Relaxed));
                }
            }
            fence(Ordering::Acquire);
            // Fails when the writer needed the room meanwhile: what was copied may be mixed with newer sound.
            if self.taken.compare_exchange(from, from + frames, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                return frames as usize * self.channels;
            }
        }
    }

    /// Render thread: skips up to `frames` of the oldest frames and returns how many.
    pub fn discard(&self, frames: usize) -> usize {
        loop {
            let from = self.taken.load(Ordering::Acquire);
            let frames = self.written.load(Ordering::Acquire).saturating_sub(from).min(frames as u64);
            if self.taken.compare_exchange(from, from + frames, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                return frames as usize;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::VirtualClock;
    use super::*;

    fn bus(channels: usize, capacity: usize) -> (Arc<VirtualClock>, Bus) {
        let clock = Arc::new(VirtualClock::default());
        (clock.clone(), Bus::new(48000, channels, capacity, clock))
    }

    #[test]
    fn keeps_the_newest_whole_frames() {
        let (_, bus) = bus(2, 3);
        bus.write(&[1.0, 11.0, 2.0, 12.0]);
        let mut frame = [0.0; 2];
        assert_eq!((bus.read(&mut frame), frame), (2, [1.0, 11.0]));
        bus.write(&[3.0, 13.0, 4.0, 14.0, 5.0, 15.0]);
        let mut all = [0.0; 8];
        assert_eq!((bus.read(&mut all), all), (6, [3.0, 13.0, 4.0, 14.0, 5.0, 15.0, 0.0, 0.0]));
        assert_eq!((bus.dropped(), bus.buffered()), (1, 0));
        bus.write(&[1.0, 11.0, 2.0, 12.0, 3.0, 13.0, 4.0, 14.0]);
        assert_eq!((bus.dropped(), bus.discard(1), bus.buffered()), (2, 1, 2));
        assert_eq!((bus.read(&mut all[..6]), &all[..4]), (4, &[3.0, 13.0, 4.0, 14.0][..]));
        assert_eq!(bus.discard(5), 0);
    }

    #[test]
    fn times_whole_packets_and_ignores_empty_ones() {
        let (clock, bus) = bus(2, 48000);
        clock.set(1.0);
        bus.write(&[0.0; 960]);
        clock.set(2.0);
        bus.write(&[]);
        clock.set(3.0);
        assert_eq!((bus.packet(), bus.writes(), bus.buffered()), (480, 1, 480));
        assert!((bus.since_write() - 2.0).abs() < 1e-9);
        // One delivery in two pieces, 2 s after the first one's 10 ms of sound had run out.
        clock.set(3.0102);
        bus.write(&[0.0; 1920]);
        clock.set(3.01021);
        bus.write(&[0.0; 960]);
        assert_eq!(bus.packet(), 1440);
        assert!((bus.take_lateness() - 2.0002).abs() < 1e-6 && bus.take_lateness() == 0.0);
    }

    #[test]
    fn a_reader_never_sees_mixed_frames() {
        let (_, bus) = bus(2, 64);
        let bus = Arc::new(bus);
        let writer = bus.clone();
        // Overflows all the time: both channels carry the frame's number.
        let writing = std::thread::spawn(move || {
            let mut next = 0u32;
            for _ in 0..20000 {
                let block: Vec<f32> = (next..next + 24).flat_map(|number| [number as f32; 2]).collect();
                writer.write(&block);
                next += 24;
            }
            next
        });
        let (mut last, mut received, mut block) = (-1.0, 0, [0.0; 34]);
        while !writing.is_finished() || bus.buffered() > 0 {
            let count = bus.read(&mut block);
            for &[left, right] in block[..count].as_chunks().0 {
                assert!(left == right && left > last, "{left} and {right} after {last}");
                last = left;
                received += 1;
            }
        }
        assert_eq!(u64::from(writing.join().unwrap()), received + bus.dropped());
    }
}
