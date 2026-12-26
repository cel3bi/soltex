//! Window zones: while a window is dragged with Shift held, the zones of the screen under the pointer are shown, and
//! letting go over one fits the window to it.

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSORINFO, GUI_INMOVESIZE, GUITHREADINFO, GWL_STYLE, GetCursorInfo, GetCursorPos, GetGUIThreadInfo, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsHungAppWindow, IsZoomed, LoadCursorW, SW_RESTORE,
    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, WS_THICKFRAME,
};

use crate::settings::WindowZonesLayout;

/// A rectangle in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    /// The smallest area around both; an empty one doesn't count.
    pub(crate) fn union(self, other: Self) -> Self {
        if self.width <= 0 || self.height <= 0 {
            return other;
        }
        if other.width <= 0 || other.height <= 0 {
            return self;
        }
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self { x, y, width: right - x, height: bottom - y }
    }

    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.x < other.x + other.width && other.x < self.x + self.width && self.y < other.y + other.height && other.y < self.y + self.height
    }

    pub(crate) fn grown(self, by: i32) -> Self {
        Self { x: self.x - by, y: self.y - by, width: self.width + 2 * by, height: self.height + 2 * by }
    }

    fn part(&self, (left, right): (f64, f64), (top, bottom): (f64, f64)) -> Self {
        // Both edges are rounded, not the sizes, so neighbours always touch.
        let at = |start: i32, length: i32, share: f64| start + (f64::from(length) * share).round() as i32;
        let (x, y) = (at(self.x, self.width, left), at(self.y, self.height, top));
        Self { x, y, width: at(self.x, self.width, right) - x, height: at(self.y, self.height, bottom) - y }
    }
}

impl From<RECT> for Area {
    fn from(rect: RECT) -> Self {
        Self { x: rect.left, y: rect.top, width: rect.right - rect.left, height: rect.bottom - rect.top }
    }
}

/// The zones a layout makes of a screen's work area.
pub fn zones(layout: WindowZonesLayout, area: Area) -> Vec<Area> {
    const ALL: (f64, f64) = (0.0, 1.0);
    const FIRST: (f64, f64) = (0.0, 0.5);
    const SECOND: (f64, f64) = (0.5, 1.0);
    let columns = |edges: &[f64]| edges.windows(2).map(|pair| area.part((pair[0], pair[1]), ALL)).collect();
    match layout {
        WindowZonesLayout::Off => Vec::new(),
        WindowZonesLayout::TwoColumns => columns(&[0.0, 0.5, 1.0]),
        WindowZonesLayout::ThreeColumns => columns(&[0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0]),
        WindowZonesLayout::Focus => columns(&[0.0, 0.25, 0.75, 1.0]),
        WindowZonesLayout::Grid => {
            [(FIRST, FIRST), (SECOND, FIRST), (FIRST, SECOND), (SECOND, SECOND)].map(|(x, y)| area.part(x, y)).to_vec()
        }
    }
}

pub fn zone_at(zones: &[Area], x: i32, y: i32) -> Option<usize> {
    zones.iter().position(|zone| zone.contains(x, y))
}

/// What the overlay shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    pub area: Area,
    pub zones: Vec<Area>,
    pub active: Option<usize>,
}

/// What is true at one moment of a drag.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Moment {
    /// The window is still being dragged.
    pub moving: bool,
    pub shift: bool,
    pub pointer: Option<(i32, i32)>,
}

/// One window being dragged.
#[derive(Debug)]
pub(crate) struct Drag {
    pub window: isize,
    shown: Option<Shown>,
    /// Looks since the drag seemed over.
    over: u32,
}

/// The end of a drag is announced a little after it happened. This many looks without the announcement mean it will never
/// come, as when the dragged program was ended.
const PATIENCE: u32 = 10;

impl Drag {
    pub fn new(window: isize) -> Self {
        Self { window, shown: None, over: 0 }
    }

    pub fn shown(&self) -> Option<&Shown> {
        self.shown.as_ref()
    }

