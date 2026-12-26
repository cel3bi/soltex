//! Playing sounds: reading them, and sending them to the speakers.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation::{
    IMFSourceReader, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MFAudioFormat_Float,
    MFMediaType_Audio,
};
use windows::core::Result;

use crate::mf::{self, Media};
use crate::win::Event;

/// Everything is mixed as this many frames a second, of two channels.
pub(crate) const RATE: u32 = 48_000;
pub(crate) const CHANNELS: usize = 2;

pub(crate) fn frames(seconds: f64) -> u64 {
    (seconds * f64::from(RATE)) as u64
}

pub(crate) enum Source {
    Memory(&'static [u8]),
    File(PathBuf),
}

/// A sound, read bit by bit as it's played.
pub(crate) struct Track {
    kind: Kind,
    /// Read, but not played yet.
    ready: Vec<f32>,
    at: usize,
    ended: bool,
    /// Frames played since the beginning.
    pub(crate) played: u64,
    /// In seconds.
    pub(crate) length: Option<f64>,
}

enum Kind {
    Reader(IMFSourceReader),
    /// Two tones in turn, for when nothing else can be played.
    Plain,
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

impl Track {
    pub(crate) fn open(media: &Media, source: &Source) -> std::result::Result<Self, String> {
        let open = || -> Result<Self> {
            let reader = match source {
                Source::Memory(bytes) => media.read_mp3(bytes)?,
                Source::File(file) => media.read_file(file, None)?,
            };
            let format = media.media_type()?;
            unsafe {
                format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                format.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
                format.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
                format.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
                format.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
                reader.SetCurrentMediaType(STREAM, None, &format)?;
            }
            let length = mf::length(&reader);
            let mut track = Self { kind: Kind::Reader(reader), ready: Vec::new(), at: 0, ended: false, played: 0, length };
            track.refill()?; // the first bit now, so it starts on cue
            Ok(track)
        };
        let track = open().map_err(|error| error.message().trim().to_owned())?;
        if track.ready.is_empty() { Err("There's no sound in it.".into()) } else { Ok(track) }
    }

    pub(crate) fn plain() -> Self {
        Self { kind: Kind::Plain, ready: Vec::new(), at: 0, ended: false, played: 0, length: None }
    }

    /// Reads on. Nothing more to read: it has ended.
    fn refill(&mut self) -> Result<()> {
        self.ready.clear();
        self.at = 0;
        let Kind::Reader(reader) = &self.kind else { return Ok(()) };
        while self.ready.is_empty() && !self.ended {
            let (mut flags, mut sample) = (0, None);
            unsafe { reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample)) }?;
            if flags as i32 & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) != 0 {
                self.ended = true;
            }
            if let Some(sample) = sample {
                let buffer = unsafe { sample.ConvertToContiguousBuffer() }?;
                mf::with_bytes(&buffer, |bytes| {
                    self.ready.extend(bytes.as_chunks::<4>().0.iter().map(|&four| f32::from_le_bytes(four)));
                })?;
            }
        }
        Ok(())
    }

    /// Adds it to what's there, this loud: from the first number to the second. False once it has ended. Something that fails half
    /// way has ended too.
    pub(crate) fn mix(&mut self, out: &mut [f32], (from, to): (f32, f32), looping: bool) -> bool {
        let step = (to - from) / (out.len() / CHANNELS).max(1) as f32;
        let mut volume = from;
        for frame in out.as_chunks_mut::<CHANNELS>().0 {
            if matches!(self.kind, Kind::Plain) {
                let sound = plain(self.played);
                frame.iter_mut().for_each(|sample| *sample += sound * volume);
            } else {
                if self.at + CHANNELS > self.ready.len() && self.refill().is_err() {
                    self.ended = true;
                }
                if self.ready.is_empty() && (!looping || !self.rewind()) {
                    return false;
                }
                for (sample, sound) in frame.iter_mut().zip(&self.ready[self.at..]) {
                    *sample += sound * volume;
                }
                self.at += CHANNELS;
            }
            self.played += 1;
            volume += step;
        }
        true
    }

    /// Back to the beginning. False if it can't be, or there's nothing there.
    pub(crate) fn rewind(&mut self) -> bool {
        self.played = 0;
        self.ended = false;
        match &self.kind {
            Kind::Plain => true,
            Kind::Reader(reader) => mf::rewind(reader).and_then(|()| self.refill()).is_ok() && !self.ready.is_empty(),
        }
    }
}

