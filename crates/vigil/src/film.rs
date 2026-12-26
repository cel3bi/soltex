//! The owner's pictures and videos on the screen. One that won't open is nothing at all; it never gets in the way.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Media::MediaFoundation::{
    IMFSourceReader, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MFMediaType_Video, MFVideoFormat_RGB32,
};
use windows::core::Result;

use crate::files;
use crate::home::Home;
use crate::mf::{self, Com, Media};
use crate::paint::{Paint, Rect};
use crate::picture::{self, Pixels};

/// Told when there's something new to draw. From any thread.
pub(crate) type Changed = Arc<dyn Fn() + Send + Sync>;

/// A picture, or a video that plays over and over without sound, read on a thread of its own until the last of these goes.
#[derive(Clone)]
pub(crate) struct Picture(Arc<Player>);

struct Player(Arc<Showing>);

/// What a device was last given to draw of a picture.
pub(crate) struct Uploaded {
    of: Weak<Player>,
    device: u64,
    version: u64,
    bitmap: ID2D1Bitmap,
}

struct Showing {
    now: Mutex<(u64, Option<Arc<Pixels>>)>,
    turn: Mutex<Turn>,
    turned: Condvar,
    failed: AtomicBool,
    changed: Changed,
}

#[derive(Default)]
struct Turn {
    over: bool,
    resting: bool,
}

impl Showing {
    fn show(&self, pixels: Pixels) {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        *now = (now.0 + 1, Some(Arc::new(pixels)));
        drop(now);
        (self.changed)();
    }

    /// Waits until then, and for as long as nobody is looking once there's something to see. False if it's over.
    fn wait_until(&self, at: Instant) -> bool {
        let started = self.now.lock().unwrap_or_else(PoisonError::into_inner).1.is_some();
        let mut turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let left = at.saturating_duration_since(Instant::now());
            turn = match &*turn {
                Turn { over: true, .. } => return false,
                Turn { resting: true, .. } if started => self.turned.wait(turn).unwrap_or_else(PoisonError::into_inner),
                _ if left.is_zero() => return true,
                _ => self.turned.wait_timeout(turn, left).unwrap_or_else(PoisonError::into_inner).0,
            };
        }
    }

    fn turn(&self, change: impl FnOnce(&mut Turn)) {
        change(&mut self.turn.lock().unwrap_or_else(PoisonError::into_inner));
        self.turned.notify_all();
    }
}

/// Big enough for any monitor worth its price, and no video needs more.
const MOST: (u32, u32) = (2560, 1440);
const MOST_VIDEO: (u32, u32) = (1920, 1080);

impl Picture {
    /// Starts reading it. `what` it's for goes in the log if it won't open.
    pub(crate) fn open(home: &Home, file: PathBuf, what: &'static str, changed: Changed) -> Self {
        let showing = Self::nothing(changed);
        let (theirs, home) = (showing.clone(), home.clone());
        let started = std::thread::Builder::new().name("Vigil picture".into()).spawn(move || {
            let _com = Com::start();
            let shown = if files::is_video(&file) { play(&file, &theirs) } else { show(&file, &theirs) };
            if let Err(error) = shown {
                home.log(format!("The {what} won't open: {}", error.message().trim()));
                theirs.failed.store(true, Relaxed);
                (theirs.changed)();
            }
        });
        if started.is_err() {
            showing.failed.store(true, Relaxed);
        }
        Self(Arc::new(Player(showing)))
    }

    /// Only the first of it, read now. COM has to be up on this thread.
    pub(crate) fn still(file: &Path) -> Self {
        let showing = Self::nothing(Arc::new(|| {}));
        let first = if files::is_video(file) {
            Video::open(file).and_then(|mut video| Ok(video.next()?.map(|(pixels, _)| pixels)))
        } else {
            picture::load(file, MOST).map(|mut frames| (!frames.is_empty()).then(|| frames.swap_remove(0).pixels))
        };
        match first {
            Ok(Some(pixels)) => showing.show(pixels),
            _ => showing.failed.store(true, Relaxed),
        }
        Self(Arc::new(Player(showing)))
    }

    fn nothing(changed: Changed) -> Arc<Showing> {
        Arc::new(Showing { now: Mutex::default(), turn: Mutex::default(), turned: Condvar::new(), failed: AtomicBool::new(false), changed })
    }

    /// It won't open, or won't play.
    pub(crate) fn failed(&self) -> bool {
        self.0.0.failed.load(Relaxed)
    }

    /// Stops where it is while nobody can see it, and carries on from there.
    pub(crate) fn rest(&self, resting: bool) {
        self.0.0.turn(|turn| turn.resting = resting);
    }

    /// Draws what there is of it, over all of this. False if there's nothing yet.
    pub(crate) fn draw(&self, paint: &Paint<'_>, rect: Rect) -> bool {
        let (version, pixels) = self.0.0.now.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some(pixels) = pixels else { return false };
        let mut uploaded = paint.fonts.pictures.borrow_mut();
        let mine = |there: &Uploaded| std::ptr::eq(there.of.as_ptr(), Arc::as_ptr(&self.0));
        if !uploaded.iter().any(|there| mine(there) && there.device == paint.device && there.version == version) {
            uploaded.retain(|there| !mine(there) && there.device == paint.device && there.of.strong_count() > 0);
            let Ok(bitmap) = paint.upload(&pixels) else { return false };
            uploaded.push(Uploaded { of: Arc::downgrade(&self.0), device: paint.device, version, bitmap });
        }
        if let Some(there) = uploaded.iter().find(|there| mine(there)) {
            paint.cover(&there.bitmap, rect);
        }
        true
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.0.turn(|turn| turn.over = true);
    }
}

