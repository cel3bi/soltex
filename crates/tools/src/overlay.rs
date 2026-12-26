//! The picture of the zones shown while a window is dragged: a window nothing can click, over the dragged one.

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, ULW_ALPHA,
    UpdateLayeredWindow, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use crate::paint::{BRIGHT, Box2, Painter, px};
use crate::screen::{self, Surface};
use crate::zones::{Area, Shown};

const CLASS: PCWSTR = w!("SoltexWindowZones");
/// Between a zone's picture and its edge, at 100%.
const GAP: f32 = 6.0;
/// The height at the top and bottom of a zone that its round corners and its border take, at 100%.
const CORNERS: f32 = 8.0;

/// Draws the zones on a surface as large as the work area.
///
/// Zones are large and mostly plain, and the picture has to keep up with the pointer. So only their top and bottom edges
/// are really drawn, and the rows between are copies of the first one below the corners.
fn draw(painter: &Painter, surface: &mut Surface, shown: &Shown, scale: f32, accent: u32) -> Result<()> {
    surface.pixels_mut().fill(0);
    let gap = px(GAP, scale) as i32;
    let edge = px(CORNERS, scale) as i32;
    for (index, zone) in shown.zones.iter().enumerate() {
        let place = Area { x: zone.x - shown.area.x, y: zone.y - shown.area.y, ..*zone }.grown(-gap);
        let active = shown.active == Some(index);
        let plain = place.height - 2 * edge;
        if plain <= 1 {
            draw_zone(painter, surface, place, place, scale, active.then_some(accent))?;
            continue;
        }
        let top = Area { height: edge + 1, ..place };
        let bottom = Area { y: place.y + edge + plain, height: edge, ..place };
        for clip in [top, bottom] {
            draw_zone(painter, surface, place, clip, scale, active.then_some(accent))?;
        }
        let width = surface.width as usize;
        let columns = place.x.clamp(0, surface.width) as usize..(place.x + place.width).clamp(0, surface.width) as usize;
        let first = (place.y + edge) as usize;
        for row in first + 1..first + plain as usize {
            surface.pixels_mut().copy_within(first * width + columns.start..first * width + columns.end, row * width + columns.start);
        }
    }
    Ok(())
}

/// Draws one zone inside `clip`, in the accent color when a window would go there.
fn draw_zone(painter: &Painter, surface: &Surface, place: Area, clip: Area, scale: f32, accent: Option<u32>) -> Result<()> {
    painter.draw(surface, clip, scale, |pen| {
        let place = Box2::from(place);
        if let Some(accent) = accent {
            pen.fill_round(place, accent, 0.38)?;
            pen.border(place, accent, 1.0, pen.px(2.0), true)
        } else {
            pen.fill_round(place, 0x18_1818, 0.5)?;
            pen.border(place, BRIGHT, 0.35, pen.px(1.0), true)
        }
    })
}

/// The overlay window, created when it is first needed. For one thread that reads its messages.
#[derive(Default)]
pub(crate) struct Overlay {
    window: Option<HWND>,
    shown: Option<Shown>,
}