fn plain(frame: u64) -> f32 {
    let second = frame as f64 / f64::from(RATE);
    let pitch = if second % 1.0 < 0.5 { 960.0 } else { 770.0 };
    // A bit of the third harmonic makes it carry.
    let turn = second * pitch * std::f64::consts::TAU;
    (turn.sin() * 0.7 + (turn * 3.0).sin() * 0.2) as f32
}

/// Where the sound goes. Lives on the thread that mixes it.
pub(crate) trait Output {
    /// Waits until there's something to do: room for more, or `wake`.
    fn wait(&mut self, wake: &Event);
    /// How many frames fit now.
    fn room(&mut self) -> usize;
    fn write(&mut self, samples: &[f32]);
    /// Written, but not heard yet.
    fn waiting(&self) -> u64;
}

/// Makes one, on the thread that uses it.
pub(crate) type Open = std::sync::Arc<dyn Fn() -> Box<dyn Output> + Send + Sync>;

/// Goes nowhere, as fast as it would be heard.
pub(crate) struct Silent {
    start: Instant,
    written: u64,
}

impl Silent {
    pub(crate) fn new() -> Self {
        Self { start: Instant::now(), written: 0 }
    }

    fn heard(&self) -> u64 {
        frames(self.start.elapsed().as_secs_f64()).min(self.written)
    }
}

const QUEUE: u64 = RATE as u64 * 60 / 1000;

impl Output for Silent {
    fn wait(&mut self, wake: &Event) {
        wake.handle().signaled(15);
    }
    fn room(&mut self) -> usize {
        let now = frames(self.start.elapsed().as_secs_f64());
        if now > self.written {
            // Whoever feeds it was late. That was silence.
            self.start += Duration::from_secs_f64((now - self.written) as f64 / f64::from(RATE));
        }
        QUEUE.saturating_sub(self.waiting()) as usize
    }
    fn write(&mut self, samples: &[f32]) {
        self.written += (samples.len() / CHANNELS) as u64;
    }
    fn waiting(&self) -> u64 {
        self.written - self.heard()
    }
}

/// The PC's own speakers. Not in test builds at all.
#[cfg(not(test))]
pub(crate) use speakers::{Speakers, default_device, device_id, devices};

#[cfg(not(test))]
mod speakers {
    use super::*;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        WAVEFORMATEX, eMultimedia, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::System::Threading::WaitForMultipleObjects;

    /// The speakers Windows uses, whichever those are: unplugging or switching them moves the sound along. While there are none, it
    /// goes on in silence.
    pub(crate) struct Speakers {
        stream: Option<Stream>,
        silent: Silent,
        looked: Instant,
    }

    struct Stream {
        device: String,
        client: IAudioClient,
        render: IAudioRenderClient,
        size: u32,
        ready: Event,
    }

    impl Speakers {
        pub(crate) fn new() -> Self {
            Self { stream: Stream::open().ok(), silent: Silent::new(), looked: Instant::now() }
        }

        /// Follows the owner's choice of speakers, and theirs who tries to get away from the noise.
        fn look(&mut self) {
            if self.looked.elapsed() < Duration::from_millis(700) {
                return;
            }
            self.looked = Instant::now();
            let now = default_device().and_then(|device| device_id(&device));
            if let Ok(now) = now
                && self.stream.as_ref().is_none_or(|stream| stream.device != now)
            {
                self.lose();
                self.stream = Stream::open().ok();
            }
        }

        fn lose(&mut self) {
            self.stream = None;
            self.silent = Silent::new();
        }
    }

    impl Stream {
        fn open() -> Result<Self> {
            let device = default_device()?;
            let block = (CHANNELS * size_of::<f32>()) as u16;
            const FLOAT: u16 = 3;
            let format = WAVEFORMATEX {
                wFormatTag: FLOAT,
                nChannels: CHANNELS as u16,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let ready = Event::new()?;
            unsafe {
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let flags =
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 600_000, 0, &format, None)?;
                client.SetEventHandle(ready.handle().raw())?;
                let render = client.GetService()?;
                let size = client.GetBufferSize()?;
                client.Start()?;
                Ok(Self { device: device_id(&device)?, client, render, size, ready })
            }
        }

        fn write(&self, samples: &[f32]) -> Result<()> {
            let count = (samples.len() / CHANNELS) as u32;
            unsafe {
                let there = self.render.GetBuffer(count)?;
                std::ptr::copy_nonoverlapping(samples.as_ptr(), there.cast::<f32>(), count as usize * CHANNELS);
                self.render.ReleaseBuffer(count, 0)
            }
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            let _ = unsafe { self.client.Stop() };
        }
    }

