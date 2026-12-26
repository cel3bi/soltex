//! Drawing the overlays: Direct2D on a bitmap in memory, in physical pixels.
//!
//! The overlays are drawn by the processor and in small pieces, so they work without a graphics driver and never hold
//! memory on the graphics card of a running game.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{Result, w};

use crate::screen::Surface;
use crate::zones::Area;

/// Soltex's coral, for when the app gives no other.
pub const DEFAULT_ACCENT: u32 = 0xF7_6F53;

/// The app's dark palette.
pub(crate) const RAISED: u32 = 0x26_2626;
pub(crate) const EDGE: u32 = 0x41_4141;
pub(crate) const BRIGHT: u32 = 0xFF_FFFF;
pub(crate) const MUTED: u32 = 0x9D_9D9D;

/// Corners, in pixels at 100%.
const RADIUS: f32 = 4.0;

/// The factories every overlay needs. Not for sharing between threads.
pub(crate) struct Painter {
    d2d: ID2D1Factory,
    text: IDWriteFactory,
}

/// A rectangle with fractions of pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Box2 {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Box2 {
    pub fn inset(self, by: f32) -> Self {
        Self { x: self.x + by, y: self.y + by, width: (self.width - 2.0 * by).max(0.0), height: (self.height - 2.0 * by).max(0.0) }
    }

    fn rect(self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.width, bottom: self.y + self.height }
    }

    /// The whole pixels it touches, and one more for soft edges.
    pub fn outside(self) -> Area {
        let (left, top) = (self.x.floor() as i32 - 1, self.y.floor() as i32 - 1);
        Area {
            x: left,
            y: top,
            width: (self.x + self.width).ceil() as i32 + 1 - left,
            height: (self.y + self.height).ceil() as i32 + 1 - top,
        }
    }
}

