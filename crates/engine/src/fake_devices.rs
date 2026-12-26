//! Pretend devices: a test records into them and plays from them by hand, on a clock it sets.

use super::{Callback, Devices, Failed, Format, Stream};
use crate::error::{Error, ErrorKind, Result};
use crate::host::models::Endpoint;
use crate::resample::Clock;
use crate::resample::tests::VirtualClock;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;

#[derive(Clone, Default)]
pub struct World {
    state: Arc<Mutex<State>>,
    pub clock: Arc<VirtualClock>,
}

#[derive(Default)]
pub struct State {
    pub endpoints: Vec<Endpoint>,
    /// Anything not listed here is 48 kHz stereo.
    pub formats: HashMap<String, Format>,
    pub refuse_to_open: HashMap<String, Error>,
    pub refuse_to_start: HashSet<String>,
    pub refuse_to_close: HashSet<String>,
    pub list_fails: bool,
    pub lists: usize,
    pub fresh_lists: usize,
    pub observing: Vec<bool>,
    /// "open x", "start x", "stop x" in the order they happened.
    pub events: Vec<String>,
    pub threads: HashSet<ThreadId>,
    pub closed: bool,
    streams: Vec<Arc<Mutex<Fake>>>,
}

struct Fake {
    id: String,
    running: Option<(Callback, Option<Failed>)>,
    is_open: bool,
}

pub fn endpoint(id: &str, name: &str, is_capture: bool) -> Endpoint {
    Endpoint { id: id.to_owned(), name: name.to_owned(), is_capture, is_active: true, transport_id: None }
}

impl World {
    pub fn new() -> Self {
        let world = Self::default();
        world.clock.set(1.0);
        world.state().endpoints = vec![
            endpoint("capture-game", "Game input", true),
            endpoint("capture-chat", "Chat input", true),
            endpoint("capture-mic", "Microphone", true),
            endpoint("speaker-a", "Same name", false),
            endpoint("speaker-b", "Same name", false),
        ];
        world
    }

    pub fn devices(&self) -> Box<dyn Devices> {
        Box::new(FakeDevices(self.clone()))
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn set_active(&self, id: &str, is_active: bool) {
        self.state().endpoints.iter_mut().find(|endpoint| endpoint.id == id).unwrap().is_active = is_active;
    }

    fn streams(&self) -> Vec<Arc<Mutex<Fake>>> {
        self.state().streams.clone()
    }

    fn with<T>(&self, id: &str, mut work: impl FnMut(&mut Fake) -> Option<T>) -> Option<T> {
        self.streams().iter().rev().find_map(|stream| {
            let mut stream = stream.lock().unwrap();
            if stream.id == id { work(&mut stream) } else { None }
        })
    }

    /// How many streams are open on a device.
    pub fn open(&self, id: &str) -> usize {
        self.streams().iter().map(|stream| stream.lock().unwrap()).filter(|stream| stream.id == id && stream.is_open).count()
    }

    pub fn running(&self, id: &str) -> bool {
        self.with(id, |stream| stream.running.as_ref().map(drop)).is_some()
    }

    pub fn anything_open(&self) -> bool {
        self.streams().iter().any(|stream| stream.lock().unwrap().is_open)
    }

    /// Delivers a packet to whoever records from the device.
    pub fn record(&self, id: &str, samples: &mut [f32]) {
        for stream in self.streams() {
            let mut stream = stream.lock().unwrap();
            if stream.id == id
                && let Some((callback, _)) = &mut stream.running
            {
                callback(samples);
            }
        }
    }

    /// Asks for sound as the device would, from the newest stream on it. Nothing where nobody plays.
    pub fn play_into(&self, id: &str, samples: &mut [f32]) {
        self.with(id, |stream| {
            let (callback, _) = stream.running.as_mut()?;
            // What a device hands out is not cleared.
            samples.fill(f32::NAN);
            callback(samples);
            Some(())
        });
    }

    pub fn play(&self, id: &str, frames: usize) -> Vec<f32> {
        let mut samples = vec![0.0; frames * self.format(id).channels];
        self.play_into(id, &mut samples);
        samples
    }

    /// The device stops working on its own.
    pub fn lose(&self, id: &str, kind: ErrorKind, message: &str) {
        let failed = self.with(id, |stream| stream.running.as_mut()?.1.take()).expect("running");
        failed(Error::new(kind, message));
    }

    pub fn format(&self, id: &str) -> Format {
        self.state().formats.get(id).copied().unwrap_or(Format { rate: 48000, channels: 2 })
    }

    fn open_stream(&self, id: &str) -> Result<Box<dyn Stream>> {
        let format = self.format(id);
        let mut state = self.state();
        state.threads.insert(std::thread::current().id());
        if let Some(error) = state.refuse_to_open.get(id) {
            return Err(error.clone());
        }
        state.events.push(format!("open {id}"));
        let fake = Arc::new(Mutex::new(Fake { id: id.to_owned(), running: None, is_open: true }));
        state.streams.push(fake.clone());
        Ok(Box::new(FakeStream { world: self.clone(), fake, format }))
    }
}

struct FakeDevices(World);

impl Devices for FakeDevices {
    fn endpoints(&mut self, fresh: bool) -> Result<Vec<Endpoint>> {
        let mut state = self.0.state();
        state.threads.insert(std::thread::current().id());
        state.lists += 1;
        state.fresh_lists += usize::from(fresh);
        if state.list_fails { Err(Error::device("Fixture unplug event.")) } else { Ok(state.endpoints.clone()) }
    }

    fn set_observing(&mut self, observing: bool) -> Result<()> {
        self.0.state().observing.push(observing);
        Ok(())
    }

    fn capture(&self, id: &str, _latency_ms: u32) -> Result<Box<dyn Stream>> {
        self.0.open_stream(id)
    }

    fn render(&self, id: &str, _latency_ms: u32) -> Result<Box<dyn Stream>> {
        self.0.open_stream(id)
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.0.clock.clone()
    }
}

impl Drop for FakeDevices {
    fn drop(&mut self) {
        self.0.state().closed = true;
    }
}

struct FakeStream {
    world: World,
    fake: Arc<Mutex<Fake>>,
    format: Format,
}

impl FakeStream {
    fn note(&self, what: &str) -> String {
        let id = self.fake.lock().unwrap().id.clone();
        self.world.state().events.push(format!("{what} {id}"));
        id
    }
}

impl Stream for FakeStream {
    fn format(&self) -> Format {
        self.format
    }

    fn start(&mut self, callback: Callback, failed: Failed) -> Result<()> {
        let id = self.note("start");
        if self.world.state().refuse_to_start.contains(&id) {
            return Err(Error::device("Fixture did not start."));
        }
        self.fake.lock().unwrap().running = Some((callback, Some(failed)));
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        if !self.fake.lock().unwrap().is_open {
            return Ok(());
        }
        let id = self.note("stop");
        let mut fake = self.fake.lock().unwrap();
        fake.running = None;
        fake.is_open = false;
        if self.world.state().refuse_to_close.contains(&id) { Err(Error::device("Fixture did not close.")) } else { Ok(()) }
    }
}

impl Drop for FakeStream {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
