//! Plays a video without sound, picture by picture, into the windows of the wallpaper.

use std::io;
use std::path::Path;
use std::time::Duration;

use soltex_win::wide;
use windows::Win32::Foundation::{E_FAIL, HMODULE, HWND, LPARAM, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
    ID3D11Device, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice,
    IDXGIFactory2, IDXGISwapChain1,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFDXGIDeviceManager, IMFMediaEngine, IMFMediaEngineClassFactory, IMFMediaEngineEx,
    IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MF_ACCESSMODE_READ, MF_FILEFLAGS_ALLOW_WRITE_SHARING, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_FORCEMUTE, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_MT_FRAME_RATE, MF_MT_MAJOR_TYPE,
    MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_VERSION, MFARGB, MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateFile, MFMediaType_Audio,
    MFSTARTUP_FULL, MFShutdown, MFStartup, MFVideoNormalizedRect,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToGUID, PropVariantToUInt64};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{BSTR, Error, IUnknown, Interface, PCWSTR, Result, implement};

/// Media Foundation for as long as it is kept.
pub(crate) struct Media;

impl Media {
    /// `None` on editions of Windows without it.
    pub fn new() -> Option<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
                CoUninitialize();
                return None;
            }
        }
        Some(Self)
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// Passes on what the engine says, from its threads to the window's.
#[implement(IMFMediaEngineNotify)]
struct Notify {
    window: isize,
    message: u32,
    session: isize,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        let window = HWND(self.window as *mut _);
        let _ = unsafe { PostMessageW(Some(window), self.message, WPARAM(event as usize), LPARAM(self.session)) };
        Ok(())
    }
}

/// Why a video isn't playing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Missing,
    Unplayable,
}

pub(crate) struct Player {
    engine: IMFMediaEngineEx,
    device: ID3D11Device,
    _manager: IMFDXGIDeviceManager,
}

fn device(kind: D3D_DRIVER_TYPE, flags: D3D11_CREATE_DEVICE_FLAG) -> Result<ID3D11Device> {
    let mut device = None;
    unsafe { D3D11CreateDevice(None, kind, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None)? };
    device.ok_or_else(|| E_FAIL.into())
}

impl Player {
    /// Opens a video. What the engine says comes to `window` as `message`, with the event and `session`. Slow: waits for
    /// the disk and the graphics driver.
    pub fn open(video: &str, window: HWND, message: u32, session: isize) -> std::result::Result<Self, Refused> {
        match std::fs::metadata(Path::new(video)) {
            Ok(about) if about.is_file() => {}
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Err(Refused::Unplayable),
            _ => return Err(Refused::Missing),
        }
        Self::start(video, window, message, session).map_err(|_| Refused::Unplayable)
    }