    /// Looks again. False when the drag is over without having been announced.
    pub fn track(&mut self, layout: WindowZonesLayout, now: Moment, work_area: impl Fn(i32, i32) -> Area) -> bool {
        if !now.moving {
            // What was shown last still counts: Shift may go up with the button.
            self.over += 1;
            return self.over < PATIENCE;
        }
        self.over = 0;
        self.shown = now.pointer.filter(|_| now.shift).map(|(x, y)| {
            let area = work_area(x, y);
            let zones = zones(layout, area);
            Shown { area, active: zone_at(&zones, x, y), zones }
        });
        true
    }

    /// The zone the window was dropped on.
    pub fn target(&self) -> Option<Area> {
        let shown = self.shown.as_ref()?;
        shown.zones.get(shown.active?).copied()
    }
}

pub(crate) fn moment(window: HWND) -> Moment {
    let mut point = POINT::default();
    let mut thread = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe {
        let owner = GetWindowThreadProcessId(window, None);
        Moment {
            moving: owner != 0 && GetGUIThreadInfo(owner, &mut thread).is_ok() && thread.flags.contains(GUI_INMOVESIZE),
            // The physical state: this thread gets no keyboard input while another app moves its window.
            shift: GetAsyncKeyState(i32::from(VK_SHIFT.0)) < 0,
            pointer: GetCursorPos(&mut point).is_ok().then_some((point.x, point.y)),
        }
    }
}

/// The pointer is a resize arrow: the window's edge is being dragged, not the window.
pub(crate) fn resizing() -> bool {
    let mut cursor = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe {
        GetCursorInfo(&mut cursor).is_ok()
            && [IDC_SIZEWE, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZENESW]
                .into_iter()
                .any(|arrow| LoadCursorW(None, arrow).is_ok_and(|arrow| arrow == cursor.hCursor))
    }
}

pub(crate) fn work_area_at(x: i32, y: i32) -> Area {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let found = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool();
    if found { info.rcWork.into() } else { Area { x: 0, y: 0, width: 1920, height: 1080 } }
}

/// The window's rectangle, and what is visible of it: Windows adds invisible borders for resizing.
pub(crate) fn frame_of(window: HWND) -> Option<(RECT, RECT)> {
    let (mut outer, mut frame) = (RECT::default(), RECT::default());
    unsafe {
        GetWindowRect(window, &mut outer).ok()?;
        let size = size_of::<RECT>() as u32;
        let known = DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut frame).cast(), size).is_ok();
        Some((outer, if known && frame.right > frame.left { frame } else { outer }))
    }
}

