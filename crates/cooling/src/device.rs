//! An open cooling device: one reader keeps the latest status, writes go out one at a time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::board::lock;
use crate::clock::Clock;
use crate::curve::STALE_AFTER;
use crate::hid::{HidBus, HidChannel, HidDeviceInfo};
use crate::overlapped::Event;

/// How long to wait for a device, in milliseconds. Fakes answer at once or never, so tests wait a quarter of it.
pub(crate) fn patience(milliseconds: u64) -> Duration {
    Duration::from_millis(if cfg!(test) { milliseconds / 4 } else { milliseconds })
}

struct Latest<S> {
    status: Option<S>,
    count: u32,
    at: Duration,
}

struct Shared<S> {
    latest: Mutex<Latest<S>>,
    arrived: Condvar,
    lost: AtomicBool,
    closing: AtomicBool,
}

/// When the device goes away (unplugged, asleep) [`Link::lost`] turns true and the owner opens it again later.
pub(crate) struct Link<S> {
    channel: Arc<dyn HidChannel>,
    shared: Arc<Shared<S>>,
    clock: Arc<dyn Clock>,
    reader: Option<JoinHandle<()>>,
    /// As the device reports it in its USB release number (2.0, 1.7…).
    pub firmware: String,
}

impl<S: Copy + Send + 'static> Link<S> {
    pub fn open(bus: &dyn HidBus, info: &HidDeviceInfo, clock: Arc<dyn Clock>, parse: fn(&[u8]) -> Option<S>) -> Result<Self, String> {
        let channel = bus.open(info).map_err(|error| error.to_string())?;
        let shared = Arc::new(Shared {
            latest: Mutex::new(Latest { status: None, count: 0, at: Duration::ZERO }),
            arrived: Condvar::new(),
            lost: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        });
        let reader = {
            let (channel, shared, clock) = (channel.clone(), shared.clone(), clock.clone());
            std::thread::Builder::new().name("cooler reader".into()).spawn(move || read_loop(&*channel, &shared, &*clock, parse))
        };
        let reader = reader.map_err(|error| format!("The device's reader didn't start ({error})."))?;
        let firmware = format!("{}.{}", info.release >> 8, info.release & 0xFF);
        Ok(Self { channel, shared, clock, reader: Some(reader), firmware })
    }

    /// True once the device stopped answering; it must be opened again.
    pub fn lost(&self) -> bool {
        self.shared.lost.load(Ordering::Acquire)
    }

    /// How many status reports have arrived.
    pub fn count(&self) -> u32 {
        lock(&self.shared.latest).count
    }

    /// The last status, however old.
    pub fn status(&self) -> Option<S> {
        lock(&self.shared.latest).status
    }

    /// How long ago the last status arrived.
    pub fn age(&self) -> Option<Duration> {
        let latest = lock(&self.shared.latest);
        latest.status.map(|_| self.clock.now().saturating_sub(latest.at))
    }

    /// The last status when it is recent enough to act on.
    pub fn fresh(&self) -> Option<S> {
        self.status().filter(|_| !self.lost() && self.age().is_some_and(|age| age < STALE_AFTER))
    }

    pub fn write(&self, report: &[u8]) -> Result<(), String> {
        self.channel.write(report).map_err(|_| {
            self.shared.lost.store(true, Ordering::Release);
            "The device stopped answering.".to_owned()
        })
    }

    /// Waits (in real time) until more than `after` status reports have arrived.
    pub fn wait(&self, after: u32, timeout: Duration, stop: &Event) -> bool {
        let start = Instant::now();
        let mut latest = lock(&self.shared.latest);
        while latest.count <= after && !self.lost() && !stop.is_set() {
            let Some(left) = timeout.checked_sub(start.elapsed()) else { break };
            // In slices, to notice a stop.
            let slice = left.min(Duration::from_millis(25));
            latest = self.shared.arrived.wait_timeout(latest, slice).map_or_else(|poisoned| poisoned.into_inner().0, |woken| woken.0);
        }
        latest.count > after
    }
}

impl<S> Drop for Link<S> {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        self.channel.close();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn read_loop<S: Copy>(channel: &dyn HidChannel, shared: &Shared<S>, clock: &dyn Clock, parse: fn(&[u8]) -> Option<S>) {
    while !shared.closing.load(Ordering::Acquire) {
        match channel.read(Duration::from_secs(1)) {
            Ok(Some(report)) => {
                let Some(status) = parse(&report) else { continue };
                let mut latest = lock(&shared.latest);
                latest.status = Some(status);
                latest.count = latest.count.wrapping_add(1);
                latest.at = clock.now();
                shared.arrived.notify_all();
            }
            Ok(None) => {}
            Err(_) => {
                shared.lost.store(true, Ordering::Release);
                break;
            }
        }
    }
}