impl From<Area> for Box2 {
    fn from(area: Area) -> Self {
        Self { x: area.x as f32, y: area.y as f32, width: area.width as f32, height: area.height as f32 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Weight {
    Normal,
    Strong,
}

impl Painter {
    pub fn new() -> Result<Self> {
        unsafe {
            Ok(Self {
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                text: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
            })
        }
    }

    fn format(&self, size: f32, weight: Weight, scale: f32) -> Result<IDWriteTextFormat> {
        let weight = if weight == Weight::Strong { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        unsafe {
            let format = self.text.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size * scale,
                w!(""),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            Ok(format)
        }
    }

    /// How wide one line of text is, in pixels.
    pub fn measure(&self, text: &str, size: f32, weight: Weight, scale: f32) -> Result<f32> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { self.text.CreateTextLayout(&units, &self.format(size, weight, scale)?, 10_000.0, 1_000.0)?.GetMetrics(&mut metrics)? };
        Ok(metrics.widthIncludingTrailingWhitespace.ceil())
    }

    /// Draws on `surface` inside `clip`, over what is there. `scale` is the monitor's.
    pub fn draw(&self, surface: &Surface, clip: Area, scale: f32, content: impl FnOnce(&Pen) -> Result<()>) -> Result<()> {
        let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: format,
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // Only the changed piece is bound, so a small change costs little on a large screen.
        let left = clip.x.clamp(0, surface.width);
        let top = clip.y.clamp(0, surface.height);
        let bound = RECT {
            left,
            top,
            right: (clip.x + clip.width).clamp(left, surface.width),
            bottom: (clip.y + clip.height).clamp(top, surface.height),
        };
        if bound.right == left || bound.bottom == top {
            return Ok(());
        }
        unsafe {
            let target = self.d2d.CreateDCRenderTarget(&properties)?;
            target.BindDC(surface.dc(), &bound)?;
            target.BeginDraw();
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let pen = Pen { target: &target, painter: self, origin: (left as f32, top as f32), scale };
            let drawn = content(&pen);
            target.EndDraw(None, None)?;
            drawn
        }
    }
}

/// Pixels on a monitor of this scale for a size at 100%, whole so that lines stay sharp.
pub(crate) fn px(size: f32, scale: f32) -> f32 {
    (size * scale).round().max(1.0)
}

/// Draws in the pixels of the whole surface. Sizes that scale with the monitor go through [`Pen::px`].
pub(crate) struct Pen<'a> {
    target: &'a ID2D1DCRenderTarget,
    painter: &'a Painter,
    origin: (f32, f32),
    pub scale: f32,
}

impl Pen<'_> {
    pub fn px(&self, size: f32) -> f32 {
        px(size, self.scale)
    }

    fn brush(&self, color: u32, alpha: f32) -> Result<ID2D1SolidColorBrush> {
        let part = |shift: u32| (color >> shift & 0xFF) as f32 / 255.0;
        unsafe { self.target.CreateSolidColorBrush(&D2D1_COLOR_F { r: part(16), g: part(8), b: part(0), a: alpha }, None) }
    }

    fn placed(&self, area: Box2) -> Box2 {
        Box2 { x: area.x - self.origin.0, y: area.y - self.origin.1, ..area }
    }

    fn rounded(&self, area: Box2) -> D2D1_ROUNDED_RECT {
        let radius = self.px(RADIUS);
        D2D1_ROUNDED_RECT { rect: self.placed(area).rect(), radiusX: radius, radiusY: radius }
    }

    /// Fills whole pixels.
    pub fn fill(&self, area: Box2, color: u32, alpha: f32) -> Result<()> {
        unsafe {
            let brush = self.brush(color, alpha)?;
            self.target.PushAxisAlignedClip(&self.placed(area).rect(), D2D1_ANTIALIAS_MODE_ALIASED);
            self.target.FillRectangle(&self.placed(area).rect(), &brush);
            self.target.PopAxisAlignedClip();
        }
        Ok(())
    }

    pub fn fill_round(&self, area: Box2, color: u32, alpha: f32) -> Result<()> {
        unsafe { self.target.FillRoundedRectangle(&self.rounded(area), &self.brush(color, alpha)?) };
        Ok(())
    }

    /// A border inside `area`.
    pub fn border(&self, area: Box2, color: u32, alpha: f32, width: f32, round: bool) -> Result<()> {
        let line = area.inset(width / 2.0);
        unsafe {
            let brush = self.brush(color, alpha)?;
            if round {
                self.target.DrawRoundedRectangle(&self.rounded(line), &brush, width, None);
            } else {
                self.target.DrawRectangle(&self.placed(line).rect(), &brush, width, None);
            }
        }
        Ok(())
    }

    /// One line of text, at the left of `area` and centered from top to bottom. `size` is at 100%.
    pub fn text(&self, area: Box2, text: &str, size: f32, weight: Weight, color: u32) -> Result<()> {
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.target.DrawText(
                &units,
                &self.painter.format(size, weight, self.scale)?,
                &self.placed(area).rect(),
                &self.brush(color, 1.0)?,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    /// The flat panel overlays put their words on.
    pub fn panel(&self, area: Box2) -> Result<()> {
        self.fill_round(area, RAISED, 1.0)?;
        self.border(area, EDGE, 1.0, self.px(1.0), true)
    }
}

/// Saves what a test drew, for a person to look at.
#[cfg(test)]
pub(crate) fn save_png(name: &str, surface: &Surface) {
    let Some(folder) = std::env::var_os("SOLTEX_SHOTS") else { return };
    let path = std::path::Path::new(&folder).join(format!("{name}.png"));
    let mut encoder =
        png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path).unwrap()), surface.width as u32, surface.height as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = surface.pixels().iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    encoder.write_header().unwrap().write_image_data(&bytes).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_keeps_what_is_around_and_below() {
        let painter = Painter::new().unwrap();
        let mut surface = Surface::new(40, 20).unwrap();
        surface.pixels_mut().fill(0xFF00_00FF);
        let clip = Area { x: 10, y: 5, width: 20, height: 10 };
        painter.draw(&surface, clip, 1.0, |pen| pen.fill(Box2 { x: 15.0, y: 0.0, width: 100.0, height: 100.0 }, 0xFF_0000, 1.0)).unwrap();
        let at = |x: usize, y: usize| surface.pixels()[y * 40 + x] & 0xFF_FFFF;
        assert_eq!((at(12, 8), at(16, 8), at(29, 14)), (0x0000FF, 0xFF_0000, 0xFF_0000), "what was there stays under a drawing");
        assert_eq!((at(16, 4), at(30, 8), at(16, 15)), (0xFF, 0xFF, 0xFF), "nothing is drawn outside the piece");
    }

    #[test]
    fn text_is_measured_and_drawn() {
        let painter = Painter::new().unwrap();
        let surface = Surface::new(300, 60).unwrap();
        let clip = Area { x: 0, y: 0, width: 300, height: 60 };
        let measure = |text| painter.measure(text, 13.0, Weight::Normal, 2.0).unwrap();
        assert!(measure("Esc") > 20.0 && measure("Esc cancels") > measure("Esc"));
        painter
            .draw(&surface, clip, 2.0, |pen| {
                assert_eq!((pen.px(1.0), pen.px(0.1)), (2.0, 1.0));
                pen.text(clip.into(), "Esc", 13.0, Weight::Strong, BRIGHT)
            })
            .unwrap();
        let lit = surface.pixels().iter().filter(|pixel| **pixel & 0xFF > 0x80).count();
        assert!((50..3000).contains(&lit), "{lit}");
        painter.draw(&surface, Area { x: 400, y: 0, width: 9, height: 9 }, 1.0, |_| unreachable!()).unwrap();
    }
}
