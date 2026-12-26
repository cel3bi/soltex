//! Draws groups and widgets with Direct2D, on the processor: they change rarely, and a graphics device would cost far
//! more memory than their few pixels.

use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_LIGHT,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_LINE_METRICS, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{PCWSTR, Result, w};
use windows_numerics::Vector2;

use crate::layout::{Area, Grid, Hit};
use crate::look::{Color, Palette};
use crate::words;

const RADIUS: f32 = 4.0;
pub(crate) const ICON: f32 = 32.0;
const FILE: &str = "\u{E8A5}";
const FOLDER: &str = "\u{E8B7}";
const CHEVRON_DOWN: &str = "\u{E70D}";
const CHEVRON_UP: &str = "\u{E70E}";
const ARROW_DOWN: &str = "\u{E74B}";
const ARROW_UP: &str = "\u{E74A}";

/// A square picture. See [`crate::icon_of`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Icon {
    /// Its width and height in pixels.
    pub size: u32,
    /// `size * size * 4` bytes: rows from the top, each from the left, four bytes a pixel in the order blue, green, red,
    /// opacity. The colours are already multiplied by the opacity (premultiplied BGRA, as Direct2D takes it).
    pub pixels: Vec<u8>,
}

/// An item as drawn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tile {
    pub label: String,
    pub folder: bool,
    pub icon: Option<Arc<Icon>>,
}

/// The header or an item: what the keyboard is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spot {
    Header,
    Item(usize),
}

pub(crate) struct GroupScene<'a> {
    pub title: &'a str,
    pub grid: Grid,
    pub tiles: &'a [Tile],
    /// A line under the items, or in the middle when there are none.
    pub note: Option<&'a str>,
    pub hover: Option<Hit>,
    pub spot: Option<Spot>,
    /// Whether the group has the keyboard.
    pub focused: bool,
    pub arranging: bool,
    /// Something that can be dropped here is over it.
    pub dropping: bool,
}

/// What a widget shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Face {
    Clock { time: String, date: String },
    System { cpu: Option<f64>, memory: Option<f64> },
    Network { down: String, up: String },
}

impl Face {
    /// Its readings in words, for screen readers.
    pub fn lines(&self) -> [String; 2] {
        match self {
            Self::Clock { time, date } => [time.clone(), date.clone()],
            Self::System { cpu, memory } => [format!("CPU {}", words::percent(*cpu)), format!("Memory {}", words::percent(*memory))],
            Self::Network { down, up } => [format!("Download {down}"), format!("Upload {up}")],
        }
    }
}

pub(crate) struct WidgetScene<'a> {
    pub face: &'a Face,
    pub width: f32,
    pub height: f32,
    pub focused: bool,
    pub arranging: bool,
}

struct Fonts {
    title: IDWriteTextFormat,
    label: IDWriteTextFormat,
    body: IDWriteTextFormat,
    rate: IDWriteTextFormat,
    clock: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    large_glyph: IDWriteTextFormat,
}

pub(crate) struct Painter {
    d2d: ID2D1Factory,
    write: IDWriteFactory,
    fonts: Fonts,
}

/// How a line of text sits in its area.
#[derive(Clone, Copy)]
struct Fit {
    align: DWRITE_TEXT_ALIGNMENT,
    middle: bool,
    wrap: bool,
}

const LINE: Fit = Fit { align: DWRITE_TEXT_ALIGNMENT_LEADING, middle: true, wrap: false };
const CENTERED: Fit = Fit { align: DWRITE_TEXT_ALIGNMENT_CENTER, ..LINE };

