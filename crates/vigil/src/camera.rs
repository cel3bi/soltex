//! Films whoever typed the wrong PIN: a video without sound, and a photo every few seconds, into the capture folder. Nothing
//! leaves the PC from here; the alerts send the files.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, E_UNEXPECTED, ERROR_BUSY, ERROR_SHARING_VIOLATION};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaSource, IMFMediaType, IMFSinkWriter, IMFSourceReader, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_E_HW_MFT_FAILED_START_STREAMING,
    MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MFMediaType_Video, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{Error, GUID, PWSTR, Result};

use crate::config::VigilConfig;
use crate::home::Home;
use crate::mf::{self, Media};
use crate::picture;
use crate::recordings;

const LONGEST_VIDEO: f64 = 90.0;
/// It's dark until a camera has got used to the light.
const FIRST_PHOTO: Duration = Duration::from_millis(900);
const NEXT_PHOTO: Duration = Duration::from_secs(3);

/// One picture off a camera: brightness for each pixel, then color for each four, with no gaps between the rows.
pub(crate) struct Shot {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    /// In 100 ns, from some beginning of its own.
    at: i64,
}

/// A camera that's on. Belongs to the thread that opened it.
pub(crate) trait Webcam {
    fn name(&self) -> &str;
    /// Waits for the next picture. An error is a sentence for whoever is at the PC.
    fn next(&mut self) -> std::result::Result<Shot, String>;
}

/// The cameras there are. Only [`Connected`] turns a real one on.
pub(crate) trait Webcams: Send + Sync {
    /// Opens the camera with this name, or the first there is if the name is empty.
    fn open(&self, home: &Home, name: &str) -> std::result::Result<Box<dyn Webcam>, String>;
}

