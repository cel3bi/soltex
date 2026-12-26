//! Reading and writing pictures.

use std::path::Path;

use windows::Win32::Foundation::{E_INVALIDARG, GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICBitmapSource, IWICImagingFactory, IWICMetadataQueryReader,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

/// Blue, green, red, and how much of it there is, with the colors already multiplied by that. No gaps between the rows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pixels {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) data: Vec<u8>,
}

/// COM has to be up on this thread.
pub(crate) fn imaging() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Jpeg,
    #[cfg_attr(not(test), allow(dead_code))]
    Png,
}

/// Writes a picture: three bytes a pixel, blue first, for a JPEG, and four for a PNG.
pub(crate) fn save(file: &Path, kind: Kind, width: u32, height: u32, pixels: &[u8]) -> Result<()> {
    let (container, mut format, bytes) = match kind {
        Kind::Jpeg => (GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, 3),
        Kind::Png => (GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, 4),
    };
    if pixels.len() < (width * height * bytes) as usize {
        return Err(E_INVALIDARG.into());
    }
    let imaging = imaging()?;
    unsafe {
        let stream = imaging.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(file), GENERIC_WRITE.0)?;
        let encoder = imaging.CreateEncoder(&container, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or(E_INVALIDARG)?;
        frame.Initialize(None)?;
        frame.SetSize(width, height)?;
        frame.SetPixelFormat(&mut format)?;
        frame.WritePixels(height, width * bytes, pixels)?;
        frame.Commit()?;
        encoder.Commit()
    }
}

/// One picture of an animation, and how long it's shown, in seconds.
pub(crate) struct Frame {
    pub(crate) pixels: Pixels,
    pub(crate) lasts: f64,
}

/// A picture, or each one of an animated GIF, no bigger than it needs to be to fill this much.
pub(crate) fn load(file: &Path, fill: (u32, u32)) -> Result<Vec<Frame>> {
    // An animation this big has something else in mind than being looked at.
    const MOST_BYTES: usize = 256 << 20;
    let imaging = imaging()?;
    let decoder = unsafe { imaging.CreateDecoderFromFilename(&HSTRING::from(file), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand) }?;
    let count = unsafe { decoder.GetFrameCount() }?;
    if count <= 1 {
        let frame = unsafe { decoder.GetFrame(0) }?;
        return Ok(vec![Frame { pixels: read(&imaging, &frame.cast()?, Some(fill))?, lasts: 0.0 }]);
    }
    let mut canvas = Canvas::new(&decoder)?;
    let mut frames: Vec<Frame> = Vec::new();
    for index in 0..count {
        let frame = unsafe { decoder.GetFrame(index) }?;
        let part = read(&imaging, &frame.cast()?, None)?;
        let about = unsafe { frame.GetMetadataQueryReader() }.ok();
        let number = |name: PCWSTR| about.as_ref().and_then(|about| number(about, name)).unwrap_or(0);
        let place = (number(w!("/imgdesc/Left")), number(w!("/imgdesc/Top")));
        let delay = number(w!("/grctlext/Delay"));
        let pixels = canvas.show(&part, place, number(w!("/grctlext/Disposal")));
        // Whoever made one that asks for less than two hundredths didn't mean it: every browser takes that for a tenth.
        frames.push(Frame { pixels, lasts: if delay < 2 { 0.1 } else { f64::from(delay) / 100.0 } });
        if frames.len() * canvas.whole.data.len() > MOST_BYTES {
            break;
        }
    }
    Ok(frames)
}

