//! Runs the mixer on a thread of its own, which every device operation happens on.

use super::mixer::Mixer;
use super::models::{AudioProfile, HostSnapshot};
use crate::devices::Devices;
use crate::error::{Error, Result};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

const QUEUE: usize = 64;
/// While audio runs, a lost device should be replaced soon; otherwise only the device list needs to stay current.
const ACTIVE_POLL: Duration = Duration::from_millis(500);
const IDLE_POLL: Duration = Duration::from_millis(2000);

/// Makes the devices on the thread that will use them.
pub(crate) type OpenDevices = Box<dyn FnOnce() -> Result<Box<dyn Devices>> + Send>;

type Request = Box<dyn FnOnce(&mut Mixer) + Send>;

enum Message {
    Request(Request),
    /// A device stopped by itself.
    DeviceStopped,
    Close,
}

pub(crate) struct Controller {
    messages: SyncSender<Message>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl Controller {
    /// Loads the profile and gets the devices ready. Opens nothing until it is told to start.
    pub fn new(profile: Option<PathBuf>, open: OpenDevices, polls: bool) -> Result<Self> {
        let (messages, inbox) = sync_channel(QUEUE);
        let (ready, opened) = sync_channel(1);
        let wake = messages.clone();
        let failed = Arc::new(move || _ = wake.try_send(Message::DeviceStopped));
        let run = move || {
            let mixer = match open() {
                Ok(devices) => Mixer::new(devices, profile, failed),
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return Ok(());
                }
            };
            let _ = ready.send(Ok(()));
            work(mixer, &inbox, polls)
        };
        let thread = std::thread::Builder::new().name("Soltex audio".to_owned()).spawn(run);
        let thread = thread.map_err(|_| Error::device("The audio engine couldn't be started."))?;
        let controller = Self { messages, thread: Some(thread) };
        opened.recv().unwrap_or_else(|_| Err(stopped()))?;
        Ok(controller)
    }

    pub fn read(&self) -> Result<HostSnapshot> {
        self.request(|mixer| Ok(mixer.read()))
    }

    pub fn start(&self) -> Result<HostSnapshot> {
        self.request(Mixer::start)
    }

    pub fn stop(&self) -> Result<HostSnapshot> {
        self.request(|mixer| Ok(mixer.stop()))
    }

    pub fn apply(&self, profile: AudioProfile) -> Result<HostSnapshot> {
        self.request(move |mixer| mixer.apply(profile))
    }

    pub fn start_stream(&self) -> Result<HostSnapshot> {
        self.request(Mixer::start_stream)
    }

    pub fn start_test(&self, endpoint: String) -> Result<HostSnapshot> {
        self.request(move |mixer| mixer.start_test(&endpoint))
    }

    pub fn stop_test(&self) -> Result<HostSnapshot> {
        self.request(|mixer| Ok(mixer.stop_test()))
    }

    /// Runs one request after those before it and waits for its answer.
    pub(super) fn request<T: Send + 'static>(&self, work: impl FnOnce(&mut Mixer) -> Result<T> + Send + 'static) -> Result<T> {
        let (reply, answer) = sync_channel(1);
        let request: Request = Box::new(move |mixer| {
            let _ = reply.send(mixer.resume().and_then(|()| work(mixer)));
        });
        match self.messages.try_send(Message::Request(request)) {
            Ok(()) => answer.recv().unwrap_or_else(|_| Err(stopped())),
            Err(TrySendError::Full(_)) => Err(Error::busy("Audio host command queue is busy.")),
            Err(TrySendError::Disconnected(_)) => Err(stopped()),
        }
    }

    /// False once its thread has broken down.
    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|thread| !thread.is_finished())
    }

    /// Finishes the waiting requests, fades out and closes every device.
    pub fn close(mut self) -> Result<()> {
        self.finish()
    }

    fn finish(&mut self) -> Result<()> {
        let Some(thread) = self.thread.take() else { return Ok(()) };
        let _ = self.messages.send(Message::Close);
        thread.join().unwrap_or_else(|_| Err(stopped()))
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn stopped() -> Error {
    Error::device("The audio engine stopped unexpectedly. Restart Soltex to use audio again.")
}

fn work(mut mixer: Mixer, inbox: &Receiver<Message>, polls: bool) -> Result<()> {
    loop {
        // With audio off and nobody asking there is nothing to keep current, so it waits without waking up.
        let message = if polls && (mixer.is_observing() || mixer.is_active()) {
            inbox.recv_timeout(if mixer.is_active() { ACTIVE_POLL } else { IDLE_POLL })
        } else {
            inbox.recv().map_err(RecvTimeoutError::from)
        };
        match message {
            Ok(Message::Request(request)) => request(&mut mixer),
            Ok(Message::DeviceStopped) => mixer.tick(),
            Err(RecvTimeoutError::Timeout) => mixer.poll(),
            Ok(Message::Close) | Err(RecvTimeoutError::Disconnected) => return mixer.close(),
        }
    }
}

#[cfg(test)]
#[path = "controller_tests.rs"]
mod tests;