/// The cameras on this PC, by name. Turns none of them on. Slow: call from a worker thread.
pub fn cameras(home: &Home) -> Vec<String> {
    let mut names = Vec::new();
    match Media::start().and_then(|media| devices(&media)) {
        Ok(found) => {
            for (name, _) in found {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        Err(error) => home.log(format!("Camera list: {}", error.message().trim())),
    }
    names
}

/// One photo, to see that it works: the file, or what's wrong. Slow, some seconds: call from a worker thread.
pub fn test_photo(home: &Home, config: &VigilConfig) -> std::result::Result<PathBuf, String> {
    #[cfg(not(test))]
    return photo_from(home, config, Arc::new(Connected), Duration::from_millis(1500));
    #[cfg(test)]
    {
        let _ = (home, config);
        Err("There's no camera on this PC.".into())
    }
}

fn photo_from(home: &Home, config: &VigilConfig, webcams: Arc<dyn Webcams>, light: Duration) -> std::result::Result<PathBuf, String> {
    let file = recordings::test_photo(home);
    let _ = fs::remove_file(&file);
    let (answer, result) = channel();
    let (theirs, wanted, photo) = (home.clone(), config.camera_device.trim().to_owned(), file.clone());
    // On a thread of its own, because a driver that hangs can keep it for ever.
    let work = move || -> std::result::Result<(), String> {
        let _com = mf::Com::start();
        let mut webcam = webcams.open(&theirs, &wanted)?;
        let start = Instant::now();
        loop {
            let shot = webcam.next()?;
            if start.elapsed() >= light {
                return write_photo(&shot, &photo).map_err(|error| explain(&error).to_owned());
            }
        }
    };
    let started = std::thread::Builder::new().name("Vigil test photo".into()).spawn(move || {
        let _ = answer.send(work());
    });
    if started.is_err() {
        return Err(explain(&E_UNEXPECTED.into()).into());
    }
    match result.recv_timeout(Duration::from_secs(20)) {
        Ok(Ok(())) if fs::metadata(&file).is_ok_and(|info| info.len() > 0) => Ok(file),
        Ok(Ok(())) => Err("The camera took an empty photo.".into()),
        Ok(Err(problem)) => {
            home.log(format!("Test photo: {problem}"));
            Err(problem)
        }
        Err(_) => Err("The camera didn't answer.".into()),
    }
}

/// In words for whoever's at the PC. A camera another program has may open all the same, and only fail when it's used.
fn explain(error: &Error) -> &'static str {
    let busy = [
        MF_E_HW_MFT_FAILED_START_STREAMING,
        MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED,
        ERROR_BUSY.to_hresult(),
        ERROR_SHARING_VIOLATION.to_hresult(),
    ];
    match error.code() {
        E_ACCESSDENIED => "Windows isn't letting apps use the camera. Turn it on in Windows Settings > Privacy & security > Camera.",
        code if busy.contains(&code) => "Another program is using the camera. Close it, or pick another camera.",
        _ => "The camera couldn't be started.",
    }
}

/// A recording, from when it's started until it's stopped or dropped.
pub(crate) struct Camera {
    home: Home,
    folder: PathBuf,
    called: String,
    shared: Arc<Shared>,
    stopped: Mutex<Stopped>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    latest: Mutex<Option<PathBuf>>,
}

struct Stopped {
    /// The video, if it's whole, once the camera is off.
    ended: Receiver<Option<PathBuf>>,
    result: Option<Option<PathBuf>>,
}

impl Camera {
    /// Starts recording and returns at once: a camera can take seconds to open. `None` if there's nowhere to record to.
    pub(crate) fn start(home: &Home, config: &VigilConfig, webcams: Arc<dyn Webcams>) -> Option<Self> {
        let folder = recordings::folder(home, config);
        if let Err(error) = fs::create_dir_all(&folder) {
            home.log(format!("Camera: capture folder unusable: {}", error.kind()));
            return None;
        }
        let called = recordings::new_name();
        let shared = Arc::new(Shared::default());
        let (tell, ended) = channel();
        let film = Film {
            home: home.clone(),
            wanted: config.camera_device.trim().to_owned(),
            seconds: LONGEST_VIDEO.min(f64::from(config.countdown_seconds) + 5.0),
            file: folder.join(&called),
            shared: shared.clone(),
        };
        let started = crate::crew::call(move || {
            let _com = mf::Com::start();
            let _ = tell.send(film.run(&*webcams));
        });
        if let Err(error) = started {
            home.log(format!("Camera: {error}"));
            return None;
        }
        Some(Self { home: home.clone(), folder, called, shared, stopped: Mutex::new(Stopped { ended, result: None }) })
    }

    /// The video and the photos so far.
    pub(crate) fn files(&self) -> Vec<PathBuf> {
        recordings::of(&self.folder, &self.called)
    }

    /// The newest photo.
    pub(crate) fn latest_photo(&self) -> Option<PathBuf> {
        self.shared.latest.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Starts finishing the video. See [`Self::stop`].
    pub(crate) fn end(&self) {
        self.shared.stop.store(true, Relaxed);
    }

    /// Finishes the video, and turns the camera off. The file if it's whole. Safe to repeat. Slow: up to this long.
    pub(crate) fn stop(&self, limit: Duration) -> Option<PathBuf> {
        self.shared.stop.store(true, Relaxed);
        let mut stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(result) = &stopped.result {
            return result.clone();
        }
        let video = match stopped.ended.recv_timeout(limit) {
            Ok(video) => video,
            Err(_) => {
                self.home.log("Camera: it didn't stop in time.");
                None
            }
        };
        let size = video.as_ref().and_then(|file| fs::metadata(file).ok()).map_or(0, |info| info.len());
        let video = video.filter(|_| size > 0);
        self.home.log(match &video {
            Some(file) => format!("Camera: stopped; {} is {} KB.", file.display(), size / 1024),
            None => "Camera: stopped; no video.".into(),
        });
        stopped.result = Some(video.clone());
        video
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
    }
}

struct Film {
    home: Home,
    wanted: String,
    seconds: f64,
    /// Without its type.
    file: PathBuf,
    shared: Arc<Shared>,
}

impl Film {
    /// Until it's told to stop, or for as long as a video may be. The video, if there's a whole one.
    fn run(&self, webcams: &dyn Webcams) -> Option<PathBuf> {
        let opened = webcams.open(&self.home, &self.wanted).or_else(|problem| {
            if self.wanted.is_empty() {
                return Err(problem);
            }
            self.home.log(format!("Camera: '{}': {problem}", self.wanted));
            webcams.open(&self.home, "") // any is better than none
        });
        let mut webcam = match opened {
            Ok(webcam) => webcam,
            Err(problem) => {
                self.home.log(format!("Camera: {problem}"));
                return None;
            }
        };
        let path = with_type(&self.file, ".mp4");
        let mut media = None;
        let start = Instant::now();
        let (mut photos, mut next_photo) = (0, FIRST_PHOTO);
        let mut video: Option<Video> = None;
        while !self.shared.stop.load(Relaxed) {
            let shot = match webcam.next() {
                Ok(shot) => shot,
                Err(problem) => {
                    self.home.log(format!("Camera: {problem}"));
                    break;
                }
            };
            if start.elapsed() >= next_photo {
                photos += 1;
                next_photo = start.elapsed() + NEXT_PHOTO;
                self.photo(&shot, photos);
                if photos == 1 {
                    // Not before the photo, which matters most: loading all that can take a while.
                    media = Media::start().ok();
                    let made = media
                        .as_ref()
                        .ok_or_else(|| Error::from(E_UNEXPECTED))
                        .and_then(|media| Video::start(media, &path, &shot, self.seconds));
                    match made {
                        Ok(made) => {
                            self.home.log(format!("Camera: recording '{}' to {}.", webcam.name(), path.display()));
                            video = Some(made);
                        }
                        Err(error) => self.home.log(format!("Camera: video: {}", error.message().trim())),
                    }
                }
            }
            if let (Some(film), Some(media)) = (&mut video, &media) {
                if let Err(error) = film.add(media, &shot) {
                    self.home.log(format!("Camera: video: {}", error.message().trim()));
                    break;
                }
                if film.length() >= LONGEST_VIDEO {
                    break;
                }
            }
        }
        drop(webcam);
        // One that isn't finished doesn't play.
        match video?.finish() {
            Ok(()) => Some(path),
            Err(error) => {
                self.home.log(format!("Camera: stop: {}", error.message().trim()));
                None
            }
        }
    }

    fn photo(&self, shot: &Shot, number: u32) {
        let file = with_type(&self.file, &format!("-{number:02}.jpg"));
        match write_photo(shot, &file) {
            Ok(()) => *self.shared.latest.lock().unwrap_or_else(PoisonError::into_inner) = Some(file),
            Err(error) => self.home.log(format!("Camera: photo: {}", error.message().trim())),
        }
    }
}

fn with_type(file: &Path, tail: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(tail);
    name.into()
}

/// Under another name until it's whole.
fn write_photo(shot: &Shot, file: &Path) -> Result<()> {
    let half = with_type(file, ".tmp");
    let written =
        picture::save(&half, picture::Kind::Jpeg, shot.width, shot.height, &shot.colors()).and_then(|()| Ok(fs::rename(&half, file)?));
    if written.is_err() {
        let _ = fs::remove_file(&half);
    }
    written
}

impl Shot {
    /// Blue, green and red for each pixel.
    fn colors(&self) -> Vec<u8> {
        let (width, height) = (self.width as usize, self.height as usize);
        let (light, color) = self.pixels.split_at(width * height);
        // Small pictures and large ones mix their colors by different rules.
        let (red, green_u, green_v, blue) = if height >= 720 { (459, 55, 136, 541) } else { (409, 100, 208, 516) };
        let mut out = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            let pairs = &color[y / 2 * width..][..width];
            for x in 0..width {
                let bright = 298 * (i32::from(light[y * width + x]) - 16) + 128;
                let (u, v) = (i32::from(pairs[x & !1]) - 128, i32::from(pairs[x | 1]) - 128);
                let byte = |value: i32| (value >> 8).clamp(0, 255) as u8;
                out.extend([byte(bright + blue * u), byte(bright - green_u * u - green_v * v), byte(bright + red * v)]);
            }
        }
        out
    }
}

/// An MP4 being made.
struct Video {
    sink: IMFSinkWriter,
    stream: u32,
    size: (u32, u32),
    /// When the first picture was taken, and the last.
    first: Option<i64>,
    last: i64,
}

impl Video {
    /// Small enough that this many seconds of it can be sent.
    fn start(media: &Media, file: &Path, shot: &Shot, seconds: f64) -> Result<Self> {
        let attributes = media.attributes()?;
        let bits = (9.0 * 1024.0 * 1024.0 * 8.0 / seconds.max(10.0)).clamp(700_000.0, 3_000_000.0) as u32;
        unsafe {
            attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            let sink = media.write_file(file, Some(&attributes))?;
            let written = video_type(media, &MFVideoFormat_H264, (shot.width, shot.height))?;
            written.SetUINT32(&MF_MT_AVG_BITRATE, bits)?;
            let stream = sink.AddStream(&written)?;
            sink.SetInputMediaType(stream, &video_type(media, &MFVideoFormat_NV12, (shot.width, shot.height))?, None)?;
            sink.BeginWriting()?;
            Ok(Self { sink, stream, size: (shot.width, shot.height), first: None, last: 0 })
        }
    }

    fn add(&mut self, media: &Media, shot: &Shot) -> Result<()> {
        let first = *self.first.get_or_insert(shot.at);
        let at = shot.at - first;
        // A camera whose clock stands still, or that has changed its mind about the size.
        if self.last > 0 && at <= self.last || (shot.width, shot.height) != self.size {
            return Ok(());
        }
        self.last = at;
        let buffer = media.buffer(shot.pixels.len() as u32)?;
        unsafe {
            buffer.SetCurrentLength(shot.pixels.len() as u32)?;
            mf::with_bytes(&buffer, |there| there.copy_from_slice(&shot.pixels))?;
            let sample = media.sample(&buffer)?;
            sample.SetSampleTime(at)?;
            sample.SetSampleDuration(333_333)?;
            self.sink.WriteSample(self.stream, &sample)
        }
    }

    fn length(&self) -> f64 {
        self.last as f64 / 1e7
    }

    fn finish(self) -> Result<()> {
        unsafe { self.sink.Finalize() }
    }
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

fn video_type(media: &Media, format: &GUID, (width, height): (u32, u32)) -> Result<IMFMediaType> {
    let kind = media.media_type()?;
    unsafe {
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, format)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair(30, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    }
    Ok(kind)
}

/// The cameras Windows knows.
#[cfg(not(test))]
pub(crate) struct Connected;

fn devices(media: &Media) -> Result<Vec<(String, IMFActivate)>> {
    let attributes = media.attributes()?;
    unsafe { attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID) }?;
    let name = |device: &IMFActivate| -> Result<String> {
        let (mut text, mut length) = (PWSTR::null(), 0);
        unsafe {
            device.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut text, &mut length)?;
            let name = String::from_utf16_lossy(text.as_wide());
            CoTaskMemFree(Some(text.0.cast()));
            Ok(name)
        }
    };
    Ok(media.devices(&attributes)?.into_iter().filter_map(|device| Some((name(&device).ok()?, device))).collect())
}