    impl Output for Speakers {
        fn wait(&mut self, wake: &Event) {
            match &self.stream {
                Some(stream) => {
                    unsafe { WaitForMultipleObjects(&[wake.handle().raw(), stream.ready.handle().raw()], false, 100) };
                }
                None => self.silent.wait(wake),
            }
            self.look();
        }

        fn room(&mut self) -> usize {
            let Some(stream) = &self.stream else { return self.silent.room() };
            match unsafe { stream.client.GetCurrentPadding() } {
                Ok(padding) => stream.size.saturating_sub(padding) as usize,
                Err(_) => {
                    self.lose();
                    0
                }
            }
        }

        fn write(&mut self, samples: &[f32]) {
            match &self.stream {
                Some(stream) if stream.write(samples).is_ok() => {}
                Some(_) => self.lose(),
                None => self.silent.write(samples),
            }
        }

        fn waiting(&self) -> u64 {
            match &self.stream {
                Some(stream) => unsafe { stream.client.GetCurrentPadding() }.map_or(0, u64::from),
                None => self.silent.waiting(),
            }
        }
    }

    pub(crate) fn devices() -> Result<IMMDeviceEnumerator> {
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
    }

    pub(crate) fn default_device() -> Result<IMMDevice> {
        unsafe { devices()?.GetDefaultAudioEndpoint(eRender, eMultimedia) }
    }

    pub(crate) fn device_id(device: &IMMDevice) -> Result<String> {
        unsafe {
            let text = device.GetId()?;
            let id = String::from_utf16_lossy(text.as_wide());
            CoTaskMemFree(Some(text.0.cast()));
            Ok(id)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A sound file with nothing in it but this much of a tone, or of silence.
    pub(crate) fn wave(seconds: f64, loud: bool) -> Vec<u8> {
        const RATE: u32 = 8000;
        let samples: Vec<u8> = (0..(seconds * f64::from(RATE)) as u32)
            .flat_map(|n| (if loud { (f64::from(n) * 0.5).sin() * 12000.0 } else { 0.0 } as i16).to_le_bytes())
            .collect();
        crate::speech::wave_file(&samples, RATE)
    }

    #[test]
    fn every_sound_that_comes_with_vigil_can_be_played() {
        let media = Media::start().unwrap();
        for sound in crate::tones::TONES.iter().map(|tone| tone.sound).filter(|sound| !sound.is_empty()).chain([crate::tones::BEEP]) {
            let mut track = Track::open(&media, &Source::Memory(sound)).unwrap();
            let mut out = vec![0.0; RATE as usize * CHANNELS];
            let whole = track.mix(&mut out, (1.0, 1.0), true);
            assert!(whole && out.iter().any(|sample| sample.abs() > 0.05));
            assert!(track.length.unwrap() > 0.2);
        }
    }

    #[test]
    fn a_file_plays_once_or_over_and_over() {
        let home = crate::home::scratch::Scratch::new();
        // Names Windows could take for an address are only names.
        let file = home.folder().join("100% #1 horn.wav");
        std::fs::write(&file, wave(0.5, true)).unwrap();
        let media = Media::start().unwrap();
        let mut track = Track::open(&media, &Source::File(file.clone())).unwrap();
        assert!((track.length.unwrap() - 0.5).abs() < 0.1);
        let mut out = vec![0.0; frames(0.8) as usize * CHANNELS];
        assert!(!track.mix(&mut out, (1.0, 1.0), false));
        assert!((track.played as f64 - frames(0.5) as f64).abs() < 2000.0, "{}", track.played);
        assert!(out[frames(0.2) as usize..][..200].iter().any(|sample| sample.abs() > 0.2));
        assert!(track.rewind() && track.mix(&mut out, (0.5, 0.0), true));

        let nonsense = home.folder().join("nonsense.wav");
        std::fs::write(&nonsense, "not a sound at all, whatever its name says").unwrap();
        assert!(Track::open(&media, &Source::File(nonsense)).is_err());
        assert!(Track::open(&media, &Source::File(home.folder().join("gone.mp3"))).is_err());
    }

    #[test]
    fn something_always_sounds() {
        let mut out = vec![0.0; 9600];
        assert!(Track::plain().mix(&mut out, (0.0, 1.0), false));
        assert!(out[9000..].iter().any(|sample| sample.abs() > 0.5) && out[..20].iter().all(|sample| sample.abs() < 0.1));
    }
}
