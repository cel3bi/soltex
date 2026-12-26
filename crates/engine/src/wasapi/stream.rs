//! One open device. Everything about it happens on a thread of its own, so a driver that hangs blocks nobody else.

use super::com::{Com, enumerator, explain};
use crate::devices::{Callback, Failed, Format, Stream};
use crate::error::{Error, Result};
use crate::event::Event;
use crate::settings::{MAXIMUM_RATE, MINIMUM_RATE};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice,
    IMMEndpoint, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, WaitForMultipleObjects};
use windows::core::{GUID, HSTRING, Interface, w};

/// A device that takes longer than this to open or start is given up on. Bluetooth headsets take a second or two.
const OPEN_PATIENCE: Duration = Duration::from_secs(5);
const CLOSE_PATIENCE: Duration = Duration::from_secs(2);
/// Without an event for this long, ask Windows whether the device is still there.
const QUIET_CHECK_MS: u32 = 500;

const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Direction {
    Capture,
    Render,
}

pub(super) struct WasapiStream {
    format: Format,
    stop: Arc<Event>,
    start: Option<Sender<Start>>,
    /// Disconnects when the thread has closed the device.
    closed: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

struct Start {
    callback: Callback,
    failed: Failed,
    started: Sender<Result<()>>,
}

impl WasapiStream {
    /// Opens the device without starting it.
    pub fn open(id: &str, direction: Direction, latency_ms: u32) -> Result<Self> {
        let stop = Arc::new(Event::automatic()?);
        let (ready, opened) = channel();
        let (start, starts) = channel();
        let (closing, closed) = channel();
        let (id, stops) = (HSTRING::from(id), stop.clone());
        let run = move || {
            let _closing: Sender<()> = closing;
            // The audio code should never panic; if it does, the channel fails and the engine lives on.
            let _ = catch_unwind(AssertUnwindSafe(|| match Device::open(&id, direction, latency_ms) {
                Ok(device) => {
                    if ready.send(Ok(device.format)).is_ok()
                        && let Ok(start) = starts.recv()
                    {
                        device.run(start, &stops);
                    }
                }
                Err(error) => _ = ready.send(Err(error)),
            }));
        };
        let thread = std::thread::Builder::new().name("Soltex audio device".to_owned()).spawn(run);
        let thread = thread.map_err(|_| Error::device("The device couldn't be opened."))?;
        let format = opened.recv_timeout(OPEN_PATIENCE).unwrap_or_else(|problem| Err(no_answer(problem)))?;
        Ok(Self { format, stop, start: Some(start), closed, thread: Some(thread) })
    }
}

fn no_answer(problem: RecvTimeoutError) -> Error {
    Error::device(match problem {
        RecvTimeoutError::Timeout => "The device didn't answer in time.",
        RecvTimeoutError::Disconnected => "The device couldn't be opened.",
    })
}

impl Stream for WasapiStream {
    fn format(&self) -> Format {
        self.format
    }

    fn start(&mut self, callback: Callback, failed: Failed) -> Result<()> {
        let (started, answer) = channel();
        let start = self.start.take().ok_or_else(|| Error::device("The device was already started."))?;
        start.send(Start { callback, failed, started }).map_err(|_| no_answer(RecvTimeoutError::Disconnected))?;
        answer.recv_timeout(OPEN_PATIENCE).unwrap_or_else(|problem| Err(no_answer(problem)))
    }