impl Overlay {
    /// Shows these zones, or nothing. False when Windows didn't allow it.
    pub fn show(&mut self, wanted: Option<&Shown>, accent: u32) -> bool {
        if self.shown.as_ref() == wanted {
            return true;
        }
        let shown = wanted.is_none_or(|wanted| self.present(wanted, accent).is_some());
        if let Some(window) = self.window {
            unsafe {
                let _ = ShowWindow(window, if wanted.is_some() && shown { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
        self.shown = wanted.cloned();
        shown
    }

    fn present(&mut self, shown: &Shown, accent: u32) -> Option<()> {
        let area = shown.area;
        let scale = screen::scale_of(unsafe { MonitorFromPoint(POINT { x: area.x, y: area.y }, MONITOR_DEFAULTTONEAREST) });
        let mut surface = Surface::new(area.width, area.height)?;
        draw(&Painter::new().ok()?, &mut surface, shown, scale, accent).ok()?;
        let window = match self.window {
            Some(window) => window,
            None => *self.window.insert(create()?),
        };
        let (place, size, start) = (POINT { x: area.x, y: area.y }, SIZE { cx: area.width, cy: area.height }, POINT::default());
        let blend =
            BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
        unsafe {
            UpdateLayeredWindow(
                window,
                None,
                Some(&place),
                Some(&size),
                Some(surface.dc()),
                Some(&start),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .ok()
    }

    /// Removes the window, for when zones are turned off.
    pub fn close(&mut self) {
        self.shown = None;
        if let Some(window) = self.window.take() {
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.close();
    }
}

unsafe extern "system" fn on_message(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wide, long) }
}

fn create() -> Option<HWND> {
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).ok()?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(on_message),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class); // fails harmlessly when it is registered already
        let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        CreateWindowExW(style, CLASS, w!("Soltex window zones"), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{DEFAULT_ACCENT, save_png};
    use crate::settings::WindowZonesLayout;
    use crate::testing::on_hidden_desktop;
    use crate::zones::zones;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};

    fn shown(layout: WindowZonesLayout, active: Option<usize>) -> Shown {
        let area = Area { x: -960, y: 40, width: 960, height: 540 };
        Shown { area, zones: zones(layout, area), active }
    }

    /// On a plain background, since only pixels of a window can be seen through.
    fn over(surface: &Surface, background: u32) -> Surface {
        let mut result = Surface::new(surface.width, surface.height).unwrap();
        for (to, from) in result.pixels_mut().iter_mut().zip(surface.pixels()) {
            let part = |shift: u32| (from >> shift & 0xFF) + (background >> shift & 0xFF) * (255 - (from >> 24)) / 255;
            *to = part(16).min(255) << 16 | part(8).min(255) << 8 | part(0).min(255);
        }
        result
    }

    #[test]
    fn the_zone_under_the_pointer_stands_out() {
        let painter = Painter::new().unwrap();
        let layouts = [
            ("columns", WindowZonesLayout::ThreeColumns, 1.0),
            ("grid", WindowZonesLayout::Grid, 1.5),
            ("wide", WindowZonesLayout::Focus, 3.0),
        ];
        for (name, layout, scale) in layouts {
            let mut surface = Surface::new(960, 540).unwrap();
            draw(&painter, &mut surface, &shown(layout, Some(1)), scale, DEFAULT_ACCENT).unwrap();
            save_png(&format!("zones-{name}-dark"), &over(&surface, 0x1E_2A3A));
            save_png(&format!("zones-{name}-light"), &over(&surface, 0xF3_F3F3));
            let zones = shown(layout, None).zones;
            let alpha = |zone: usize| {
                let (x, y) = (zones[zone].x + 960 + zones[zone].width / 2, zones[zone].y - 40 + 100);
                surface.pixels()[(y * 960 + x) as usize]
            };
            assert_eq!((alpha(0) >> 24, alpha(1) >> 24), (128, 97), "{name}");
            assert!(alpha(1) >> 16 & 0xFF > 60, "the accent shows");
            assert_eq!(surface.pixels()[0], 0, "the gaps are clear");

            // The same as when every row is drawn.
            let mut whole = Surface::new(960, 540).unwrap();
            whole.pixels_mut().fill(0);
            for (index, zone) in zones.iter().enumerate() {
                let place = Area { x: zone.x + 960, y: zone.y - 40, ..*zone }.grown(-(px(GAP, scale) as i32));
                draw_zone(&painter, &whole, place, place, scale, (index == 1).then_some(DEFAULT_ACCENT)).unwrap();
            }
            assert!(surface.pixels() == whole.pixels(), "{name}");
        }
    }

    #[test]
    fn the_window_follows_the_zones_and_goes_away() {
        on_hidden_desktop(|| {
            let mut overlay = Overlay::default();
            assert!(overlay.show(None, 0) && overlay.window.is_none(), "no window before there is something to show");
            assert!(overlay.show(Some(&shown(WindowZonesLayout::Grid, Some(2))), DEFAULT_ACCENT));
            let window = overlay.window.unwrap();
            let mut place = RECT::default();
            unsafe { GetWindowRect(window, &mut place) }.unwrap();
            assert_eq!(Area::from(place), shown(WindowZonesLayout::Grid, None).area);
            assert!(unsafe { IsWindowVisible(window) }.as_bool());
            assert!(overlay.show(None, 0) && !unsafe { IsWindowVisible(window) }.as_bool());
            overlay.close();
            assert!(!unsafe { IsWindowVisible(window) }.as_bool() && overlay.window.is_none());
        });
    }
}