impl Painter {
    pub fn new() -> Result<Self> {
        unsafe {
            let d2d = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let font = |family: PCWSTR, weight: DWRITE_FONT_WEIGHT, size: f32| {
                write.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))
            };
            let text = w!("Segoe UI");
            let icons = icon_font(&write);
            let fonts = Fonts {
                title: font(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0)?,
                label: font(text, DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
                body: font(text, DWRITE_FONT_WEIGHT_NORMAL, 13.0)?,
                rate: font(text, DWRITE_FONT_WEIGHT_NORMAL, 15.0)?,
                clock: font(text, DWRITE_FONT_WEIGHT_LIGHT, 44.0)?,
                glyph: font(icons, DWRITE_FONT_WEIGHT_NORMAL, 10.0)?,
                large_glyph: font(icons, DWRITE_FONT_WEIGHT_NORMAL, 26.0)?,
            };
            Ok(Self { d2d, write, fonts })
        }
    }

    pub fn factory(&self) -> &ID2D1Factory {
        &self.d2d
    }

    /// The settings of every surface drawn on: see-through, in memory, at the display's scale.
    pub fn target(scale: f64) -> D2D1_RENDER_TARGET_PROPERTIES {
        D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0 * scale as f32,
            dpiY: 96.0 * scale as f32,
            ..Default::default()
        }
    }

    /// A widget's size, which follows its text.
    pub fn widget_size(&self, face: &Face) -> (f32, f32) {
        let (width, height) = match face {
            Face::Clock { time, date } => {
                let (time, date) = (self.measure(&self.fonts.clock, time), self.measure(&self.fonts.body, date));
                (time.0.max(date.0), time.1 + 2.0 + date.1)
            }
            Face::System { .. } => (0.0, 2.0 * METER - 8.0),
            Face::Network { down, up } => {
                (20.0 + self.measure(&self.fonts.rate, down).0.max(self.measure(&self.fonts.body, up).0), 2.0 * RATE)
            }
        };
        // Steps of 8 keep the box still while its numbers change.
        (((width.max(180.0) / 8.0).ceil() * 8.0) + 32.0, (height + 26.0).ceil())
    }

    fn measure(&self, font: &IDWriteTextFormat, text: &str) -> (f32, f32) {
        let mut size = DWRITE_TEXT_METRICS::default();
        let measured = self.layout(font, text, 10_000.0, 1_000.0, LINE).and_then(|layout| unsafe { layout.GetMetrics(&mut size) });
        measured.map_or((0.0, 0.0), |()| (size.width, size.height))
    }

    fn layout(&self, font: &IDWriteTextFormat, text: &str, width: f32, height: f32, fit: Fit) -> Result<IDWriteTextLayout> {
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.write.CreateTextLayout(&units, font, width.max(1.0), height.max(1.0))?;
            layout.SetTextAlignment(fit.align)?;
            layout.SetParagraphAlignment(if fit.middle { DWRITE_PARAGRAPH_ALIGNMENT_CENTER } else { DWRITE_PARAGRAPH_ALIGNMENT_NEAR })?;
            if fit.wrap {
                layout.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
            } else {
                layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let dots = self.write.CreateEllipsisTrimmingSign(font)?;
                let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                layout.SetTrimming(&trimming, &dots)?;
            }
            Ok(layout)
        }
    }

    pub fn group(&self, target: &ID2D1RenderTarget, palette: &Palette, scene: &GroupScene) -> Result<()> {
        let canvas = Canvas::begin(self, target, palette)?;
        canvas.group(scene);
        canvas.end()
    }

    pub fn widget(&self, target: &ID2D1RenderTarget, palette: &Palette, scene: &WidgetScene) -> Result<()> {
        let canvas = Canvas::begin(self, target, palette)?;
        canvas.widget(scene);
        canvas.end()
    }
}

/// Segoe Fluent Icons, or Segoe MDL2 Assets on Windows 10, which has the same glyphs.
fn icon_font(write: &IDWriteFactory) -> PCWSTR {
    let fluent = w!("Segoe Fluent Icons");
    let found = || unsafe {
        let mut fonts = None;
        write.GetSystemFontCollection(&mut fonts, false).ok()?;
        let (mut index, mut exists) = (0, false.into());
        fonts?.FindFamilyName(fluent, &mut index, &mut exists).ok()?;
        Some(exists.as_bool())
    };
    if found() == Some(true) { fluent } else { w!("Segoe MDL2 Assets") }
}