    fn stop(&mut self) -> Result<()> {
        self.stop.set();
        self.start = None;
        let Some(thread) = self.thread.take() else { return Ok(()) };
        if self.closed.recv_timeout(CLOSE_PATIENCE) == Err(RecvTimeoutError::Timeout) {
            // The thread stays behind with its device; waiting for it could take forever.
            return Err(Error::device("A device didn't close in time."));
        }
        let _ = thread.join();
        Ok(())
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Fields are let go from top to bottom: everything COM before COM itself.
struct Device {
    service: Service,
    client: IAudioClient,
    ready: Event,
    _com: Com,
    direction: Direction,
    format: Format,
    buffer: u32,
}

enum Service {
    Capture(IAudioCaptureClient),
    Render(IAudioRenderClient),
}

impl Device {
    fn open(id: &HSTRING, direction: Direction, latency_ms: u32) -> Result<Self> {
        let com = Com::start()?;
        let device = unsafe { enumerator(&com)?.GetDevice(id) }.map_err(|error| explain(&error, direction))?;
        check(&device, direction)?;
        let ready = Event::automatic()?;
        let open = || unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = MixFormat::of(&client)?;
            let (format, convert) = choose(mix.describe(), direction);
            let own = WAVEFORMATEX {
                wFormatTag: FORMAT_FLOAT,
                nChannels: format.channels as u16,
                nSamplesPerSec: format.rate,
                nAvgBytesPerSec: format.rate * 4 * format.channels as u32,
                nBlockAlign: 4 * format.channels as u16,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let conversion = if convert { AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY } else { 0 };
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | conversion;
            let used = if convert { &raw const own } else { mix.0.cast_const() };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, i64::from(latency_ms) * 10_000, 0, used, None)?;
            client.SetEventHandle(ready.handle())?;
            let service = match direction {
                Direction::Capture => Service::Capture(client.GetService()?),
                Direction::Render => Service::Render(client.GetService()?),
            };
            let buffer = client.GetBufferSize()?;
            windows::core::Result::Ok((service, client, format, buffer))
        };
        let (service, client, format, buffer) = open().map_err(|error| explain(&error, direction))?;
        Ok(Self { service, client, ready, _com: com, direction, format, buffer })
    }

    /// Plays or records until it is told to stop or the device fails.
    fn run(self, Start { mut callback, failed, started }: Start, stop: &Event) {
        let _priority = AudioPriority::raise();
        let mut packet = vec![0.0; self.buffer as usize * self.format.channels];
        let mut begin = || {
            // The first sound is ready before the device asks for it.
            if let Service::Render(render) = &self.service {
                self.fill(render, &mut callback)?;
            }
            unsafe { self.client.Start() }
        };
        let begun = begin().map_err(|error| explain(&error, self.direction));
        let running = begun.is_ok();
        let _ = started.send(begun);
        if !running {
            return;
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            loop {
                match wait(&[stop, &self.ready], QUIET_CHECK_MS) {
                    WAIT_OBJECT_0 => return Ok(()),
                    WAIT_FAILED => return Err(Error::device("Windows stopped answering for this device.")),
                    _ => match &self.service {
                        Service::Capture(capture) => self.drain(capture, &mut packet, &mut callback),
                        Service::Render(render) => self.fill(render, &mut callback),
                    }
                    .map_err(|error| explain(&error, self.direction))?,
                }
            }
        }));
        let _ = unsafe { self.client.Stop() };
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => failed(error),
            Err(_) => failed(Error::device("Sound processing stopped unexpectedly.")),
        }
    }

    /// Tops the device's buffer up.
    fn fill(&self, render: &IAudioRenderClient, callback: &mut Callback) -> windows::core::Result<()> {
        unsafe {
            let frames = self.buffer.saturating_sub(self.client.GetCurrentPadding()?);
            if frames > 0 {
                let samples = render.GetBuffer(frames)?.cast::<f32>();
                callback(std::slice::from_raw_parts_mut(samples, frames as usize * self.format.channels));
                render.ReleaseBuffer(frames, 0)?;
            }
        }
        Ok(())
    }

    /// Takes every waiting packet out of the device's buffer.
    fn drain(&self, capture: &IAudioCaptureClient, packet: &mut Vec<f32>, callback: &mut Callback) -> windows::core::Result<()> {
        while unsafe { capture.GetNextPacketSize()? } > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
            unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
            let count = frames as usize * self.format.channels;
            if count > packet.len() {
                // Never seen: a packet larger than the whole buffer.
                packet.resize(count, 0.0);
            }
            let samples = &mut packet[..count];
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                samples.fill(0.0);
            } else {
                unsafe { std::ptr::copy_nonoverlapping(data.cast::<f32>(), samples.as_mut_ptr(), count) };
            }
            unsafe { capture.ReleaseBuffer(frames)? };
            if frames > 0 {
                callback(samples);
            }
        }
        Ok(())
    }
}

