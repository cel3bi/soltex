//! Reads the text in a picture with the text recognition that is part of Windows. Nothing leaves the PC.

use std::borrow::Cow;

use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;

use crate::screen::Picture;

pub(crate) const NO_LANGUAGE: &str = "Text extractor needs a Windows OCR language (Settings › Time & language).";
const FAILED: &str = "Text could not be read from that area.";
/// Lines of text lower than this read better at twice the size.
const SMALL: i32 = 60;

/// The text in the picture, a line per line, or "" when there is none. An error is a sentence for the person. Slow: a
/// large area takes a second or two.
pub(crate) fn read(picture: &Picture) -> Result<String, &'static str> {
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| NO_LANGUAGE)?;
    let most = OcrEngine::MaxImageDimension().map_or(i32::MAX, |most| i32::try_from(most).unwrap_or(i32::MAX));
    let picture = fitted(picture, most);
    let read = || -> windows::core::Result<String> {
        let bytes: Vec<u8> = picture.pixels.iter().flat_map(|pixel| pixel.to_le_bytes()).collect();
        let buffer = CryptographicBuffer::CreateFromByteArray(&bytes)?;
        let (format, alpha) = (BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied);
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&buffer, format, picture.width, picture.height, alpha)?;
        let result = engine.RecognizeAsync(&bitmap)?.join()?;
        let mut lines = Vec::new();
        for line in result.Lines()? {
            lines.push(String::from_utf16_lossy(&line.Text()?));
        }
        Ok(joined(&lines))
    };
    read().map_err(|_| FAILED)
}

/// Twice the size when it is a small piece, and never larger than Windows reads.
fn fitted(picture: &Picture, most: i32) -> Cow<'_, Picture> {
    let longest = picture.width.max(picture.height);
    if longest > most {
        let step = (longest + most - 1) / most;
        Cow::Owned(shrunk(picture, step))
    } else if picture.height < SMALL && longest * 2 <= most {
        Cow::Owned(doubled(picture))
    } else {
        Cow::Borrowed(picture)
    }
}

/// Twice as wide and high, with the pixels between two others half of each.
fn doubled(picture: &Picture) -> Picture {
    let (width, height) = (picture.width * 2, picture.height * 2);
    let at = |x: i32, y: i32| picture.pixels[(y.min(picture.height - 1) * picture.width + x.min(picture.width - 1)) as usize];
    let half = |a: u32, b: u32| (a & b) + ((a ^ b) >> 1 & 0x7F7F_7F7F);
    let pixels = (0..height).flat_map(|y| {
        (0..width).map(move |x| {
            let (left, top) = (x / 2, y / 2);
            let (right, bottom) = (left + x % 2, top + y % 2);
            half(half(at(left, top), at(right, top)), half(at(left, bottom), at(right, bottom)))
        })
    });
    Picture { width, height, pixels: pixels.collect() }
}

/// Every `step`th pixel, each the average of those it stands for.
fn shrunk(picture: &Picture, step: i32) -> Picture {
    let (width, height) = (picture.width / step, picture.height / step);
    let pixels = (0..height).flat_map(|y| {
        (0..width).map(move |x| {
            let block = (0..step * step).map(|i| picture.pixels[((y * step + i / step) * picture.width + x * step + i % step) as usize]);
            let mut sums = [0_u32; 3];
            for pixel in block {
                for (sum, shift) in sums.iter_mut().zip([16, 8, 0]) {
                    *sum += pixel >> shift & 0xFF;
                }
            }
            let [red, green, blue] = sums.map(|sum| sum / (step * step) as u32);
            0xFF00_0000 | red << 16 | green << 8 | blue
        })
    });
    Picture { width, height, pixels: pixels.collect() }
}

/// The lines as text for the clipboard. Windows puts a space between any two words, and takes every character of Chinese
/// and Japanese for a word; between those there is none.
fn joined(lines: &[String]) -> String {
    let lines: Vec<String> = lines
        .iter()
        .map(|line| {
            let characters: Vec<char> = line.chars().collect();
            let space = |i: usize| {
                characters[i] == ' '
                    && i > 0
                    && is_unspaced(characters[i - 1])
                    && characters.get(i + 1).is_some_and(|next| is_unspaced(*next))
            };
            (0..characters.len()).filter(|i| !space(*i)).map(|i| characters[i]).collect()
        })
        .collect();
    lines.join("\r\n").trim().to_owned()
}

/// Written without spaces: Chinese and Japanese, with their punctuation and full-width forms.
fn is_unspaced(c: char) -> bool {
    matches!(c, '\u{3001}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'
        | '\u{FF01}'..='\u{FF9F}' | '\u{20000}'..='\u{323AF}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{Box2, Painter, Weight};
    use crate::screen::Surface;

    #[test]
    fn reads_what_is_drawn() {
        let mut surface = Surface::new(420, 50).unwrap();
        surface.pixels_mut().fill(0xFFFF_FFFF);
        let whole = Box2 { x: 10.0, y: 0.0, width: 400.0, height: 50.0 };
        Painter::new()
            .unwrap()
            .draw(&surface, whole.outside(), 1.0, |pen| pen.text(whole, "Window zones 2027", 24.0, Weight::Normal, 0))
            .unwrap();
        let picture = Picture { width: 420, height: 50, pixels: surface.pixels().iter().map(|pixel| pixel | 0xFF00_0000).collect() };
        match read(&picture) {
            Ok(text) => assert_eq!(text, "Window zones 2027"),
            // Not every Windows has a language for this, such as a server that builds and tests.
            Err(problem) => assert_eq!(problem, NO_LANGUAGE),
        }
        let empty = Picture { width: 80, height: 80, pixels: vec![0xFFFF_FFFF; 6400] };
        assert!(read(&empty).map_or_else(|problem| problem == NO_LANGUAGE, |text| text.is_empty()));
    }

    #[test]
    fn pictures_are_fitted_to_what_windows_reads() {
        let picture = |width, height| Picture { width, height, pixels: (0..(width * height) as u32).map(|i| 0xFF00_0000 | i).collect() };
        let size = |picture: &Picture, most| {
            let fitted = fitted(picture, most);
            assert_eq!(fitted.pixels.len(), (fitted.width * fitted.height) as usize);
            (fitted.width, fitted.height)
        };
        assert_eq!(size(&picture(100, 20), 4000), (200, 40));
        assert_eq!(size(&picture(100, 20), 150), (100, 20));
        assert_eq!(size(&picture(100, 60), 4000), (100, 60));
        assert_eq!(size(&picture(401, 300), 200), (133, 100));
        let two = Picture { width: 2, height: 1, pixels: vec![0xFF00_0000, 0xFF80_4020] };
        assert_eq!(doubled(&two).pixels[..4], [0xFF00_0000, 0xFF40_2010, 0xFF80_4020, 0xFF80_4020]);
        assert_eq!(
            shrunk(&Picture { width: 2, height: 2, pixels: vec![0xFF00_0000, 0xFF80_4020, 0xFF00_0000, 0xFF80_4020] }, 2).pixels,
            [0xFF40_2010]
        );
    }

    #[test]
    fn lines_become_text() {
        let text = |lines: &[&str]| joined(&lines.iter().map(|line| line.to_string()).collect::<Vec<_>>());
        assert_eq!(text(&["Hello there", "second line "]), "Hello there\r\nsecond line");
        assert_eq!(text(&["設 定 を 開 く", "Windows の 設定 , ok 1 2"]), "設定を開く\r\nWindows の設定 , ok 1 2");
        assert_eq!(text(&[]), "");
    }
}
