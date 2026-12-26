//! Colours of the boxes on the desktop. They let the wallpaper through, so text is checked against the worst one.

use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopMode {
    #[default]
    Dark,
    Light,
    /// Windows' own high contrast colours, nothing see-through.
    HighContrast,
}

/// How groups and widgets look; the app's theme and accent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopLook {
    pub mode: DesktopMode,
    /// 0xRRGGBB
    pub accent: u32,
    /// How solid the boxes are, in percent. Never less than [`Self::LEAST_OPACITY`], so their text stays readable on
    /// any wallpaper.
    pub opacity: u8,
}

impl DesktopLook {
    pub const LEAST_OPACITY: u8 = 65;
}

impl Default for DesktopLook {
    fn default() -> Self {
        Self { mode: DesktopMode::Dark, accent: 0xF7_6F53, opacity: 80 }
    }
}

/// Red, green, blue and opacity, 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub fn rgb(value: u32) -> Self {
        let part = |shift: u32| (value >> shift & 0xFF) as f32 / 255.0;
        Self { r: part(16), g: part(8), b: part(0), a: 1.0 }
    }

    #[must_use]
    pub fn alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    /// `self` with `share` of `other` in it.
    #[must_use]
    pub fn mix(self, other: Self, share: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * share;
        Self { r: mix(self.r, other.r), g: mix(self.g, other.g), b: mix(self.b, other.b), a: self.a }
    }

    /// What is seen of `self` on top of a solid colour.
    pub fn over(self, below: Self) -> Self {
        below.mix(self, self.a).alpha(1.0)
    }

    fn luminance(self) -> f32 {
        let linear = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }

    /// WCAG contrast between two solid colours.
    pub fn contrast(self, other: Self) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
/// Least contrast of any text with its box, whatever the wallpaper.
const READABLE: f32 = 4.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Palette {
    pub fill: Color,
    /// The hairline around a box.
    pub edge: Color,
    pub text: Color,
    pub muted: Color,
    pub hover: Color,
    pub selected: Color,
    pub on_selected: Color,
    pub track: Color,
    pub accent: Color,
}

impl Palette {
    pub fn new(look: &DesktopLook) -> Self {
        let accent = Color::rgb(look.accent);
        let opacity = f32::from(look.opacity.clamp(DesktopLook::LEAST_OPACITY, 100)) / 100.0;
        let (fill, text) = match look.mode {
            DesktopMode::Dark => (Color::rgb(0x1F_1F1F), WHITE),
            DesktopMode::Light => (Color::rgb(0xF3_F3F3), Color::rgb(0x1A_1A1A)),
            DesktopMode::HighContrast => return Self::windows(),
        };
        let fill = fill.alpha(opacity);
        Self {
            fill,
            edge: text.alpha(0.16),
            text,
            muted: muted(text, fill),
            hover: text.alpha(0.10),
            selected: accent.alpha(0.28),
            on_selected: text,
            track: text.alpha(0.20),
            accent,
        }
    }

    /// Windows' high contrast colours.
    fn windows() -> Self {
        let system = |index: SYS_COLOR_INDEX| {
            // 0x00BBGGRR
            let value = unsafe { GetSysColor(index) };
            Color::rgb((value & 0xFF) << 16 | (value & 0xFF00) | (value >> 16 & 0xFF))
        };
        let (fill, text, highlight) = (system(COLOR_WINDOW), system(COLOR_WINDOWTEXT), system(COLOR_HIGHLIGHT));
        Self {
            fill,
            edge: text,
            text,
            muted: text,
            hover: text.alpha(0.20),
            selected: highlight,
            on_selected: system(COLOR_HIGHLIGHTTEXT),
            track: text.alpha(0.35),
            accent: highlight,
        }
    }
}

/// The least contrast of `text` in a box of colour `fill` over any wallpaper.
fn worst(text: Color, fill: Color) -> f32 {
    text.contrast(fill.over(WHITE)).min(text.contrast(fill.over(BLACK)))
}

/// `text` toned down towards the box, as far as it stays readable.
fn muted(text: Color, fill: Color) -> Color {
    let tones = (0..=30).rev().map(|step| text.mix(fill.alpha(1.0), step as f32 / 100.0));
    tones.into_iter().find(|tone| worst(*tone, fill) >= READABLE).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_reads_on_any_wallpaper() {
        for mode in [DesktopMode::Dark, DesktopMode::Light] {
            for opacity in [0, DesktopLook::LEAST_OPACITY, 80, 100, 255] {
                let p = Palette::new(&DesktopLook { mode, opacity, ..Default::default() });
                for wallpaper in [0x00_0000, 0xFF_FFFF, 0xFF_0000, 0x00_FF00, 0x00_00FF, 0xFF_FF00, 0x80_8080, 0x00_FFFF] {
                    let below = p.fill.over(Color::rgb(wallpaper));
                    for text in [p.text, p.muted] {
                        assert!(
                            text.contrast(below) >= READABLE - 0.01,
                            "{mode:?} {opacity}% on {wallpaper:06X}: {}",
                            text.contrast(below)
                        );
                    }
                }
            }
        }
        // With room to spare, secondary text is quieter than the title.
        let p = Palette::new(&DesktopLook { opacity: 100, ..Default::default() });
        assert!(p.muted.contrast(p.fill) < p.text.contrast(p.fill) * 0.7);
        assert!((WHITE.contrast(BLACK) - 21.0).abs() < 0.01);
    }

    #[test]
    fn high_contrast_uses_windows_colours() {
        let p = Palette::new(&DesktopLook { mode: DesktopMode::HighContrast, opacity: 70, ..Default::default() });
        assert_eq!((p.fill.a, p.muted), (1.0, p.text));
    }
}