#[cfg(not(test))]
impl Webcams for Connected {
    fn open(&self, home: &Home, name: &str) -> std::result::Result<Box<dyn Webcam>, String> {
        let failed = |error: Error| {
            home.log(format!("Camera did not open: 0x{:08X}", error.code().0));
            explain(&error).to_owned()
        };
        let media = Media::start().map_err(failed)?;
        let mut all = devices(&media).map_err(failed)?;
        let index =
            if name.is_empty() { 0 } else { all.iter().position(|(known, _)| known.eq_ignore_ascii_case(name)).unwrap_or(usize::MAX) };
        if index >= all.len() {
            return Err(if all.is_empty() { "There's no camera on this PC.".into() } else { format!("{name} isn't connected.") });
        }
        let (name, device) = all.swap_remove(index);
        Ok(Box::new(Lens::open(media, name, &device).map_err(failed)?))
    }
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// A real camera that's on.
#[cfg_attr(test, allow(dead_code))]
struct Lens {
    reader: IMFSourceReader,
    device: IMFActivate,
    name: String,
    size: (u32, u32),
    stride: usize,
    _media: Media,
}

#[cfg_attr(test, allow(dead_code))]
impl Lens {
    fn open(media: Media, name: String, device: &IMFActivate) -> Result<Self> {
        let attributes = media.attributes()?;
        unsafe {
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let source: IMFMediaSource = device.ActivateObject()?;
            let reader = media.read_source(&source, Some(&attributes))?;
            let mut lens = Self { reader, device: device.clone(), name, size: (0, 0), stride: 0, _media: media };
            let native = lens.best()?;
            lens.reader.SetCurrentMediaType(STREAM, None, &native)?;
            let wanted = lens._media.media_type()?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            wanted.SetUINT64(&MF_MT_FRAME_SIZE, native.GetUINT64(&MF_MT_FRAME_SIZE)?)?;
            lens.reader.SetCurrentMediaType(STREAM, None, &wanted)?;
            lens.measure()?;
            Ok(lens)
        }
    }