const METER: f32 = 38.0;
const RATE: f32 = 24.0;

/// One picture being drawn. Text that cannot be laid out is left out rather than losing the rest.
struct Canvas<'a> {
    painter: &'a Painter,
    target: &'a ID2D1RenderTarget,
    palette: &'a Palette,
    brush: ID2D1SolidColorBrush,
    /// One real pixel.
    hair: f32,
}

fn rect(area: &Area) -> D2D_RECT_F {
    D2D_RECT_F { left: area.left, top: area.top, right: area.right, bottom: area.bottom }
}

fn color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.r, g: c.g, b: c.b, a: c.a }
}

impl<'a> Canvas<'a> {
    fn begin(painter: &'a Painter, target: &'a ID2D1RenderTarget, palette: &'a Palette) -> Result<Self> {
        unsafe {
            let brush = target.CreateSolidColorBrush(&color(palette.text), None)?;
            let (mut dpi, mut dpi_y) = (96.0, 96.0);
            target.GetDpi(&mut dpi, &mut dpi_y);
            target.BeginDraw();
            // Letters on see-through surfaces cannot use the colour fringes of ClearType.
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.Clear(Some(&D2D1_COLOR_F::default()));
            Ok(Self { painter, target, palette, brush, hair: 96.0 / dpi })
        }
    }

    fn end(self) -> Result<()> {
        unsafe { self.target.EndDraw(None, None) }
    }