    fn start(video: &str, window: HWND, message: u32, session: isize) -> Result<Self> {
        let both = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let device = device(D3D_DRIVER_TYPE_HARDWARE, both)
            .or_else(|_| device(D3D_DRIVER_TYPE_WARP, both))
            .or_else(|_| device(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
        unsafe {
            // The engine decodes on threads of its own.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or(Error::from(E_FAIL))?;
            manager.ResetDevice(&device, token)?;

            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 3)?;
            let attributes = attributes.ok_or(Error::from(E_FAIL))?;
            let notify: IMFMediaEngineNotify = Notify { window: window.0 as isize, message, session }.into();
            attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
            attributes.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine: IMFMediaEngine = factory.CreateInstance(MF_MEDIA_ENGINE_FORCEMUTE.0 as u32, &attributes)?;
            // Closes the engine should something below fail.
            let player = Self { engine: engine.cast()?, device, _manager: manager };
            player.engine.SetMuted(true)?;
            player.engine.SetLoop(true)?;
            let path = wide(video);
            // Others may still write to the file, or replace it.
            let file =
                MFCreateFile(MF_ACCESSMODE_READ, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_FILEFLAGS_ALLOW_WRITE_SHARING, PCWSTR(path.as_ptr()))?;
            // The name tells the engine what kind of file it is.
            player.engine.SetSourceFromByteStream(&file, &BSTR::from(video))?;
            Ok(player)
        }
    }

    /// Once the engine knows what is in the file: leaves the sound out, so that the app never shows up in the volume
    /// mixer. `false` for a file without a picture.
    pub fn prepare(&self) -> bool {
        unsafe {
            if !self.engine.HasVideo().as_bool() {
                return false;
            }
            let mut left_out = false;
            for stream in 0..self.engine.GetNumberOfStreams().unwrap_or(0) {
                let kind = self.attribute(stream, &MF_MT_MAJOR_TYPE).and_then(|value| PropVariantToGUID(&value));
                if kind.is_ok_and(|kind| kind == MFMediaType_Audio) {
                    left_out |= self.engine.SetStreamSelection(stream, false).is_ok();
                }
            }
            if left_out {
                let _ = self.engine.ApplyStreamSelections();
            }
        }
        true
    }

    unsafe fn attribute(&self, stream: u32, name: &windows::core::GUID) -> Result<PROPVARIANT> {
        unsafe { self.engine.GetStreamAttribute(stream, name) }
    }

    /// How long a picture stays.
    pub fn interval(&self) -> Duration {
        let rate = (0..unsafe { self.engine.GetNumberOfStreams() }.unwrap_or(0)).find_map(|stream| unsafe {
            PropVariantToUInt64(&self.attribute(stream, &MF_MT_FRAME_RATE).ok()?).ok().filter(|rate| *rate != 0)
        });
        interval(rate)
    }

    /// The picture's size in pixels and its shape, which differ for videos whose pixels aren't square.
    pub fn size(&self) -> Option<(u32, u32, f64)> {
        let (mut width, mut height, mut across, mut down) = (0, 0, 0, 0);
        unsafe {
            self.engine.GetNativeVideoSize(Some(&mut width), Some(&mut height)).ok()?;
            let shape = self.engine.GetVideoAspectRatio(Some(&mut across), Some(&mut down));
            if width == 0 || height == 0 {
                return None;
            }
            if shape.is_err() || across == 0 || down == 0 {
                (across, down) = (width, height);
            }
        }
        Some((width, height, f64::from(across) / f64::from(down)))
    }

    pub fn play(&self) {
        let _ = unsafe { self.engine.Play() };
    }

    pub fn pause(&self) {
        let _ = unsafe { self.engine.Pause() };
    }

    /// The time of the next picture when there is a new one, and where the video is now, both in seconds.
    pub fn tick(&self) -> Option<(f64, f64)> {
        let engine: &IMFMediaEngine = &self.engine;
        let mut time = 0_i64;
        unsafe {
            // Called by hand: success with nothing new is an answer of its own here.
            let answer = (Interface::vtable(engine).OnVideoStreamTick)(Interface::as_raw(engine), &mut time);
            (answer == S_OK).then(|| (time as f64 / 1e7, engine.GetCurrentTime()))
        }
    }

    /// Makes the surface of a window that shows the video, `view` being the part of it that is seen.
    pub fn canvas(&self, window: HWND, width: u32, height: u32, view: View) -> Result<Canvas> {
        unsafe {
            let factory: IDXGIFactory2 = self.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
            let about = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let chain = factory.CreateSwapChainForHwnd(&self.device, window, &about, None, None)?;
            Ok(Canvas { chain, view, width, height })
        }
    }

    /// Shows the current picture.
    pub fn draw(&self, canvas: &Canvas) -> Result<()> {
        let View { left, top, right, bottom } = canvas.view;
        let part = MFVideoNormalizedRect { left, top, right, bottom };
        let whole = RECT { left: 0, top: 0, right: canvas.width as i32, bottom: canvas.height as i32 };
        let black = MFARGB { rgbAlpha: 255, ..Default::default() };
        unsafe {
            let texture: ID3D11Texture2D = canvas.chain.GetBuffer(0)?;
            self.engine.TransferVideoFrame(&texture.cast::<IUnknown>()?, Some(&part), &whole, Some(&black))?;
            canvas.chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = unsafe { self.engine.Shutdown() };
    }
}

pub(crate) struct Canvas {
    chain: IDXGISwapChain1,
    view: View,
    width: u32,
    height: u32,
}

/// A part of the picture, in shares of its width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// The largest middle part of a picture with this shape (width by height) that fills a display.
pub(crate) fn view(shape: f64, (width, height): (i32, i32)) -> View {
    let wanted = f64::from(width.max(1)) / f64::from(height.max(1));
    let (across, down) = if wanted < shape { (wanted / shape, 1.0) } else { (1.0, shape / wanted) };
    let edge = |share: f64| ((1.0 - share) / 2.0) as f32;
    View { left: edge(across), top: edge(down), right: 1.0 - edge(across), bottom: 1.0 - edge(down) }
}

/// The size of a display's surface: no larger than the display, nor than the video, which Windows then enlarges.
pub(crate) fn surface_size(video: (u32, u32), view: &View, (width, height): (i32, i32)) -> (u32, u32) {
    let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let seen = |size: u32, from: f32, to: f32| f64::from(size) * f64::from(to - from);
    let share = (seen(video.0, view.left, view.right) / width).max(seen(video.1, view.top, view.bottom) / height).clamp(0.01, 1.0);
    let size = |length: f64| (length * share).round().max(8.0) as u32;
    (size(width), size(height))
}

/// How long a picture stays, from a frame rate as Media Foundation keeps it: pictures in the upper half, for so many
/// seconds in the lower one.
fn interval(rate: Option<u64>) -> Duration {
    let rate = rate.map(|rate| ((rate >> 32) as f64, f64::from(rate as u32))).filter(|(frames, seconds)| *frames > 0.0 && *seconds > 0.0);
    let seconds = rate.map_or(1.0 / 30.0, |(frames, seconds)| seconds / frames);
    Duration::from_secs_f64(seconds.clamp(1.0 / 120.0, 0.5))
}

/// How long to wait for the next picture after one meant for `time` was shown at `now`.
pub(crate) fn wait(interval: Duration, time: f64, now: f64) -> Duration {
    // Just after it is due. Kept near a picture's length: the clocks of a file can be far apart, and the video starts
    // over at its end.
    let left = time + interval.as_secs_f64() - now + 0.001;
    let left = if left.is_finite() { left.max(0.0) } else { 0.0 };
    Duration::from_secs_f64(left.min(1.0)).clamp(interval / 2, interval * 3 / 2)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows::Win32::Media::MediaFoundation::{
        IMFSinkWriter, MF_MT_AVG_BITRATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_SUBTYPE, MFCreateMediaType, MFCreateMemoryBuffer,
        MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Video, MFVideoFormat_H264, MFVideoFormat_RGB32,
        MFVideoInterlace_Progressive,
    };

    /// Writes a second of a small silent video. `Err` where Windows has no encoder.
    pub(crate) fn make_video(path: &Path) -> Result<()> {
        const RATE: u64 = 20;
        const SIZE: (u32, u32) = (320, 180);
        unsafe {
            let writer: IMFSinkWriter = MFCreateSinkWriterFromURL(PCWSTR(wide(path).as_ptr()), None, None)?;
            let kind = |format, extra: bool| -> Result<_> {
                let kind = MFCreateMediaType()?;
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                kind.SetGUID(&MF_MT_SUBTYPE, &format)?;
                kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                kind.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(SIZE.0) << 32 | u64::from(SIZE.1))?;
                kind.SetUINT64(&MF_MT_FRAME_RATE, RATE << 32 | 1)?;
                if extra {
                    kind.SetUINT32(&MF_MT_AVG_BITRATE, 400_000)?;
                }
                Ok(kind)
            };
            let stream = writer.AddStream(&kind(MFVideoFormat_H264, true)?)?;
            writer.SetInputMediaType(stream, &kind(MFVideoFormat_RGB32, false)?, None)?;
            writer.BeginWriting()?;
            for frame in 0..RATE as i64 {
                let bytes = SIZE.0 * SIZE.1 * 4;
                let buffer = MFCreateMemoryBuffer(bytes)?;
                let mut data = std::ptr::null_mut();
                buffer.Lock(&mut data, None, None)?;
                std::slice::from_raw_parts_mut(data, bytes as usize).fill((frame * 12) as u8);
                buffer.Unlock()?;
                buffer.SetCurrentLength(bytes)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                let length = 10_000_000 / RATE as i64;
                sample.SetSampleTime(frame * length)?;
                sample.SetSampleDuration(length)?;
                writer.WriteSample(stream, &sample)?;
            }
            writer.Finalize()
        }
    }

    #[test]
    fn a_video_fills_every_display_without_being_stretched() {
        let wide = 16.0 / 9.0;
        assert_eq!(view(wide, (1920, 1080)), View { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 });
        // An upright display shows the middle.
        let upright = view(wide, (1080, 1920));
        assert!((upright.right - upright.left - 0.316_4).abs() < 0.001 && upright.top == 0.0 && upright.bottom == 1.0, "{upright:?}");
        assert!((upright.left + upright.right - 1.0).abs() < 1e-6);
        let ultra = view(wide, (3440, 1440));
        assert!(ultra.left == 0.0 && (ultra.bottom - ultra.top - 0.744).abs() < 0.001, "{ultra:?}");
    }

    #[test]
    fn surfaces_are_no_larger_than_they_need_to_be() {
        let all = view(16.0 / 9.0, (16, 9));
        assert_eq!(surface_size((1920, 1080), &all, (3840, 2160)), (1920, 1080), "a small video on a large display");
        assert_eq!(surface_size((3840, 2160), &all, (1920, 1080)), (1920, 1080));
        let upright = view(16.0 / 9.0, (1080, 1920));
        assert_eq!(surface_size((1920, 1080), &upright, (1080, 1920)), (608, 1080));
        assert_eq!(surface_size((2, 2), &all, (0, 0)), (8, 8));
    }

    #[test]
    fn pictures_come_at_the_pace_of_the_video() {
        assert_eq!(interval(Some(25 << 32 | 1)), Duration::from_millis(40));
        assert_eq!(interval(Some(30_000 << 32 | 1001)).as_micros(), 33_366);
        assert_eq!(interval(None).as_millis(), 33);
        assert_eq!(interval(Some(5 << 32)).as_millis(), 33, "no seconds");
        assert_eq!(interval(Some(1000 << 32 | 1)).as_millis(), 8, "no more than a display shows");
        let frame = Duration::from_millis(40);
        assert_eq!(wait(frame, 1.0, 1.01).as_millis(), 31);
        assert_eq!(wait(frame, 0.0, 9.0), frame / 2, "never as fast as it can");
        assert_eq!(wait(frame, 9.0, 0.0), frame * 3 / 2);
        assert_eq!(wait(frame, f64::NAN, 0.0), frame / 2);
    }

    #[test]
    fn what_cannot_be_played_is_told_apart() {
        let folder = crate::items::tests::Folder::new();
        let Some(_media) = Media::new() else { return eprintln!("skipped: no Media Foundation") };
        let open = |video: &str| Player::open(video, HWND::default(), 0, 0).err();
        assert_eq!(open(&folder.0.join("none.mp4").to_string_lossy()), Some(Refused::Missing));
        assert_eq!(open(&folder.text()), Some(Refused::Missing), "a folder");
        assert_eq!(open(""), Some(Refused::Missing));
    }
}