    fn measure(&mut self) -> Result<()> {
        let now = unsafe { self.reader.GetCurrentMediaType(STREAM) }?;
        let size = unsafe { now.GetUINT64(&MF_MT_FRAME_SIZE) }?;
        self.size = ((size >> 32) as u32, size as u32);
        let stride = unsafe { now.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.map_or(0, |stride| stride as i32);
        self.stride = usize::try_from(stride).unwrap_or(0).max(self.size.0 as usize);
        Ok(())
    }

    /// The camera's own format closest to a 720p video at a decent speed.
    fn best(&self) -> Result<IMFMediaType> {
        let mut best: Option<(u64, IMFMediaType)> = None;
        for index in 0.. {
            let Ok(kind) = (unsafe { self.reader.GetNativeMediaType(STREAM, index) }) else { break };
            let (Ok(size), rate) =
                (unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }, unsafe { kind.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0))
            else {
                continue;
            };
            let worse = distance((size >> 32) as u32, size as u32, (rate >> 32) as f64 / f64::from((rate as u32).max(1)));
            if best.as_ref().is_none_or(|(least, _)| worse < *least) {
                best = Some((worse, kind));
            }
        }
        best.map(|(_, kind)| kind).ok_or_else(|| E_UNEXPECTED.into())
    }
}

/// How far a camera's format is from what's wanted. The size counts, but not at a few pictures a second.
fn distance(width: u32, height: u32, rate: f64) -> u64 {
    let size = (u64::from(width) * u64::from(height)).abs_diff(1280 * 720);
    let slow = if rate < 14.0 { 1 << 40 } else { 0 };
    let odd = if width % 2 != 0 || height % 2 != 0 { 1 << 41 } else { 0 };
    size * 64 + (rate - 30.0).abs() as u64 + slow + odd
}

impl Webcam for Lens {
    fn name(&self) -> &str {
        &self.name
    }