/// Fits the window's visible frame to `target`, or centers a window that has a fixed size. Waits for the window's program,
/// so call it from a thread nothing else needs. An error is a sentence for the person.
pub(crate) fn fit(window: HWND, target: Area) -> Result<(), &'static str> {
    const FAILED: &str = "The window could not be moved to the zone.";
    unsafe {
        if IsHungAppWindow(window).as_bool() {
            return Err("That app is not responding, so its window was not moved.");
        }
        if IsZoomed(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        let sizable = GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0;
        // A second time when the first took the window to a screen with another scale, where it changes its own size.
        for _ in 0..2 {
            let (outer, frame) = frame_of(window).ok_or(FAILED)?;
            let wanted = if sizable { target } else { centered(frame.into(), target) };
            if Area::from(frame) == wanted {
                break;
            }
            let (left, top) = (frame.left - outer.left, frame.top - outer.top);
            let width = wanted.width + left + (outer.right - frame.right);
            let height = wanted.height + top + (outer.bottom - frame.bottom);
            let moved = SetWindowPos(window, None, wanted.x - left, wanted.y - top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
            if let Err(error) = moved {
                let refused = error.code() == ERROR_ACCESS_DENIED.to_hresult();
                return Err(if refused { "That app runs as administrator, so its window can't be moved." } else { FAILED });
            }
        }
    }
    Ok(())
}

fn centered(frame: Area, target: Area) -> Area {
    // The title bar stays in reach when the window is larger than the zone.
    let middle = |start: i32, room: i32, length: i32| start + ((room - length) / 2).max(0);
    Area { x: middle(target.x, target.width, frame.width), y: middle(target.y, target.height, frame.height), ..frame }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    const SCREEN: Area = Area { x: 100, y: 50, width: 1000, height: 800 };

    fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
        Area { x, y, width, height }
    }

    #[test]
    fn layouts_split_the_work_area() {
        assert_eq!(zones(WindowZonesLayout::TwoColumns, SCREEN), [area(100, 50, 500, 800), area(600, 50, 500, 800)]);
        assert_eq!(zones(WindowZonesLayout::Focus, SCREEN)[1], area(350, 50, 500, 800));
        assert_eq!(zones(WindowZonesLayout::Grid, SCREEN)[3], area(600, 450, 500, 400));
        assert!(zones(WindowZonesLayout::Off, SCREEN).is_empty());
        let focus = zones(WindowZonesLayout::Focus, SCREEN);
        assert_eq!((zone_at(&focus, 360, 60), zone_at(&focus, 99, 60)), (Some(1), None));
    }

    #[test]
    fn areas_combine() {
        assert_eq!(area(0, 0, 10, 10).union(area(20, 5, 5, 20)), area(0, 0, 25, 25));
        assert_eq!((Area::default().union(SCREEN), SCREEN.union(Area::default())), (SCREEN, SCREEN));
        assert!(area(0, 0, 10, 10).overlaps(&area(9, 9, 5, 5)) && !area(0, 0, 10, 10).overlaps(&area(10, 0, 5, 5)));
        assert_eq!(area(5, 5, 2, 2).grown(3), area(2, 2, 8, 8));
    }

    #[test]
    fn zones_leave_no_gaps() {
        for layout in WindowZonesLayout::ALL.into_iter().skip(1) {
            for width in 997..1003 {
                let screen = area(-1920, 7, width, 1033);
                let zones = zones(layout, screen);
                assert_eq!(zones.iter().map(|z| z.width * z.height).sum::<i32>(), width * 1033, "{layout:?} {width}");
                assert!(zones.iter().all(|z| screen.contains(z.x, z.y) && screen.contains(z.x + z.width - 1, z.y + z.height - 1)));
            }
        }
    }

    fn at(shift: bool, x: i32) -> Moment {
        Moment { moving: true, shift, pointer: Some((x, 100)) }
    }

    #[test]
    fn a_window_goes_where_the_zones_showed_it_would() {
        let mut drag = Drag::new(1);
        let mut look = |now| drag.track(WindowZonesLayout::TwoColumns, now, |_, _| SCREEN).then(|| drag.target());
        assert_eq!(look(at(false, 700)), Some(None), "nothing without Shift");
        assert_eq!(look(at(true, 700)), Some(Some(area(600, 50, 500, 800))));
        assert_eq!(look(at(true, 200)), Some(Some(area(100, 50, 500, 800))));
        assert_eq!(look(at(true, 5000)), Some(None));
        look(at(true, 200));
        // The button and Shift went up together, and the look came before the announcement.
        let over = Moment { moving: false, shift: false, pointer: Some((700, 100)) };
        assert_eq!(look(over), Some(Some(area(100, 50, 500, 800))));
        assert_eq!((0..PATIENCE).filter_map(|_| look(over)).count() as u32, PATIENCE - 2, "a drag nobody ends is given up");
        assert_eq!(look(at(false, 200)), Some(None));
    }

    #[test]
    fn a_real_window_fits_its_visible_frame_to_the_zone() {
        testing::on_hidden_desktop(|| {
            let sizable = testing::window(true);
            let zone = area(40, 30, 640, 480);
            fit(sizable.0, zone).unwrap();
            assert_eq!(Area::from(frame_of(sizable.0).unwrap().1), zone);
            let fixed = testing::window(false);
            let before = Area::from(frame_of(fixed.0).unwrap().1);
            fit(fixed.0, zone).unwrap();
            let after = Area::from(frame_of(fixed.0).unwrap().1);
            assert_eq!((after.width, after.height), (before.width, before.height), "a dialog keeps its size");
            assert_eq!(after, centered(before, zone));
            assert!((after.x + after.width / 2 - 360).abs() <= 1 && (after.y + after.height / 2 - 270).abs() <= 1);
        });
    }

    #[test]
    fn a_window_that_is_gone_is_no_error_to_hide() {
        assert!(fit(HWND(0x7FFF_FFF0 as *mut _), SCREEN).is_err());
        assert!(!moment(HWND(0x7FFF_FFF0 as *mut _)).moving);
        assert_eq!(centered(area(0, 0, 900, 100), area(10, 20, 500, 400)), area(10, 170, 900, 100));
    }
}