    fn paint(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color(c)) };
        &self.brush
    }

    fn fill(&self, area: &Area, radius: f32, c: Color) {
        let shape = D2D1_ROUNDED_RECT { rect: rect(area), radiusX: radius, radiusY: radius };
        unsafe { self.target.FillRoundedRectangle(&shape, self.paint(c)) };
    }

    /// A line of `width` along the inside of `area`.
    fn outline(&self, area: &Area, radius: f32, width: f32, c: Color) {
        let radius = (radius - width / 2.0).max(0.0);
        let shape = D2D1_ROUNDED_RECT { rect: rect(&area.inset(width / 2.0)), radiusX: radius, radiusY: radius };
        unsafe { self.target.DrawRoundedRectangle(&shape, self.paint(c), width, None) };
    }

    fn draw(&self, layout: &IDWriteTextLayout, left: f32, top: f32, c: Color) {
        unsafe { self.target.DrawTextLayout(Vector2 { x: left, y: top }, layout, self.paint(c), D2D1_DRAW_TEXT_OPTIONS_CLIP) };
    }

    fn text(&self, font: &IDWriteTextFormat, text: &str, area: &Area, fit: Fit, c: Color) {
        if let Ok(layout) = self.painter.layout(font, text, area.width(), area.height(), fit) {
            self.draw(&layout, area.left, area.top, c);
        }
    }

    /// Up to two centred lines; the second ends in dots when the rest does not fit.
    fn label(&self, text: &str, area: &Area, c: Color) {
        let font = &self.painter.fonts.label;
        let fit = Fit { middle: false, wrap: true, ..CENTERED };
        let Ok(layout) = self.painter.layout(font, text, area.width(), area.height(), fit) else { return };
        let mut lines = vec![DWRITE_LINE_METRICS::default(); 3];
        let mut count = 0;
        // Fails when there are more lines than room for them, and says how many.
        let _ = unsafe { layout.GetLineMetrics(Some(&mut lines), &mut count) };
        if count <= 2 {
            self.draw(&layout, area.left, area.top, c);
            return;
        }
        lines.resize(count as usize, DWRITE_LINE_METRICS::default());
        if unsafe { layout.GetLineMetrics(Some(&mut lines), &mut count) }.is_err() {
            return;
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        let (first, rest) = units.split_at((lines[0].length as usize).min(units.len()));
        let one = Fit { middle: false, ..CENTERED };
        let height = lines[0].height;
        let line = |top: f32| Area::new(area.left, top, area.width(), height);
        self.text(font, String::from_utf16_lossy(first).trim_end(), &line(area.top), one, c);
        self.text(font, &String::from_utf16_lossy(rest), &line(area.top + height), one, c);
    }

    fn clip(&self, area: &Area, draw: impl FnOnce()) {
        unsafe {
            self.target.PushAxisAlignedClip(&rect(area), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            draw();
            self.target.PopAxisAlignedClip();
        }
    }

    fn icon(&self, icon: &Icon, area: &Area) {
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        if icon.pixels.len() < icon.size as usize * icon.size as usize * 4 {
            return;
        }
        let size = D2D_SIZE_U { width: icon.size, height: icon.size };
        unsafe {
            if let Ok(bitmap) = self.target.CreateBitmap(size, Some(icon.pixels.as_ptr().cast()), icon.size * 4, &properties) {
                self.target.DrawBitmap(&bitmap, Some(&rect(&self.snapped(area))), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
        }
    }

    /// The area moved to whole pixels, so pictures stay sharp.
    fn snapped(&self, area: &Area) -> Area {
        let snap = |value: f32| (value / self.hair).round() * self.hair;
        Area::new(snap(area.left), snap(area.top), area.width(), area.height())
    }

    fn shell(&self, area: &Area, arranging: bool, dropping: bool) {
        self.fill(area, RADIUS, self.palette.fill);
        if dropping {
            self.outline(area, RADIUS, 2.0, self.palette.accent);
        } else {
            self.outline(area, RADIUS, self.hair, if arranging { self.palette.accent } else { self.palette.edge });
        }
    }

    fn group(&self, scene: &GroupScene) {
        let (grid, p, fonts) = (&scene.grid, self.palette, &self.painter.fonts);
        self.shell(&Area::new(0.0, 0.0, grid.width, grid.height), scene.arranging, scene.dropping);

        let header = grid.header();
        let on_header = scene.focused && scene.spot == Some(Spot::Header);
        let over = scene.hover == Some(Hit::Header);
        let button = header.inset(3.0);
        if over {
            self.fill(&button, RADIUS - 1.0, p.hover);
        }
        if on_header {
            self.outline(&button, RADIUS - 1.0, 1.0f32.max(self.hair), p.text);
        }
        let title = Area { left: 12.0, right: grid.width - 30.0, ..header };
        self.text(&fonts.title, scene.title, &title, LINE, p.text);
        if over || on_header || grid.rolled {
            let chevron = Area { left: grid.width - 30.0, right: grid.width - 6.0, ..header };
            self.text(&fonts.glyph, if grid.rolled { CHEVRON_DOWN } else { CHEVRON_UP }, &chevron, CENTERED, p.muted);
        }
        if grid.rolled {
            return;
        }

        let view = grid.view();
        if grid.scroll > 0.0 {
            self.fill(&Area::new(view.left, view.top - self.hair, view.width(), self.hair), 0.0, p.edge);
        }
        self.clip(&view, || {
            for index in grid.visible() {
                if let Some(tile) = scene.tiles.get(index) {
                    self.tile(
                        tile,
                        &grid.cell(index),
                        scene.spot == Some(Spot::Item(index)),
                        scene.hover == Some(Hit::Item(index)),
                        scene.focused,
                    );
                }
            }
            if let Some(note) = scene.note {
                if grid.count == 0 {
                    let middle = Area { left: 20.0, right: grid.width - 20.0, top: view.top, bottom: view.bottom - 12.0 };
                    self.text(&fonts.label, note, &middle, Fit { wrap: true, ..CENTERED }, p.muted);
                } else {
                    self.text(&fonts.label, note, &grid.note_line(), CENTERED, p.muted);
                }
            }
        });
        if let Some(thumb) = grid.thumb() {
            let wide = matches!(scene.hover, Some(Hit::Thumb | Hit::Bar(_)));
            let width = if wide { 6.0 } else { 3.0 };
            let bar = Area { left: thumb.right - 3.0 - width, right: thumb.right - 3.0, ..thumb };
            self.fill(&bar, width / 2.0, p.text.alpha(if wide { 0.55 } else { 0.35 }));
        }
        if scene.arranging {
            self.grip(grid.width, grid.height);
        }
    }

    /// Two short lines across the corner that resizes.
    fn grip(&self, width: f32, height: f32) {
        for length in [5.0, 9.0] {
            let (from, to) = (Vector2 { x: width - 4.0 - length, y: height - 4.0 }, Vector2 { x: width - 4.0, y: height - 4.0 - length });
            unsafe { self.target.DrawLine(from, to, self.paint(self.palette.accent), 1.0, None) };
        }
    }

    fn tile(&self, tile: &Tile, cell: &Area, selected: bool, over: bool, focused: bool) {
        let p = self.palette;
        let back = cell.inset(2.0);
        if selected {
            self.fill(&back, RADIUS, if focused { p.selected } else { p.hover });
            if focused {
                self.outline(&back, RADIUS, 1.0f32.max(self.hair), p.accent);
            }
        } else if over {
            self.fill(&back, RADIUS, p.hover);
        }
        let picture = Area::new(cell.left + (cell.width() - ICON) / 2.0, cell.top + 7.0, ICON, ICON);
        match &tile.icon {
            Some(icon) => self.icon(icon, &picture),
            None => self.text(&self.painter.fonts.large_glyph, if tile.folder { FOLDER } else { FILE }, &picture, CENTERED, p.muted),
        }
        let text = Area { left: cell.left + 4.0, right: cell.right - 4.0, top: picture.bottom + 3.0, bottom: cell.bottom - 2.0 };
        self.label(&tile.label, &text, if selected && focused { p.on_selected } else { p.text });
    }

    fn widget(&self, scene: &WidgetScene) {
        let (p, fonts) = (self.palette, &self.painter.fonts);
        let whole = Area::new(0.0, 0.0, scene.width, scene.height);
        self.shell(&whole, scene.arranging, false);
        if scene.focused {
            self.outline(&whole.inset(3.0), RADIUS - 1.0, 1.0f32.max(self.hair), p.text);
        }
        let inside = Area { left: 16.0, top: 12.0, right: scene.width - 16.0, bottom: scene.height - 14.0 };
        match scene.face {
            Face::Clock { time, date } => {
                let height = self.painter.measure(&fonts.clock, time).1;
                // The large digits have more room on their left than the small line below.
                self.text(&fonts.clock, time, &Area { left: inside.left - 2.0, bottom: inside.top + height, ..inside }, LINE, p.text);
                self.text(&fonts.body, date, &Area { top: inside.top + height + 2.0, ..inside }, LINE, p.muted);
            }
            Face::System { cpu, memory } => {
                for (row, (name, value)) in [("CPU", *cpu), ("Memory", *memory)].into_iter().enumerate() {
                    let line = Area::new(inside.left, inside.top + row as f32 * METER, inside.width(), 20.0);
                    self.text(&fonts.body, name, &line, LINE, p.muted);
                    self.text(&fonts.body, &words::percent(value), &line, Fit { align: DWRITE_TEXT_ALIGNMENT_TRAILING, ..LINE }, p.text);
                    let bar = Area::new(line.left, line.bottom + 5.0, line.width(), 4.0);
                    self.fill(&bar, 2.0, p.track);
                    let share = value.filter(|v| v.is_finite()).unwrap_or(0.0).clamp(0.0, 100.0) as f32 / 100.0;
                    if share > 0.0 {
                        self.fill(&Area::new(bar.left, bar.top, (bar.width() * share).max(4.0), 4.0), 2.0, p.accent);
                    }
                }
            }
            Face::Network { down, up } => {
                let rows = [(ARROW_DOWN, down, &fonts.rate, p.text), (ARROW_UP, up, &fonts.body, p.muted)];
                for (row, (glyph, text, font, c)) in rows.into_iter().enumerate() {
                    let line = Area::new(inside.left, inside.top + row as f32 * RATE, inside.width(), RATE);
                    self.text(&fonts.glyph, glyph, &Area { right: line.left + 12.0, ..line }, CENTERED, p.muted);
                    self.text(font, text, &Area { left: line.left + 20.0, ..line }, LINE, c);
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod shots {
    //! Pictures of what is drawn, made in memory. Set `SOLTEX_SHOTS` to a folder to look at them.

    use super::*;
    use crate::look::{DesktopLook, DesktopMode};
    use soltex_win::wide;
    use std::path::Path;
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA, IWICBitmap,
        IWICImagingFactory, WICBitmapCacheOnLoad, WICBitmapEncoderNoCache, WICRect,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};

    pub(crate) struct Studio {
        wic: IWICImagingFactory,
        pub painter: Painter,
    }

    impl Studio {
        pub fn new() -> Self {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
                Self { wic, painter: Painter::new().unwrap() }
            }
        }

        /// Draws in memory and gives the pixels: premultiplied blue, green, red, opacity.
        pub fn draw(&self, width: f32, height: f32, scale: f64, draw: impl FnOnce(&ID2D1RenderTarget)) -> (u32, u32, Vec<u8>) {
            let (w, h) = ((f64::from(width) * scale).round() as u32, (f64::from(height) * scale).round() as u32);
            unsafe {
                let bitmap: IWICBitmap = self.wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).unwrap();
                let target = self.painter.factory().CreateWicBitmapRenderTarget(&bitmap, &Painter::target(scale)).unwrap();
                draw(&target);
                drop(target);
                let mut pixels = vec![0; (w * h * 4) as usize];
                bitmap.CopyPixels(&WICRect { X: 0, Y: 0, Width: w as i32, Height: h as i32 }, w * 4, &mut pixels).unwrap();
                (w, h, pixels)
            }
        }

        /// Writes solid pixels as a PNG file.
        pub fn save(&self, path: &Path, w: u32, h: u32, pixels: &[u8]) {
            unsafe {
                let stream = self.wic.CreateStream().unwrap();
                stream.InitializeFromFilename(PCWSTR(wide(path).as_ptr()), GENERIC_WRITE.0).unwrap();
                let encoder = self.wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).unwrap();
                encoder.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
                let mut frame = None;
                encoder.CreateNewFrame(&mut frame, std::ptr::null_mut()).unwrap();
                let frame = frame.unwrap();
                frame.Initialize(None).unwrap();
                frame.SetSize(w, h).unwrap();
                let mut format = GUID_WICPixelFormat32bppBGRA;
                frame.SetPixelFormat(&mut format).unwrap();
                frame.WritePixels(h, w * 4, pixels).unwrap();
                frame.Commit().unwrap();
                encoder.Commit().unwrap();
            }
        }
    }

    /// A wallpaper to put boxes on: `light`, dark, or a busy pattern.
    fn wallpaper(kind: &str, x: u32, y: u32) -> [u8; 3] {
        match kind {
            "light" => [245, 240 - (y / 8).min(60) as u8, 235 - (x / 10).min(80) as u8],
            "dark" => [40 + (y / 12).min(60) as u8, 22, 14 + (x / 14).min(50) as u8],
            _ if (x / 12 + y / 12) % 2 == 0 => [255, 255, 255],
            _ => [10, 120, 240],
        }
    }

    fn file_icon(size: u32, tint: [u8; 3]) -> Arc<Icon> {
        let pixels = (0..size * size)
            .flat_map(|at| {
                let (x, y) = (at % size, at / size);
                let inside = x > size / 6 && x < size - size / 6 && y > size / 16 && y < size - size / 16;
                if inside { [tint[0], tint[1], tint[2], 255] } else { [0; 4] }
            })
            .collect();
        Arc::new(Icon { size, pixels })
    }

    fn tiles(scale: f64) -> Vec<Tile> {
        let size = (f64::from(ICON) * scale).round() as u32;
        let names = [
            ("Projects", true, None),
            ("Budget 2027.xlsx", false, Some([70, 160, 40])),
            ("A very long file name that needs far more than two lines.docx", false, Some([200, 110, 40])),
            ("notes.txt", false, None),
            ("IMG_20261224_183012_HDR_edited_final.jpg", false, Some([60, 90, 220])),
            ("Übersicht", true, Some([40, 190, 240])),
            ("部屋の写真", true, Some([40, 190, 240])),
            ("Game", false, Some([90, 40, 160])),
            ("setup.exe", false, Some([160, 160, 160])),
            ("readme", false, None),
            ("todo", false, None),
        ];
        names
            .into_iter()
            .map(|(label, folder, tint)| Tile { label: label.to_owned(), folder, icon: tint.map(|tint| file_icon(size, tint)) })
            .collect()
    }

    /// One sheet with every kind of box in its different states.
    fn sheet(studio: &Studio, look: &DesktopLook, paper: &str, scale: f64) -> (u32, u32, Vec<u8>) {
        let (width, height) = (920.0_f32, 700.0_f32);
        let (w, h) = ((f64::from(width) * scale) as u32, (f64::from(height) * scale) as u32);
        let mut sheet: Vec<u8> = (0..w * h)
            .flat_map(|at| {
                let [b, g, r] = wallpaper(paper, at % w * 100 / (scale * 100.0) as u32, at / w * 100 / (scale * 100.0) as u32);
                [b, g, r, 255]
            })
            .collect();
        let palette = Palette::new(look);
        let mut put = |left: f32, top: f32, (box_w, box_h, pixels): (u32, u32, Vec<u8>)| {
            let (left, top) = ((f64::from(left) * scale) as u32, (f64::from(top) * scale) as u32);
            for y in 0..box_h {
                for x in 0..box_w {
                    let from = ((y * box_w + x) * 4) as usize;
                    let to = (((top + y) * w + left + x) * 4) as usize;
                    let clear = 255 - u32::from(pixels[from + 3]);
                    for part in 0..3 {
                        sheet[to + part] = (u32::from(pixels[from + part]) + u32::from(sheet[to + part]) * clear / 255).min(255) as u8;
                    }
                }
            }
        };
        let tiles = tiles(scale);
        let scene = |grid: Grid, note: Option<&'static str>| GroupScene {
            title: "Work",
            grid,
            tiles: &tiles,
            note,
            hover: None,
            spot: None,
            focused: false,
            arranging: false,
            dropping: false,
        };
        let grid = Grid { width: 280.0, height: 220.0, count: tiles.len(), ..Default::default() };
        let mut group = |left: f32, top: f32, scene: GroupScene| {
            let picture = studio.draw(scene.grid.width, scene.grid.height, scale, |target| {
                studio.painter.group(target, &palette, &scene).unwrap();
            });
            put(left, top, picture);
        };
        group(16.0, 16.0, scene(grid, None));
        group(
            312.0,
            16.0,
            GroupScene {
                title: "Scrolled, with the keyboard",
                hover: Some(Hit::Thumb),
                spot: Some(Spot::Item(4)),
                focused: true,
                ..scene(grid.scrolled(70.0), None)
            },
        );
        group(608.0, 16.0, GroupScene { title: "Being arranged", hover: Some(Hit::Item(1)), arranging: true, ..scene(grid, None) });
        let rolled = Grid { rolled: true, height: crate::layout::HEADER, ..grid };
        group(16.0, 252.0, GroupScene { title: "Rolled up", ..scene(rolled, None) });
        group(
            312.0,
            252.0,
            GroupScene {
                title: "A title that is much too long to fit in the header of its box",
                hover: Some(Hit::Header),
                ..scene(rolled, None)
            },
        );
        group(
            608.0,
            252.0,
            GroupScene { title: "Header with the keyboard", spot: Some(Spot::Header), focused: true, ..scene(rolled, None) },
        );
        let empty = Grid { count: 0, height: 160.0, ..grid };
        group(16.0, 302.0, GroupScene { title: "New group", ..scene(empty, Some("Drop files, folders or shortcuts here.")) });
        group(312.0, 302.0, GroupScene { title: "Downloads", dropping: true, ..scene(empty, Some("This folder can't be found.")) });
        let end = Grid { count: 9, note: true, height: 160.0, ..grid };
        group(608.0, 302.0, scene(end.scrolled(9999.0), Some("Only the first 200 are shown.")));

        let faces = [
            (Face::Clock { time: "12:34 PM".into(), date: "Wednesday, December 25, 2026".into() }, 16.0, false, false),
            (Face::System { cpu: Some(12.0), memory: Some(64.0) }, 312.0, false, true),
            (Face::Network { down: "13 MB/s".into(), up: "420 KB/s".into() }, 608.0, true, false),
        ];
        for (face, left, focused, arranging) in &faces {
            let (width, height) = studio.painter.widget_size(face);
            let scene = WidgetScene { face, width, height, focused: *focused, arranging: *arranging };
            let picture = studio.draw(width, height, scale, |target| studio.painter.widget(target, &palette, &scene).unwrap());
            put(*left, 490.0, picture);
        }
        (w, h, sheet)
    }

    #[test]
    fn everything_draws_at_every_scale() {
        let studio = Studio::new();
        let folder = std::env::var_os("SOLTEX_SHOTS");
        for scale in [1.0, 1.5, 2.0] {
            for (paper, mode) in [
                ("light", DesktopMode::Dark),
                ("dark", DesktopMode::Dark),
                ("busy", DesktopMode::Dark),
                ("dark", DesktopMode::Light),
                ("light", DesktopMode::Light),
                ("dark", DesktopMode::HighContrast),
            ] {
                let look = DesktopLook { mode, ..Default::default() };
                let (w, h, pixels) = sheet(&studio, &look, paper, scale);
                if let Some(folder) = &folder {
                    let name = format!("{mode:?}-on-{paper}-{}.png", (scale * 100.0) as u32);
                    studio.save(&Path::new(folder).join(name.to_lowercase()), w, h, &pixels);
                }
            }
        }
    }

    #[test]
    fn boxes_are_see_through_with_round_corners() {
        let studio = Studio::new();
        let palette = Palette::new(&DesktopLook::default());
        let grid = Grid { width: 200.0, height: 150.0, ..Default::default() };
        let scene = GroupScene {
            title: "T",
            grid,
            tiles: &[],
            note: None,
            hover: None,
            spot: None,
            focused: false,
            arranging: false,
            dropping: false,
        };
        let (w, h, pixels) = studio.draw(200.0, 150.0, 1.0, |target| studio.painter.group(target, &palette, &scene).unwrap());
        let alpha = |x: u32, y: u32| pixels[((y * w + x) * 4 + 3) as usize];
        assert_eq!(alpha(0, 0), 0, "outside the corner");
        assert_eq!(alpha(w / 2, h / 2), 204, "80% of 255");
        assert!(alpha(w / 2, 0) > 204, "the hairline");
        assert!(
            pixels.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]),
            "colours are multiplied by the opacity"
        );
        // The title is there.
        assert!((12..40).any(|x| (8..26).any(|y| alpha(x, y) > 240)));
    }

    #[test]
    fn a_widget_keeps_its_size_while_its_numbers_change() {
        let painter = Painter::new().unwrap();
        let network = |down: &str| painter.widget_size(&Face::Network { down: down.into(), up: "0 B/s".into() });
        assert_eq!(network("0 B/s"), network("999 MB/s"));
        let system = |cpu| painter.widget_size(&Face::System { cpu, memory: None });
        assert_eq!(system(None), system(Some(100.0)));
        let (width, height) = painter.widget_size(&Face::Clock { time: "12:34 PM".into(), date: "Wednesday, September 30, 2026".into() });
        assert!(width >= 212.0 && height > 80.0, "{width} x {height}");
        assert_eq!(Face::System { cpu: Some(5.0), memory: None }.lines(), ["CPU 5%", "Memory –"]);
    }
}
