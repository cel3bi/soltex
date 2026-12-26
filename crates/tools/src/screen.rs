//! The monitors, and pictures of what they show. Everything is in physical pixels: call from a thread that is aware of
//! each monitor's own scale (see [`per_monitor`]).

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
};
use windows::core::BOOL;

use crate::zones::Area;

/// Makes Windows give this thread, and the windows it creates, real pixels on every monitor.
pub(crate) fn per_monitor() {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Monitor {
    pub area: Area,
    /// 1.0 at 100%.
    pub scale: f32,
}

pub(crate) fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn found(monitor: HMONITOR, _dc: HDC, _area: *mut RECT, list: LPARAM) -> BOOL {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: `list` is the vector below, which outlives the enumeration.
        unsafe {
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                (*(list.0 as *mut Vec<Monitor>)).push(Monitor { area: info.rcMonitor.into(), scale: scale_of(monitor) });
            }
        }
        true.into()
    }
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(found), LPARAM(&raw mut list as isize));
    }
    list
}

pub(crate) fn scale_of(monitor: HMONITOR) -> f32 {
    let (mut x, mut y) = (96, 96);
    let known = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok();
    if known { x as f32 / 96.0 } else { 1.0 }
}

/// A bitmap in memory that GDI can draw on: 32 bits per pixel, blue first, top row first.
pub(crate) struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    bits: *mut u32,
    pub width: i32,
    pub height: i32,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let before = SelectObject(dc, bitmap.into());
            Some(Self { dc, bitmap, before, bits: bits.cast(), width, height })
        }
    }

    pub fn dc(&self) -> HDC {
        self.dc
    }

    pub fn pixels(&self) -> &[u32] {
        // SAFETY: Windows allocated this many pixels, and they live as long as the bitmap.
        unsafe { std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize) }
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: as above, and `self` is borrowed for writing.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.before);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A picture: `0xFFRRGGBB` pixels, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u32>,
}

impl Picture {
    pub fn at(&self, x: i32, y: i32) -> Option<u32> {
        let inside = x >= 0 && y >= 0 && x < self.width && y < self.height;
        inside.then(|| self.pixels[y as usize * self.width as usize + x as usize] & 0xFF_FFFF)
    }

    /// The part of `area` that is inside the picture.
    pub fn crop(&self, area: Area) -> Self {
        let (left, top) = (area.x.clamp(0, self.width), area.y.clamp(0, self.height));
        let (right, bottom) = ((area.x + area.width).clamp(left, self.width), (area.y + area.height).clamp(top, self.height));
        let row = |y: i32| y as usize * self.width as usize;
        let pixels = (top..bottom).flat_map(|y| &self.pixels[row(y) + left as usize..row(y) + right as usize]).copied().collect();
        Self { width: right - left, height: bottom - top, pixels }
    }
}

/// What the screen shows in `area` now.
pub(crate) fn capture(area: Area) -> Option<Picture> {
    let surface = Surface::new(area.width, area.height)?;
    unsafe {
        let screen = GetDC(None);
        let copied = BitBlt(surface.dc(), 0, 0, area.width, area.height, Some(screen), area.x, area.y, SRCCOPY | CAPTUREBLT);
        ReleaseDC(None, screen);
        copied.ok()?;
    }
    // GDI leaves the alpha byte at zero.
    let pixels = surface.pixels().iter().map(|pixel| pixel | 0xFF00_0000).collect();
    Some(Picture { width: area.width, height: area.height, pixels })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_cut_at_their_edges() {
        let picture = Picture { width: 4, height: 3, pixels: (0..12).collect() };
        let area = |x, y, width, height| Area { x, y, width, height };
        assert_eq!(picture.crop(area(1, 1, 2, 5)), Picture { width: 2, height: 2, pixels: vec![5, 6, 9, 10] });
        assert_eq!(picture.crop(area(-3, -3, 4, 4)).pixels, [0]);
        assert!(picture.crop(area(9, 9, 4, 4)).pixels.is_empty());
        assert_eq!((picture.at(3, 2), picture.at(4, 0), picture.at(0, -1)), (Some(11), None, None));
    }

    #[test]
    fn surfaces_hold_what_is_drawn() {
        let mut surface = Surface::new(3, 2).unwrap();
        surface.pixels_mut()[4] = 0x0012_3456;
        assert_eq!(surface.pixels(), [0, 0, 0, 0, 0x0012_3456, 0]);
        assert!(Surface::new(0, 5).is_none() && Surface::new(5, -1).is_none());
    }

    #[test]
    fn this_pc_has_monitors() {
        per_monitor();
        for monitor in monitors() {
            assert!(monitor.area.width > 0 && monitor.area.height > 0 && (1.0..=10.0).contains(&monitor.scale));
        }
    }
}