    fn next(&mut self) -> std::result::Result<Shot, String> {
        let give_up = Instant::now() + Duration::from_secs(10);
        let read = || -> Result<Option<Shot>> {
            let (mut flags, mut at, mut sample) = (0, 0, None);
            unsafe { self.reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut at), Some(&mut sample)) }?;
            if flags as i32 & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) != 0 {
                return Err(E_UNEXPECTED.into());
            }
            let Some(sample) = sample else { return Ok(None) }; // it isn't ready yet
            let (width, height, stride) = (self.size.0, self.size.1, self.stride);
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }?;
            let pixels = mf::with_bytes(&buffer, |bytes| packed(bytes, width as usize, height as usize, stride))?;
            Ok(pixels.map(|pixels| Shot { width, height, pixels, at }))
        };
        loop {
            match read() {
                Ok(Some(shot)) => return Ok(shot),
                Ok(None) if Instant::now() < give_up => {}
                Ok(None) => return Err("The camera didn't answer.".into()),
                Err(error) => return Err(explain(&error).into()),
            }
        }
    }
}

impl Drop for Lens {
    fn drop(&mut self) {
        // The light goes out now, not whenever the last of it is let go.
        let _ = unsafe { self.device.ShutdownObject() };
    }
}

/// The rows without the gaps between them. `None` if there isn't enough.
fn packed(bytes: &[u8], width: usize, height: usize, stride: usize) -> Option<Vec<u8>> {
    let rows = height * 3 / 2;
    // What it says about gaps, or what follows from how much there is.
    let stride = [stride, width].into_iter().find(|stride| bytes.len() >= stride * rows)?;
    Some(bytes.chunks_exact(stride).take(rows).flat_map(|row| &row[..width]).copied().collect())
}