/// The pixels, smaller if this is more than what's to be filled.
fn read(imaging: &IWICImagingFactory, source: &IWICBitmapSource, fill: Option<(u32, u32)>) -> Result<Pixels> {
    unsafe {
        let (mut width, mut height) = (0, 0);
        source.GetSize(&mut width, &mut height)?;
        let mut source = source.clone();
        if let Some((across, down)) = fill {
            let scale = (f64::from(across) / f64::from(width.max(1))).max(f64::from(down) / f64::from(height.max(1)));
            if scale < 1.0 {
                let smaller = |size: u32| ((f64::from(size) * scale).ceil() as u32).max(1);
                (width, height) = (smaller(width), smaller(height));
                let scaler = imaging.CreateBitmapScaler()?;
                scaler.Initialize(&source, width, height, WICBitmapInterpolationModeFant)?;
                source = scaler.cast()?;
            }
        }
        let converter = imaging.CreateFormatConverter()?;
        converter.Initialize(&source, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut data = vec![0; width as usize * height as usize * 4];
        converter.CopyPixels(std::ptr::null(), width * 4, &mut data)?;
        Ok(Pixels { width, height, data })
    }
}

fn number(about: &IWICMetadataQueryReader, name: PCWSTR) -> Option<u32> {
    let mut value = PROPVARIANT::default();
    unsafe { about.GetMetadataByName(name, &mut value) }.ok()?;
    let kind = unsafe { value.Anonymous.Anonymous.vt.0 };
    // Bytes and 16-bit numbers, both without a sign.
    match kind {
        17 => Some(u32::from(unsafe { value.Anonymous.Anonymous.Anonymous.bVal })),
        18 => Some(u32::from(unsafe { value.Anonymous.Anonymous.Anonymous.uiVal })),
        _ => None,
    }
}

/// What the pictures of a GIF are drawn onto: each changes only part of it.
struct Canvas {
    whole: Pixels,
}

impl Canvas {
    fn new(decoder: &IWICBitmapDecoder) -> Result<Self> {
        let about = unsafe { decoder.GetMetadataQueryReader() }?;
        let (width, height) = (number(&about, w!("/logscrdesc/Width")).unwrap_or(0), number(&about, w!("/logscrdesc/Height")).unwrap_or(0));
        if width == 0 || height == 0 {
            return Err(E_INVALIDARG.into());
        }
        Ok(Self { whole: Pixels { width, height, data: vec![0; width as usize * height as usize * 4] } })
    }

    /// Draws one, and gives what the whole looks like with it. Then clears up the way it says.
    fn show(&mut self, part: &Pixels, (left, top): (u32, u32), afterwards: u32) -> Pixels {
        const CLEAR: u32 = 2;
        const PUT_BACK: u32 = 3;
        let before = (afterwards == PUT_BACK).then(|| self.whole.data.clone());
        let across = part.width.min(self.whole.width.saturating_sub(left)) as usize * 4;
        let row = |whole: &Pixels, y: u32| ((top + y) * whole.width + left) as usize * 4;
        let rows = part.height.min(self.whole.height.saturating_sub(top));
        for y in 0..rows {
            let at = row(&self.whole, y);
            let from = &part.data[(y * part.width) as usize * 4..][..across];
            for (there, pixel) in self.whole.data[at..at + across].as_chunks_mut::<4>().0.iter_mut().zip(from.as_chunks::<4>().0) {
                if pixel[3] != 0 {
                    *there = *pixel;
                }
            }
        }
        let shown = self.whole.clone();
        if let Some(before) = before {
            self.whole.data = before;
        } else if afterwards == CLEAR {
            for y in 0..rows {
                let at = row(&self.whole, y);
                self.whole.data[at..at + across].fill(0);
            }
        }
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use crate::mf::Com;

    #[test]
    fn written_and_read_again() {
        let _com = Com::start();
        let home = Scratch::new();
        let file = home.folder().join("a.png");
        let pixels: Vec<u8> = (0..64 * 32).flat_map(|n| [n as u8, (n >> 3) as u8, 9, 255]).collect();
        save(&file, Kind::Png, 64, 32, &pixels).unwrap();
        let read = load(&file, (1000, 1000)).unwrap();
        assert_eq!((read.len(), read[0].pixels.width, &read[0].pixels.data), (1, 64, &pixels));
        // No bigger than it needs to be to fill what it's for.
        let small = load(&file, (16, 16)).unwrap();
        assert_eq!((small[0].pixels.width, small[0].pixels.height), (32, 16));
        assert!(load(&home.folder().join("gone.png"), (9, 9)).is_err());
        assert!(save(&file, Kind::Jpeg, 64, 32, &pixels[..10]).is_err());
    }

    #[test]
    fn each_part_of_an_animation_goes_on_the_whole() {
        let blue = [255, 0, 0, 255];
        let mut canvas = Canvas { whole: Pixels { width: 2, height: 1, data: vec![0; 8] } };
        let dot = Pixels { width: 1, height: 1, data: blue.to_vec() };
        assert_eq!(canvas.show(&dot, (1, 0), 1).data, [[0; 4], blue].concat());
        assert_eq!(canvas.show(&dot, (0, 0), 3).data, [blue, blue].concat()); // and then as it was
        assert_eq!(canvas.show(&dot, (0, 0), 2).data, [blue, blue].concat()); // and then nothing there
        assert_eq!(canvas.whole.data, [[0; 4], blue].concat());
        canvas.show(&dot, (5, 5), 2); // outside
    }
}
