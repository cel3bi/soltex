//! Drawing: shapes, pictures and words, onto anything Direct2D can draw on.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_LAYER_PARAMETERS, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_DEFAULT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, ID2D1Bitmap,
    ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_LIGHT, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::film::Uploaded;
use crate::picture::Pixels;
use crate::theme::Rgb;

/// What pictures are made of.
const BGRA: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
/// What's drawn on. Nothing shows through it.
pub(crate) const BGRX: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE };

/// The three kinds of type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Font {
    /// Large and thin.
    Display,
    Ui,
    Code,
}

/// Words, measured and ready to draw.
pub(crate) struct Words {
    layout: IDWriteTextLayout,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

/// What's kept from one drawing to the next: the type, and the pictures the device has already.
pub(crate) struct Fonts {
    factory: IDWriteFactory,
    formats: RefCell<HashMap<(Font, u32), IDWriteTextFormat>>,
    pub(crate) pictures: RefCell<Vec<Uploaded>>,
}

impl Fonts {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            factory: unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?,
            formats: RefCell::default(),
            pictures: RefCell::default(),
        })
    }

    fn format(&self, font: Font, size: f32) -> Result<IDWriteTextFormat> {
        let key = (font, size.to_bits());
        if let Some(format) = self.formats.borrow().get(&key) {
            return Ok(format.clone());
        }
        let (family, weight) = match font {
            Font::Display => (w!("Segoe UI"), DWRITE_FONT_WEIGHT_LIGHT),
            Font::Ui => (w!("Segoe UI"), DWRITE_FONT_WEIGHT_NORMAL),
            Font::Code => (w!("Consolas"), DWRITE_FONT_WEIGHT_NORMAL),
        };
        let format = unsafe {
            let format =
                self.factory.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            format
        };
        self.formats.borrow_mut().insert(key, format.clone());
        Ok(format)
    }

    /// One line.
    pub(crate) fn line(&self, text: &str, font: Font, size: f32) -> Result<Words> {
        self.lay_out(text, font, size, f32::MAX, false)
    }

    /// As many lines as it takes to fit this width, each in the middle or all from the left. As wide as the widest.
    pub(crate) fn lines(&self, text: &str, font: Font, size: f32, most: f32, centered: bool) -> Result<Words> {
        let words = self.lay_out(text, font, size, most, true)?;
        if centered {
            unsafe {
                words.layout.SetMaxWidth(words.width.ceil())?;
                words.layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            }
            return Ok(Words { width: words.width.ceil(), ..words });
        }
        Ok(words)
    }

    /// One line, cut short with three dots if it's wider than this.
    pub(crate) fn cut(&self, text: &str, font: Font, size: f32, most: f32) -> Result<Words> {
        let mut words = self.lay_out(text, font, size, most, false)?;
        unsafe {
            let sign = self.factory.CreateEllipsisTrimmingSign(&self.format(font, size)?)?;
            words
                .layout
                .SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &sign)?;
        }
        words.width = words.width.min(most);
        Ok(words)
    }

    fn lay_out(&self, text: &str, font: Font, size: f32, most: f32, wrap: bool) -> Result<Words> {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut about = DWRITE_TEXT_METRICS::default();
        let layout = unsafe {
            let layout = self.factory.CreateTextLayout(&text, &self.format(font, size)?, most, f32::MAX)?;
            layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            if wrap {
                layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            }
            layout.GetMetrics(&mut about)?;
            layout
        };
        Ok(Words { layout, width: about.widthIncludingTrailingWhitespace, height: about.height })
    }
}

/// A place to draw, and how big it is in pixels.
pub(crate) struct Paint<'a> {
    target: &'a ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    pub(crate) fonts: &'a Fonts,
    /// Which device this draws with. A picture uploaded to one can't be drawn by another.
    pub(crate) device: u64,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

fn color(rgb: Rgb, alpha: f32) -> D2D1_COLOR_F {
    let part = |value: u8| f32::from(value) / 255.0;
    D2D1_COLOR_F { r: part(rgb.0), g: part(rgb.1), b: part(rgb.2), a: alpha }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl Rect {
    pub(crate) const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    /// Smaller by this much on every side.
    pub(crate) const fn inside(self, by: f32) -> Self {
        Self { x: self.x + by, y: self.y + by, width: self.width - 2.0 * by, height: self.height - 2.0 * by }
    }

    fn corners(self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.width, bottom: self.y + self.height }
    }
}

impl<'a> Paint<'a> {
    pub(crate) fn new(target: &'a ID2D1RenderTarget, fonts: &'a Fonts, device: u64, (width, height): (u32, u32)) -> Result<Self> {
        let brush = unsafe {
            // The way Windows is set.
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
            target.SetTransform(&Matrix3x2::identity());
            target.CreateSolidColorBrush(&color(Rgb::WHITE, 1.0), None)?
        };
        Ok(Self { target, brush, fonts, device, width: width as f32, height: height as f32 })
    }