fn show(file: &Path, showing: &Showing) -> Result<()> {
    let mut frames = picture::load(file, MOST)?;
    if frames.len() == 1 {
        showing.show(frames.remove(0).pixels);
        return Ok(());
    }
    let mut at = Instant::now();
    loop {
        for frame in &frames {
            showing.show(frame.pixels.clone());
            at = (at + Duration::from_secs_f64(frame.lasts)).max(Instant::now());
            if !showing.wait_until(at) {
                return Ok(());
            }
        }
    }
}

fn play(file: &Path, showing: &Showing) -> Result<()> {
    let mut video = Video::open(file)?;
    loop {
        let mut start = Instant::now();
        let mut frames = 0;
        while let Some((pixels, at)) = video.next()? {
            if !showing.wait_until(start + at) {
                return Ok(());
            }
            // After a rest, or on a PC that can't keep up, it goes on from here rather than race after the time it lost.
            let late = (start + at).elapsed();
            if late > Duration::from_millis(500) {
                start += late;
            }
            showing.show(pixels);
            frames += 1;
        }
        if frames == 0 {
            return Err(E_UNEXPECTED.into());
        }
        // One with a single picture in it would come round as fast as it can be read.
        if !showing.wait_until(start + Duration::from_millis(100)) {
            return Ok(());
        }
        mf::rewind(&video.reader)?;
    }
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

struct Video {
    reader: IMFSourceReader,
    size: (u32, u32),
    /// Bytes from one row to the next. Below zero: the last row comes first.
    stride: i32,
    _media: Media,
}

impl Video {
    fn open(file: &Path) -> Result<Self> {
        let media = Media::start()?;
        let attributes = media.attributes()?;
        unsafe {
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let reader = media.read_file(file, Some(&attributes))?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(STREAM, true)?;
            let native = reader.GetNativeMediaType(STREAM, 0)?.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let size = no_bigger(((native >> 32) as u32, native as u32), MOST_VIDEO);
            let wanted = media.media_type()?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            wanted.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(size.0) << 32 | u64::from(size.1))?;
            reader.SetCurrentMediaType(STREAM, None, &wanted)?;
            let now = reader.GetCurrentMediaType(STREAM)?;
            let size = now.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let stride = now.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(0, |stride| stride as i32);
            Ok(Self { reader, size: ((size >> 32) as u32, size as u32), stride, _media: media })
        }
    }

    /// The next picture, and when it's shown. `None` at the end.
    fn next(&mut self) -> Result<Option<(Pixels, Duration)>> {
        loop {
            let (mut flags, mut at, mut sample) = (0, 0, None);
            unsafe { self.reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut at), Some(&mut sample)) }?;
            if flags as i32 & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) != 0 {
                return Ok(None);
            }
            let Some(sample) = sample else { continue };
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }?;
            let (width, height) = self.size;
            let pixels = mf::with_bytes(&buffer, |bytes| upright(bytes, width, height, self.stride))?;
            if let Some(data) = pixels {
                return Ok(Some((Pixels { width, height, data }, Duration::from_nanos(at.max(0) as u64 * 100))));
            }
        }
    }
}

/// The same shape, inside this, with sides that can be halved.
fn no_bigger((width, height): (u32, u32), (across, down): (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(across) / f64::from(width.max(1))).min(f64::from(down) / f64::from(height.max(1))).min(1.0);
    let side = |size: u32| ((f64::from(size) * scale) as u32 & !1).max(2);
    (side(width), side(height))
}

/// Rows from the top, without gaps, and nothing see-through. `None` if there isn't enough.
fn upright(bytes: &[u8], width: u32, height: u32, stride: i32) -> Option<Vec<u8>> {
    let (row, rows) = (width as usize * 4, height as usize);
    let step = [stride.unsigned_abs() as usize, row].into_iter().find(|step| *step >= row && bytes.len() >= step * (rows - 1) + row)?;
    let mut data = Vec::with_capacity(row * rows);
    for index in 0..rows {
        let from = if stride < 0 { rows - 1 - index } else { index };
        data.extend_from_slice(&bytes[from * step..][..row]);
    }
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;

    #[test]
    fn rows_the_right_way_up() {
        let two = [1, 1, 1, 0, 2, 2, 2, 0];
        assert_eq!(upright(&two, 1, 2, 4).unwrap(), [1, 1, 1, 255, 2, 2, 2, 255]);
        assert_eq!(upright(&two, 1, 2, -4).unwrap(), [2, 2, 2, 255, 1, 1, 1, 255]);
        assert_eq!(upright(&two, 1, 2, 0).unwrap().len(), 8);
        assert_eq!(upright(&two, 2, 2, 8), None);
        assert_eq!(no_bigger((3840, 2160), MOST_VIDEO), (1920, 1080));
        assert_eq!(no_bigger((641, 481), MOST_VIDEO), (640, 480));
    }

    #[test]
    fn one_that_wont_open_is_nothing() {
        let home = Scratch::new();
        for name in ["a.png", "a.mp4", "a.gif"] {
            let file = home.folder().join(name);
            std::fs::write(&file, "not a picture").unwrap();
            let picture = Picture::open(&home, file.clone(), "test picture", Arc::new(|| {}));
            let until = Instant::now() + Duration::from_secs(10);
            while !picture.failed() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            let _com = Com::start();
            assert!(Picture::still(&file).failed());
        }
        assert_eq!(home.log_text().matches("The test picture won't open: ").count(), 3);
    }
}
