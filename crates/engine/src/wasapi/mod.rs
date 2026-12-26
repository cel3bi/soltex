//! The real devices: Windows' shared-mode audio, driven by the devices' own events.

mod com;
mod endpoints;
mod stream;

use crate::devices::{Devices, Stream};
use crate::error::Result;
use crate::host::models::Endpoint;
use crate::resample::{Clock, SystemClock};
use endpoints::Endpoints;
use std::sync::Arc;
use stream::{Direction, WasapiStream};

pub(crate) struct WindowsDevices {
    endpoints: Endpoints,
    clock: Arc<SystemClock>,
}

impl WindowsDevices {
    /// Opens no device. Belongs to the thread it was made on.
    pub fn open() -> Result<Box<dyn Devices>> {
        let clock = Arc::new(SystemClock::default());
        Ok(Box::new(Self { endpoints: Endpoints::new(clock.clone())?, clock }))
    }
}

impl Devices for WindowsDevices {
    fn endpoints(&mut self, fresh: bool) -> Result<Vec<Endpoint>> {
        self.endpoints.list(fresh)
    }

    fn set_observing(&mut self, observing: bool) -> Result<()> {
        self.endpoints.set_observing(observing);
        Ok(())
    }

    fn capture(&self, id: &str, latency_ms: u32) -> Result<Box<dyn Stream>> {
        Ok(Box::new(WasapiStream::open(id, Direction::Capture, latency_ms)?))
    }

    fn render(&self, id: &str, latency_ms: u32) -> Result<Box<dyn Stream>> {
        Ok(Box::new(WasapiStream::open(id, Direction::Render, latency_ms)?))
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }
}
