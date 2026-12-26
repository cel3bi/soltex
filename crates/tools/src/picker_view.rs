//! How the pickers look: a frozen picture of a monitor, the chosen area or the magnified pixels, and a few words.

use windows::core::Result;

use crate::paint::{BRIGHT, Box2, MUTED, Painter, Weight, px};
use crate::screen::{Picture, Surface};
use crate::zones::Area;

const TEXT: f32 = 13.0;
const DARK: u32 = 0x18_1818;

/// The words shown while nothing is picked yet, measured for one monitor.
pub(crate) struct Hint {
    first: (&'static str, f32),
    second: (&'static str, f32),
    pub area: Box2,
}

impl Hint {
    /// Centered near the top of a monitor `width` pixels wide.
    pub fn new(painter: &Painter, first: &'static str, second: &'static str, width: i32, scale: f32) -> Result<Self> {
        let first = (first, painter.measure(first, TEXT, Weight::Strong, scale)?);
        let second = (second, painter.measure(second, TEXT, Weight::Normal, scale)?);
        let whole = first.1 + second.1 + px(14.0, scale) * 2.0 + px(16.0, scale);
        let area = Box2 { x: ((width as f32 - whole) / 2.0).floor(), y: px(24.0, scale), width: whole, height: px(38.0, scale) };
        Ok(Self { first, second, area })
    }

    fn draw(&self, painter: &Painter, surface: &Surface, scale: f32) -> Result<()> {
        painter.draw(surface, self.area.outside(), scale, |pen| {
            pen.panel(self.area)?;
            // Two pixels of air: a line drawn exactly as wide as it was measured may lose its last letter.
            let line = Box2 { x: self.area.x + pen.px(14.0), width: self.first.1 + 2.0, ..self.area };
            pen.text(line, self.first.0, TEXT, Weight::Strong, BRIGHT)?;
            let line = Box2 { x: line.x + self.first.1 + pen.px(16.0), width: self.second.1 + 2.0, ..line };
            pen.text(line, self.second.0, TEXT, Weight::Normal, MUTED)
        })
    }
}

/// A pixel at 160/256 of its brightness.
fn dimmed(pixel: u32) -> u32 {
    let half = pixel >> 1 & 0x7F_7F7F;
    let eighth = pixel >> 3 & 0x1F_1F1F;
    0xFF00_0000 | (half + eighth)
}

/// What every drawing on one monitor needs. Positions are in the monitor's own pixels.
pub(crate) struct View<'a> {
    pub painter: &'a Painter,
    pub picture: &'a Picture,
    pub scale: f32,
    pub accent: u32,
}

/// Draws the text extractor inside `clip`: everything dimmed but the chosen area.
pub(crate) fn draw_area(view: &View, surface: &mut Surface, clip: Area, chosen: Option<Area>, hint: Option<&Hint>) -> Result<()> {
    let View { painter, picture, scale, accent } = *view;
    let hint = hint.filter(|hint| hint.area.outside().overlaps(&clip));
    // The words have soft edges, so they are always drawn whole and on a clean picture.
    let clip = hint.map_or(clip, |hint| clip.union(hint.area.outside()));
    let line = px(1.0, scale) as i32;
    let chosen = chosen.unwrap_or_default();
    let frame = if chosen.width > 0 && chosen.height > 0 { chosen.grown(line) } else { chosen };
    let width = surface.width as usize;
    let columns = |area: Area| {
        let left = area.x.max(clip.x).clamp(0, surface.width);
        let right = (area.x + area.width).min(clip.x + clip.width).clamp(left, surface.width);
        left as usize..right as usize
    };
    let (all, framed, bright) = (columns(clip), columns(frame), columns(chosen));
    for y in clip.y.max(0)..(clip.y + clip.height).min(surface.height) {
        let from = &picture.pixels[y as usize * width..][..width];
        let to = &mut surface.pixels_mut()[y as usize * width..][..width];
        for (to, from) in to[all.clone()].iter_mut().zip(&from[all.clone()]) {
            *to = dimmed(*from);
        }
        if y >= frame.y && y < frame.y + frame.height {
            to[framed.clone()].fill(0xFF00_0000 | accent);
        }
        if y >= chosen.y && y < chosen.y + chosen.height {
            to[bright.clone()].copy_from_slice(&from[bright.clone()]);
        }
    }
    hint.map_or(Ok(()), |hint| hint.draw(painter, surface, scale))
}

const COLUMNS: i32 = 17;
const ROWS: i32 = 9;
const CELL: f32 = 11.0;
const PADDING: f32 = 8.0;
const SWATCH: f32 = 34.0;

/// Where the magnifier goes for a pointer at `at`: below and right of it, or on the other side near an edge.
pub(crate) fn magnifier(at: (i32, i32), screen: (i32, i32), scale: f32) -> Box2 {
    let (cell, padding) = (px(CELL, scale), px(PADDING, scale));
    let width = cell * COLUMNS as f32 + padding * 2.0;
    let height = cell * ROWS as f32 + padding * 3.0 + px(SWATCH, scale);
    let gap = px(22.0, scale);
    let beside = |at: i32, size: f32, limit: i32| {
        let (at, limit) = (at as f32, limit as f32);
        let place = if at + gap + size <= limit { at + gap } else { at - gap - size };
        place.clamp(0.0, (limit - size).max(0.0))
    };
    Box2 { x: beside(at.0, width, screen.0), y: beside(at.1, height, screen.1), width, height }
}

/// Draws the color picker inside `clip`: the picture as it is, and the magnifier for a pointer on this monitor.
pub(crate) fn draw_color(view: &View, surface: &mut Surface, clip: Area, pointer: Option<(i32, i32)>) -> Result<()> {
    let View { painter, picture, scale, .. } = *view;
    let width = surface.width as usize;
    let left = clip.x.clamp(0, surface.width) as usize;
    let right = (clip.x + clip.width).clamp(left as i32, surface.width) as usize;
    for y in clip.y.max(0)..(clip.y + clip.height).min(surface.height) {
        let row = y as usize * width;
        surface.pixels_mut()[row + left..row + right].copy_from_slice(&picture.pixels[row + left..row + right]);
    }
    let Some((x, y)) = pointer else { return Ok(()) };
    let Some(color) = picture.at(x, y) else { return Ok(()) };
    let area = magnifier((x, y), (surface.width, surface.height), scale);
    painter.draw(surface, area.outside(), scale, |pen| {
        pen.panel(area)?;
        let (cell, padding) = (pen.px(CELL), pen.px(PADDING));
        let grid = Box2 { x: area.x + padding, y: area.y + padding, width: cell * COLUMNS as f32, height: cell * ROWS as f32 };
        for row in 0..ROWS {
            for column in 0..COLUMNS {
                let place = Box2 { x: grid.x + cell * column as f32, y: grid.y + cell * row as f32, width: cell, height: cell };
                let pixel = picture.at(x + column - COLUMNS / 2, y + row - ROWS / 2);
                pen.fill(place, pixel.unwrap_or(DARK), 1.0)?;
            }
        }
        // The picked pixel, in a frame that shows on light and on dark.
        let (column, row) = ((COLUMNS / 2) as f32, (ROWS / 2) as f32);
        let picked = Box2 { x: grid.x + cell * column, y: grid.y + cell * row, width: cell, height: cell };
        let line = pen.px(1.0);
        pen.border(picked.inset(-2.0 * line), 0, 1.0, line, false)?;
        pen.border(picked.inset(-line), BRIGHT, 1.0, line, false)?;

        let swatch = Box2 { y: grid.y + grid.height + padding, width: pen.px(SWATCH), height: pen.px(SWATCH), ..grid };
        pen.fill_round(swatch, color, 1.0)?;
        pen.border(swatch, BRIGHT, 0.2, line, true)?;
        let words = Box2 { x: swatch.x + swatch.width + pen.px(10.0), y: swatch.y, width: 0.0, height: swatch.height / 2.0 };
        let words = Box2 { width: grid.x + grid.width - words.x, ..words };
        pen.text(words, &hex(color), 14.0, Weight::Strong, BRIGHT)?;
        pen.text(Box2 { y: words.y + words.height, ..words }, "Click copies · Esc cancels", 11.0, Weight::Normal, MUTED)
    })
}

pub(crate) fn hex(color: u32) -> String {
    format!("#{color:06X}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{DEFAULT_ACCENT, save_png};

    /// Something like a page of text next to a colorful picture.
    fn desk(width: i32, height: i32) -> Picture {
        let pixels = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| {
                let words = x < width / 2 && y % 24 < 11 && (x / 7 + y / 24 * 5) % 6 != 0 && x > 40;
                let color = if x >= width / 2 {
                    ((x * 255 / width) as u32) << 16 | ((y * 255 / height) as u32) << 8 | 0x90
                } else if words {
                    0x20_2020
                } else {
                    0xF4_F4F4
                };
                0xFF00_0000 | color
            })
            .collect();
        Picture { width, height, pixels }
    }

    fn whole(picture: &Picture) -> Area {
        Area { x: 0, y: 0, width: picture.width, height: picture.height }
    }

    #[test]
    fn only_the_chosen_area_stays_bright() {
        let painter = Painter::new().unwrap();
        for (name, scale) in [("text-extractor-100", 1.0), ("text-extractor-175", 1.75)] {
            let picture = desk(1100, 620);
            let mut surface = Surface::new(1100, 620).unwrap();
            let view = View { painter: &painter, picture: &picture, scale, accent: DEFAULT_ACCENT };
            let hint = Hint::new(&painter, "Drag over the text to copy", "Esc cancels", 1100, scale).unwrap();
            draw_area(&view, &mut surface, whole(&picture), None, Some(&hint)).unwrap();
            save_png(&format!("{name}-start"), &surface);
            let at = |surface: &Surface, x: i32, y: i32| surface.pixels()[(y * 1100 + x) as usize] & 0xFF_FFFF;
            assert_eq!(at(&surface, 5, 600), dimmed(0xF4_F4F4) & 0xFF_FFFF);
            let middle = hint.area.y + 6.0;
            assert_eq!(at(&surface, 550, middle as i32), crate::paint::RAISED);

            // Only a piece is drawn again, and it looks as if all of it had been.
            let chosen = Area { x: 60, y: 200, width: 420, height: 130 };
            draw_area(&view, &mut surface, hint.area.outside(), None, None).unwrap();
            draw_area(&view, &mut surface, chosen.grown(4), Some(chosen), None).unwrap();
            save_png(&format!("{name}-chosen"), &surface);
            let mut fresh = Surface::new(1100, 620).unwrap();
            draw_area(&view, &mut fresh, whole(&picture), Some(chosen), None).unwrap();
            assert!(surface.pixels() == fresh.pixels());
            assert_eq!(at(&surface, 61, 201), picture.at(61, 201).unwrap());
            assert_eq!(
                (at(&surface, 59, 210), at(&surface, 480, 210), at(&surface, 100, 330)),
                (DEFAULT_ACCENT, DEFAULT_ACCENT, DEFAULT_ACCENT)
            );
        }
    }

    #[test]
    fn a_choice_may_touch_the_edges() {
        let painter = Painter::new().unwrap();
        let picture = desk(200, 100);
        let mut surface = Surface::new(200, 100).unwrap();
        let view = View { painter: &painter, picture: &picture, scale: 3.0, accent: 0xFF };
        draw_area(&view, &mut surface, whole(&picture).grown(50), Some(whole(&picture)), None).unwrap();
        assert!(surface.pixels() == picture.pixels);
        draw_color(&view, &mut surface, whole(&picture).grown(50), Some((900, 5))).unwrap();
        assert!(surface.pixels() == picture.pixels, "no magnifier for a pointer elsewhere");
    }

    #[test]
    fn the_magnifier_shows_the_picked_color() {
        let painter = Painter::new().unwrap();
        for (name, scale, at) in
            [("color-picker-100", 1.0, (700, 300)), ("color-picker-150", 1.5, (1090, 610)), ("color-picker-text", 1.25, (90, 58))]
        {
            let picture = desk(1100, 620);
            let mut surface = Surface::new(1100, 620).unwrap();
            let view = View { painter: &painter, picture: &picture, scale, accent: DEFAULT_ACCENT };
            draw_color(&view, &mut surface, whole(&picture), Some(at)).unwrap();
            save_png(name, &surface);
            let area = magnifier(at, (1100, 620), scale);
            let swatch = (area.x + px(PADDING, scale) + 8.0, area.y + area.height - px(PADDING, scale) - 8.0);
            let shown = surface.pixels()[(swatch.1 as usize) * 1100 + swatch.0 as usize] & 0xFF_FFFF;
            assert_eq!(hex(shown), hex(picture.at(at.0, at.1).unwrap()));
        }
    }

    #[test]
    fn the_magnifier_stays_on_the_screen_and_off_the_pointer() {
        for scale in [1.0, 1.25, 2.5] {
            for at in [(0, 0), (1919, 0), (0, 1079), (1919, 1079), (960, 540), (1700, 900)] {
                let area = magnifier(at, (1920, 1080), scale);
                assert!(
                    area.x >= 0.0 && area.y >= 0.0 && area.x + area.width <= 1920.0 && area.y + area.height <= 1080.0,
                    "{at:?} {scale}"
                );
                assert!(!area.outside().contains(at.0, at.1), "{at:?} {scale}");
            }
        }
        assert_eq!(hex(0x00_0A0B), "#000A0B");
    }
}