fn check(device: &IMMDevice, direction: Direction) -> Result<()> {
    let state = unsafe { device.GetState() }.map_err(|error| explain(&error, direction))?;
    if state != DEVICE_STATE_ACTIVE {
        return Err(Error::device("The device is not connected or is turned off."));
    }
    let flow = unsafe { device.cast::<IMMEndpoint>().and_then(|endpoint| endpoint.GetDataFlow()) };
    let flow = flow.map_err(|error| explain(&error, direction))?;
    match (direction, flow == eCapture) {
        (Direction::Capture, false) => Err(Error::invalid("Choose an active capture input, not a playback speaker.")),
        (Direction::Render, true) => Err(Error::invalid("Choose a playback device, not a capture input.")),
        _ => Ok(()),
    }
}

/// The format Windows mixes at for a device, freed after use.
struct MixFormat(*mut WAVEFORMATEX);

/// What matters of it.
#[derive(Clone, Copy)]
struct Described {
    rate: u32,
    channels: usize,
    is_float: bool,
}

impl MixFormat {
    fn of(client: &IAudioClient) -> windows::core::Result<Self> {
        unsafe { client.GetMixFormat() }.map(Self)
    }

    fn describe(&self) -> Described {
        // The structures are packed, so they are copied out instead of borrowed.
        let format = unsafe { self.0.read_unaligned() };
        let (tag, bits, extra) = (format.wFormatTag, format.wBitsPerSample, format.cbSize);
        let extended = tag == FORMAT_EXTENSIBLE && usize::from(extra) >= size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>();
        let subtype = extended.then(|| unsafe { self.0.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() }.SubFormat);
        let is_float = bits == 32 && (tag == FORMAT_FLOAT || subtype == Some(SUBTYPE_FLOAT));
        Described { rate: format.nSamplesPerSec, channels: format.nChannels.into(), is_float }
    }
}

impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

/// The format to use a device with, and whether Windows has to convert to it. A surround output gets stereo, an unusual
/// rate the nearest one the engine works at.
fn choose(mix: Described, direction: Direction) -> (Format, bool) {
    let most = if direction == Direction::Capture { 8 } else { 2 };
    let channels = if mix.is_float && (1..=most).contains(&mix.channels) { mix.channels } else { mix.channels.clamp(1, 2) };
    let rate = mix.rate.clamp(MINIMUM_RATE, MAXIMUM_RATE);
    (Format { rate, channels }, !mix.is_float || channels != mix.channels || rate != mix.rate)
}

/// Asks Windows to run this thread like other audio threads, before ordinary work, until it is dropped.
struct AudioPriority(Option<HANDLE>);

impl AudioPriority {
    fn raise() -> Self {
        let mut task = 0;
        Self(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) }.ok())
    }
}

impl Drop for AudioPriority {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

fn wait(events: &[&Event; 2], milliseconds: u32) -> WAIT_EVENT {
    unsafe { WaitForMultipleObjects(&events.map(Event::handle), false, milliseconds) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_used_in_their_own_format_where_possible() {
        let choose = |rate, channels, is_float, direction| {
            let (format, converted) = choose(Described { rate, channels, is_float }, direction);
            (format.rate, format.channels, converted)
        };
        assert_eq!(choose(48000, 2, true, Direction::Render), (48000, 2, false));
        assert_eq!(choose(44100, 1, true, Direction::Render), (44100, 1, false));
        assert_eq!(choose(96000, 4, true, Direction::Capture), (96000, 4, false));
        // Surround speakers get stereo.
        assert_eq!(choose(48000, 8, true, Direction::Render), (48000, 2, true));
        assert_eq!(choose(48000, 16, true, Direction::Capture), (48000, 2, true));
        assert_eq!(choose(48000, 2, false, Direction::Capture), (48000, 2, true));
        assert_eq!(choose(384_000, 2, true, Direction::Render), (192_000, 2, true));
    }

    #[test]
    fn a_missing_device_is_refused_in_plain_words() {
        for direction in [Direction::Capture, Direction::Render] {
            let error = WasapiStream::open("{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}", direction, 40).err().unwrap();
            assert!(!error.message().is_empty());
        }
    }

    #[test]
    fn the_stop_event_wins_over_the_devices() {
        let (stop, ready) = (Event::automatic().unwrap(), Event::automatic().unwrap());
        ready.set();
        stop.set();
        assert_eq!(wait(&[&stop, &ready], 0), WAIT_OBJECT_0);
        assert_eq!(wait(&[&stop, &ready], 0).0, WAIT_OBJECT_0.0 + 1);
        assert_ne!(wait(&[&stop, &ready], 0), WAIT_OBJECT_0);
    }
}