#[cfg(test)]
pub(crate) mod pretend {
    use super::*;

    /// A camera that sees one color, or nothing.
    pub(crate) struct Pretend {
        pub(crate) names: &'static [&'static str],
        pub(crate) problem: Option<&'static str>,
    }

    struct Lamp {
        name: &'static str,
        start: Instant,
        problem: Option<&'static str>,
    }

    impl Webcams for Pretend {
        fn open(&self, _: &Home, name: &str) -> std::result::Result<Box<dyn Webcam>, String> {
            let found = self.names.iter().find(|known| name.is_empty() || known.eq_ignore_ascii_case(name));
            let name = found
                .ok_or_else(|| if name.is_empty() { "There's no camera on this PC.".into() } else { format!("{name} isn't connected.") })?;
            Ok(Box::new(Lamp { name, start: Instant::now(), problem: self.problem }))
        }
    }

    impl Webcam for Lamp {
        fn name(&self) -> &str {
            self.name
        }
        fn next(&mut self) -> std::result::Result<Shot, String> {
            std::thread::sleep(Duration::from_millis(33));
            if let Some(problem) = self.problem {
                return Err(problem.into());
            }
            let mut pixels = vec![82; 320 * 240]; // red
            pixels.extend([90, 240].repeat(320 * 240 / 4));
            Ok(Shot { width: 320, height: 240, pixels, at: self.start.elapsed().as_nanos() as i64 / 100 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pretend::Pretend;
    use super::*;
    use crate::home::scratch::Scratch;

    fn config(home: &Home) -> VigilConfig {
        VigilConfig { capture_dir: Some(home.folder().join("kept").to_string_lossy().into_owned()), ..Default::default() }
    }

    #[test]
    fn an_alarm_is_filmed() {
        let _com = mf::Com::start();
        let home = Scratch::new();
        let config = VigilConfig { camera_device: "Gone".into(), ..config(&home) };
        let camera = Camera::start(&home, &config, Arc::new(Pretend { names: &["Lamp"], problem: None })).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while camera.files().iter().filter(|file| file.extension().unwrap() == "jpg").count() < 2 {
            assert!(Instant::now() < until, "{}", home.log_text());
            std::thread::sleep(Duration::from_millis(20));
        }
        let photo = camera.latest_photo().unwrap();
        let seen = &picture::load(&photo, (320, 240)).unwrap()[0].pixels;
        let [blue, green, red, _] = seen.data.as_chunks::<4>().0[seen.data.len() / 8];
        assert!(red > 200 && green < 60 && blue < 60, "{red} {green} {blue}");

        let video = camera.stop(Duration::from_secs(20));
        let log = home.log_text();
        assert!(log.contains("Camera: 'Gone': Gone isn't connected."), "{log}"); // so any other
        if log.contains("Camera: video: ") {
            return; // no H.264 on this Windows
        }
        let video = video.unwrap();
        assert!(log.contains("Camera: recording 'Lamp' to ") && log.contains(" KB."), "{log}");
        assert_eq!(camera.stop(Duration::ZERO), Some(video.clone())); // again is fine
        let media = Media::start().unwrap();
        let length = mf::length(&media.read_file(&video, None).unwrap()).unwrap();
        assert!(length > 2.0, "{length}");
        assert!(camera.files().contains(&video));
    }

    #[test]
    fn no_camera_is_no_reason_to_stop() {
        let home = Scratch::new();
        for (webcams, said) in [
            (Pretend { names: &[], problem: None }, "Camera: There's no camera on this PC."),
            (Pretend { names: &["Lamp"], problem: Some("The camera didn't answer.") }, "Camera: The camera didn't answer."),
        ] {
            let camera = Camera::start(&home, &config(&home), Arc::new(webcams)).unwrap();
            let until = Instant::now() + Duration::from_secs(10);
            while !home.log_text().contains(said) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(camera.stop(Duration::from_secs(10)), None);
            assert!(home.log_text().contains(said) && camera.latest_photo().is_none());
        }
        let file = home.folder().join("file");
        fs::write(&file, "x").unwrap();
        let nowhere = VigilConfig { capture_dir: Some(file.join("in a file").to_string_lossy().into_owned()), ..Default::default() };
        assert!(Camera::start(&home, &nowhere, Arc::new(Pretend { names: &["Lamp"], problem: None })).is_none());
    }

    #[test]
    fn a_test_photo() {
        let home = Scratch::new();
        let mut config = config(&home);
        let take =
            |config: &VigilConfig, problem| photo_from(&home, config, Arc::new(Pretend { names: &["Lamp"], problem }), Duration::ZERO);
        assert_eq!(take(&config, None).unwrap(), recordings::test_photo(&home));
        assert_eq!(take(&config, Some("The camera couldn't be started.")).unwrap_err(), "The camera couldn't be started.");
        assert!(!recordings::test_photo(&home).exists()); // not the one from before
        config.camera_device = "Other".into();
        assert_eq!(take(&config, None).unwrap_err(), "Other isn't connected.");
    }

    #[test]
    fn the_format_closest_to_720p() {
        let best = |formats: &[(u32, u32, f64)]| *formats.iter().min_by_key(|(w, h, rate)| distance(*w, *h, *rate)).unwrap();
        assert_eq!(best(&[(640, 480, 30.0), (1920, 1080, 30.0), (1280, 720, 30.0), (1280, 720, 60.0)]), (1280, 720, 30.0));
        assert_eq!(best(&[(1280, 720, 10.0), (640, 480, 30.0)]), (640, 480, 30.0)); // rather small than a slide show
        assert_eq!(packed(&[1, 2, 0, 3, 4, 0, 5, 6, 0], 2, 2, 3), Some(vec![1, 2, 3, 4, 5, 6]));
        assert_eq!(packed(&[1, 2, 3, 4, 5, 6], 2, 2, 9), Some(vec![1, 2, 3, 4, 5, 6]));
        assert_eq!(packed(&[1], 2, 2, 2), None);
        assert_eq!(explain(&E_ACCESSDENIED.into()).split('.').next(), Some("Windows isn't letting apps use the camera"));
    }
}