    /// Without colored edges on the words, for something that may be drawn at another size.
    pub(crate) fn soft(&self) {
        unsafe { self.target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
    }

    fn with(&self, rgb: Rgb, alpha: f32) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color(rgb, alpha)) };
        &self.brush
    }

    /// The whole of it.
    pub(crate) fn all(&self) -> Rect {
        Rect::new(0.0, 0.0, self.width, self.height)
    }

    pub(crate) fn clear(&self, rgb: Rgb) {
        unsafe { self.target.Clear(Some(&color(rgb, 1.0))) };
    }

    /// From here on, everything is this much bigger, and starts from here. In pixels.
    pub(crate) fn frame(&self, frame: Frame) {
        let moved = Matrix3x2 { m11: frame.scale, m12: 0.0, m21: 0.0, m22: frame.scale, m31: frame.x, m32: frame.y };
        unsafe { self.target.SetTransform(&moved) };
    }

    /// Back to pixels.
    pub(crate) fn plain(&self) {
        self.frame(Frame { x: 0.0, y: 0.0, scale: 1.0 });
    }

    /// Draws all of this only this much there.
    pub(crate) fn faint(&self, alpha: f32, draw: impl FnOnce() -> Result<()>) -> Result<()> {
        self.plain();
        let about = D2D1_LAYER_PARAMETERS {
            contentBounds: self.all().corners(),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_ALIASED,
            maskTransform: Matrix3x2::identity(),
            opacity: alpha,
            ..Default::default()
        };
        unsafe { self.target.PushLayer(&about, None) };
        let drawn = draw();
        unsafe { self.target.PopLayer() };
        drawn
    }

    pub(crate) fn fill(&self, rect: Rect, rgb: Rgb, alpha: f32) {
        if alpha > 0.0 {
            unsafe { self.target.FillRectangle(&rect.corners(), self.with(rgb, alpha)) };
        }
    }

    pub(crate) fn fill_rounded(&self, rect: Rect, radius: f32, rgb: Rgb, alpha: f32) {
        let shape = D2D1_ROUNDED_RECT { rect: rect.corners(), radiusX: radius, radiusY: radius };
        unsafe { self.target.FillRoundedRectangle(&shape, self.with(rgb, alpha)) };
    }

    /// An outline that stays inside the rectangle.
    pub(crate) fn outline(&self, rect: Rect, radius: f32, thickness: f32, rgb: Rgb) {
        let middle = (radius - thickness / 2.0).max(0.0);
        let shape = D2D1_ROUNDED_RECT { rect: rect.inside(thickness / 2.0).corners(), radiusX: middle, radiusY: middle };
        unsafe { self.target.DrawRoundedRectangle(&shape, self.with(rgb, 1.0), thickness, None) };
    }

    pub(crate) fn words(&self, words: &Words, x: f32, y: f32, rgb: Rgb, alpha: f32) {
        unsafe { self.target.DrawTextLayout(Vector2 { x, y }, &words.layout, self.with(rgb, alpha), D2D1_DRAW_TEXT_OPTIONS_NONE) };
    }

    /// The same, readable on any picture if there's one under them: with a soft dark glow behind.
    pub(crate) fn words_over(&self, words: &Words, x: f32, y: f32, rgb: Rgb, on_picture: bool) {
        if on_picture {
            // Rings of faint copies, fainter further out, add up to about what a blur of ten would be.
            for (radius, count, alpha) in [(1.2, 8, 0.12), (2.8, 12, 0.075), (4.6, 16, 0.04), (6.6, 20, 0.018)] {
                for step in 0..count {
                    let turn = step as f32 / count as f32 * std::f32::consts::TAU;
                    self.words(words, x + radius * turn.cos(), y + radius * turn.sin(), Rgb::BLACK, alpha);
                }
            }
        }
        self.words(words, x, y, rgb, 1.0);
    }

    /// A picture this can draw.
    pub(crate) fn upload(&self, pixels: &Pixels) -> Result<ID2D1Bitmap> {
        let about = D2D1_BITMAP_PROPERTIES { pixelFormat: BGRA, dpiX: 96.0, dpiY: 96.0 };
        let size = D2D_SIZE_U { width: pixels.width, height: pixels.height };
        unsafe { self.target.CreateBitmap(size, Some(pixels.data.as_ptr().cast()), pixels.width * 4, &about) }
    }

    /// The picture over the whole of this, cut off at the sides that are too long.
    pub(crate) fn cover(&self, picture: &ID2D1Bitmap, rect: Rect) {
        let size = unsafe { picture.GetSize() };
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let scale = (rect.width / size.width).max(rect.height / size.height);
        let (across, down) = (rect.width / scale, rect.height / scale);
        let part = Rect::new((size.width - across) / 2.0, (size.height - down) / 2.0, across, down);
        unsafe {
            self.target.DrawBitmap(picture, Some(&rect.corners()), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&part.corners()))
        };
    }
}

/// Where a composition of a fixed size goes, and how much bigger it's drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Frame {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) scale: f32,
}

impl Frame {
    /// As large as fits, in the middle.
    pub(crate) fn fit(paint: &Paint<'_>, width: f32, height: f32) -> Self {
        let scale = (paint.width / width).min(paint.height / height);
        Self { x: (paint.width - width * scale) / 2.0, y: (paint.height - height * scale) / 2.0, scale }
    }

    /// Something inside it that has a size of its own.
    pub(crate) fn at(self, x: f32, y: f32, scale: f32) -> Self {
        Self { x: self.x + x * self.scale, y: self.y + y * self.scale, scale: self.scale * scale }
    }
}
