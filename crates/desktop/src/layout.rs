//! Where things go: boxes on the displays, snapping, and the items inside a box. Plain arithmetic, no Windows calls.
//!
//! Saved places are device-independent pixels, measured from the main display's corner at the scale of the display the
//! box is on. Windows are placed in real pixels ([`Pixels`]).

use std::ops::Range;

use crate::model::{DEFAULT_HEIGHT, DEFAULT_WIDTH, DesktopSettings, MINIMUM_HEIGHT, MINIMUM_WIDTH};

/// A rectangle on the screens, in real pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Pixels {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Pixels {
    pub const fn new(left: i32, top: i32, width: i32, height: i32) -> Self {
        Self { left, top, right: left + width, bottom: top + height }
    }
    pub const fn width(&self) -> i32 {
        self.right - self.left
    }
    pub const fn height(&self) -> i32 {
        self.bottom - self.top
    }
    #[must_use]
    pub const fn at(&self, left: i32, top: i32) -> Self {
        Self::new(left, top, self.width(), self.height())
    }
    fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }
    pub(crate) fn contains(&self, (x, y): (i32, i32)) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    /// Pixels in both.
    fn shared(&self, other: &Self) -> i64 {
        let width = self.right.min(other.right) - self.left.max(other.left);
        let height = self.bottom.min(other.bottom) - self.top.max(other.top);
        i64::from(width.max(0)) * i64::from(height.max(0))
    }
    fn distance(&self, (x, y): (i32, i32)) -> i64 {
        let dx = i64::from((self.left - x).max(x - self.right + 1).max(0));
        let dy = i64::from((self.top - y).max(y - self.bottom + 1).max(0));
        dx * dx + dy * dy
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    pub bounds: Pixels,
    /// Without the taskbar.
    pub work: Pixels,
    /// 1.5 for 150%.
    pub scale: f64,
    pub primary: bool,
}

/// A place and size as saved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Saved {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub scale: Option<f64>,
}

/// Where a box really goes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Placed {
    pub rect: Pixels,
    pub scale: f64,
}

fn round(value: f64) -> i32 {
    value.round().clamp(-1e8, 1e8) as i32
}

/// A size in real pixels, never empty.
pub(crate) fn pixel_size(width: f64, height: f64, scale: f64) -> (i32, i32) {
    (round(width * scale).max(1), round(height * scale).max(1))
}

/// The display a point is on, or else the nearest one.
pub(crate) fn display_at(displays: &[Display], point: (i32, i32)) -> Option<&Display> {
    displays.iter().min_by_key(|display| (display.bounds.distance(point), !display.primary))
}

/// Finds the display a box was put on and its place there. A box whose display is gone, or that would be more than half
/// off the screens, comes to the nearest edge of the nearest display; the saved place stays as it is, so the box goes
/// back when the display returns.
pub(crate) fn place(saved: &Saved, displays: &[Display]) -> Placed {
    let on = |display: &Display| {
        let (width, height) = pixel_size(saved.width, saved.height, display.scale);
        Pixels::new(round(saved.left * display.scale), round(saved.top * display.scale), width, height)
    };
    let known = |display: &Display| saved.scale.is_some_and(|scale| (scale - display.scale).abs() < 0.01);
    let Some(display) = displays.iter().min_by_key(|display| {
        let away = display.bounds.distance(on(display).center());
        (away, !known(display), !display.primary)
    }) else {
        let scale = saved.scale.unwrap_or(1.0);
        let (width, height) = pixel_size(saved.width, saved.height, scale);
        return Placed { rect: Pixels::new(round(saved.left * scale), round(saved.top * scale), width, height), scale };
    };
    let rect = on(display);
    let rect = if mostly_visible(&rect, displays) { rect } else { within(&rect, &display.work) };
    Placed { rect, scale: display.scale }
}

/// The saved form of a box's corner: `(left, top)` in device-independent pixels.
pub(crate) fn saved_corner(placed: &Placed) -> (f64, f64) {
    (f64::from(placed.rect.left) / placed.scale, f64::from(placed.rect.top) / placed.scale)
}

/// Whether at least half of `rect` lies on the displays' work areas.
pub(crate) fn mostly_visible(rect: &Pixels, displays: &[Display]) -> bool {
    let area = i64::from(rect.width().max(0)) * i64::from(rect.height().max(0));
    displays.iter().map(|display| rect.shared(&display.work)).sum::<i64>() * 2 >= area
}

/// The nearest place that keeps `rect` inside `work`. One that is too large lines up with its left and top edges.
pub(crate) fn within(rect: &Pixels, work: &Pixels) -> Pixels {
    rect.at(rect.left.min(work.right - rect.width()).max(work.left), rect.top.min(work.bottom - rect.height()).max(work.top))
}

/// Which edges a resize moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Edges {
    pub left: bool,
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
}

impl Edges {
    pub fn any(self) -> bool {
        self.left || self.top || self.right || self.bottom
    }
}

/// What a moved box lines up with: the edges of its display, a margin inside them, and the other boxes, side by side
/// with a small gap or edge to edge.
pub(crate) struct Snap<'a> {
    pub others: &'a [Pixels],
    pub work: Pixels,
    pub scale: f64,
}

impl Snap<'_> {
    const REACH: f64 = 8.0;
    const GAP: f64 = 8.0;
    /// Where new groups start.
    const MARGIN: f64 = 24.0;

    /// The smallest step that puts an edge on a line, for one axis. `near` and `far` say which edges may move.
    fn step(&self, rect: &Pixels, vertical: bool, near: bool, far: bool) -> i32 {
        let along = |r: &Pixels| if vertical { (r.top, r.bottom) } else { (r.left, r.right) };
        let across = |r: &Pixels| if vertical { (r.left, r.right) } else { (r.top, r.bottom) };
        let (reach, gap, margin) = (round(Self::REACH * self.scale), round(Self::GAP * self.scale), round(Self::MARGIN * self.scale));
        let (start, end) = along(rect);
        let (first, last) = along(&self.work);
        let mut near_lines = vec![first, first + margin];
        let mut far_lines = vec![last, last - margin];
        for other in self.others {
            let (other_start, other_end) = along(other);
            near_lines.push(other_start);
            far_lines.push(other_end);
            // Side by side only counts for boxes that are beside each other.
            let ((a, b), (c, d)) = (across(rect), across(other));
            if a < d + gap && c < b + gap {
                near_lines.push(other_end + gap);
                far_lines.push(other_start - gap);
            }
        }
        let steps =
            near_lines.iter().filter(|_| near).map(|line| line - start).chain(far_lines.iter().filter(|_| far).map(|line| line - end));
        steps.filter(|step| step.abs() <= reach).min_by_key(|step| step.abs()).unwrap_or(0)
    }

    pub fn moved(&self, rect: &Pixels) -> Pixels {
        rect.at(rect.left + self.step(rect, false, true, true), rect.top + self.step(rect, true, true, true))
    }

    pub fn resized(&self, rect: &Pixels, edges: Edges) -> Pixels {
        let x = self.step(rect, false, edges.left, edges.right);
        let y = self.step(rect, true, edges.top, edges.bottom);
        Pixels {
            left: rect.left + if edges.left { x } else { 0 },
            top: rect.top + if edges.top { y } else { 0 },
            right: rect.right + if edges.right { x } else { 0 },
            bottom: rect.bottom + if edges.bottom { y } else { 0 },
        }
    }
}

/// `start` with the chosen edges moved by `(dx, dy)`, never smaller than a group may be.
pub(crate) fn resize(start: &Pixels, edges: Edges, (dx, dy): (i32, i32), scale: f64) -> Pixels {
    let mut rect = *start;
    if edges.left {
        rect.left += dx;
    }
    if edges.right {
        rect.right += dx;
    }
    if edges.top {
        rect.top += dy;
    }
    if edges.bottom {
        rect.bottom += dy;
    }
    at_least(rect, edges, scale)
}

/// Gives back the room a resize took too much of, on the side that moved.
pub(crate) fn at_least(mut rect: Pixels, edges: Edges, scale: f64) -> Pixels {
    let (width, height) = pixel_size(MINIMUM_WIDTH, MINIMUM_HEIGHT, scale);
    if rect.width() < width {
        if edges.left { rect.left = rect.right - width } else { rect.right = rect.left + width }
    }
    if rect.height() < height {
        if edges.top { rect.top = rect.bottom - height } else { rect.bottom = rect.top + height }
    }
    rect
}

/// Room for a new box in the main display's work area: `(left, top, scale)` in device-independent pixels.
pub(crate) type Spot = (f64, f64, f64);

fn main_display(displays: &[Display]) -> (f64, f64, f64, f64, f64) {
    let display = displays.iter().find(|display| display.primary).or(displays.first());
    display.map_or((0.0, 0.0, 1920.0, 1040.0, 1.0), |d| {
        let dip = |value: i32| f64::from(value) / d.scale;
        (dip(d.work.left), dip(d.work.top), dip(d.work.right), dip(d.work.bottom), d.scale)
    })
}

/// About as large as a widget gets.
const WIDGET: (f64, f64) = (240.0, 130.0);

fn taken(settings: &DesktopSettings, left: f64, top: f64, (width, height): (f64, f64)) -> bool {
    let groups = settings.groups.iter().map(|group| (group.left, group.top, group.width, group.height));
    let widgets = settings.widgets.iter().map(|widget| (widget.left, widget.top, WIDGET.0, WIDGET.1));
    groups.chain(widgets).any(|(x, y, w, h)| left < x + w && x < left + width && top < y + h && y < top + height)
}

/// Where a new group goes: the first free place in rows of up to four from the top left, three rows down.
pub(crate) fn group_spot(settings: &DesktopSettings, displays: &[Display]) -> Spot {
    let (left, top, right, bottom, scale) = main_display(displays);
    let columns = (((right - left - 24.0) / 300.0) as usize).clamp(1, 4);
    let rows = (((bottom - top - 24.0) / 260.0) as usize).clamp(1, 3);
    let spot = |index: usize| (left + 24.0 + (index % columns) as f64 * 300.0, top + 24.0 + (index / columns % rows) as f64 * 260.0);
    let free = (0..columns * rows).find(|index| {
        let (x, y) = spot(*index);
        !taken(settings, x, y, (DEFAULT_WIDTH, DEFAULT_HEIGHT))
    });
    let (x, y) = spot(free.unwrap_or(settings.groups.len()));
    (x, y, scale)
}

/// Where a new widget goes: the first free place down the right edge.
pub(crate) fn widget_spot(settings: &DesktopSettings, displays: &[Display]) -> Spot {
    let (_, top, right, bottom, scale) = main_display(displays);
    let rows = (((bottom - top - 24.0) / 150.0) as usize).max(1);
    let spot = |index: usize| (right - 260.0, top + 24.0 + (index % rows) as f64 * 150.0);
    let free = (0..rows).find(|index| {
        let (x, y) = spot(*index);
        !taken(settings, x, y, WIDGET)
    });
    let (x, y) = spot(free.unwrap_or(settings.widgets.len()));
    (x, y, scale)
}

/// A rectangle inside a box, in device-independent pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Area {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Area {
    pub const fn new(left: f32, top: f32, width: f32, height: f32) -> Self {
        Self { left, top, right: left + width, bottom: top + height }
    }
    pub fn width(&self) -> f32 {
        self.right - self.left
    }
    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    #[must_use]
    pub fn inset(&self, by: f32) -> Self {
        Self { left: self.left + by, top: self.top + by, right: self.right - by, bottom: self.bottom - by }
    }
}

/// A rolled up group is its header.
pub(crate) const HEADER: f32 = 34.0;
const SIDE: f32 = 6.0;
const FOOT: f32 = 8.0;
/// Narrowest cell; a row shares out what is left over.
const CELL: f32 = 80.0;
pub(crate) const CELL_HEIGHT: f32 = 78.0;
/// A line under the items, such as "Only the first 200 are shown".
const NOTE: f32 = 28.0;
/// How far from an edge the pointer resizes.
const GRIP: f32 = 7.0;
/// Where the pointer reaches the scroll bar.
const BAR: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    Header,
    Item(usize),
    /// The part of the scroll bar that moves.
    Thumb,
    /// The scroll bar above (`true`) or below its thumb.
    Bar(bool),
    Edge(Edges),
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

/// A group's inside: the header and a grid of items that scrolls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Grid {
    pub width: f32,
    pub height: f32,
    pub count: usize,
    pub rolled: bool,
    /// Whether a line of text follows the items.
    pub note: bool,
    pub scroll: f32,
}

impl Grid {
    pub fn header(&self) -> Area {
        Area::new(0.0, 0.0, self.width, HEADER)
    }

    /// The part items show in.
    pub fn view(&self) -> Area {
        Area { left: 1.0, top: HEADER, right: self.width - 1.0, bottom: if self.rolled { HEADER } else { (self.height - 1.0).max(HEADER) } }
    }

    pub fn columns(&self) -> usize {
        (((self.width - 2.0 * SIDE) / CELL) as usize).max(1)
    }

    fn content(&self) -> f32 {
        self.count.div_ceil(self.columns()) as f32 * CELL_HEIGHT + if self.note { NOTE } else { 0.0 } + FOOT
    }

    pub fn furthest(&self) -> f32 {
        (self.content() - self.view().height()).max(0.0)
    }

    #[must_use]
    pub fn scrolled(mut self, to: f32) -> Self {
        self.scroll = to.clamp(0.0, self.furthest());
        self
    }

    /// Where an item is now; it may be out of view.
    pub fn cell(&self, index: usize) -> Area {
        let columns = self.columns();
        let width = (self.width - 2.0 * SIDE) / columns as f32;
        let (row, column) = (index / columns, index % columns);
        Area::new(SIDE + column as f32 * width, HEADER + row as f32 * CELL_HEIGHT - self.scroll, width, CELL_HEIGHT)
    }

    pub fn note_line(&self) -> Area {
        let rows = self.count.div_ceil(self.columns()) as f32;
        Area::new(SIDE, HEADER + rows * CELL_HEIGHT - self.scroll, self.width - 2.0 * SIDE, NOTE)
    }

    /// Items at least partly in view.
    pub fn visible(&self) -> Range<usize> {
        if self.rolled || self.view().height() <= 0.0 {
            return 0..0;
        }
        let first = (self.scroll / CELL_HEIGHT) as usize * self.columns();
        let last = ((self.scroll + self.view().height()) / CELL_HEIGHT).ceil() as usize * self.columns();
        first.min(self.count)..last.min(self.count)
    }

    pub fn thumb(&self) -> Option<Area> {
        let furthest = self.furthest();
        if self.rolled || furthest <= 0.0 {
            return None;
        }
        let track = self.track();
        let length = (track.height() * self.view().height() / self.content()).max(24.0).min(track.height());
        let top = track.top + (track.height() - length) * (self.scroll / furthest);
        Some(Area::new(track.left, top, track.width(), length))
    }

    fn track(&self) -> Area {
        let view = self.view();
        Area { left: view.right - BAR, top: view.top + 2.0, right: view.right, bottom: view.bottom - 4.0 }
    }

    /// Where the grid scrolls to when its thumb is dragged by `by` from where it was at `from`.
    pub fn dragged(&self, from: f32, by: f32) -> f32 {
        let room = self.track().height() - self.thumb().map_or(0.0, |thumb| thumb.height());
        if room <= 0.0 { from } else { (from + by / room * self.furthest()).clamp(0.0, self.furthest()) }
    }

    pub fn hit(&self, x: f32, y: f32, arranging: bool) -> Hit {
        if arranging {
            let edges = Edges {
                left: x < GRIP,
                right: x >= self.width - GRIP,
                top: !self.rolled && y < GRIP / 2.0,
                bottom: !self.rolled && y >= self.height - GRIP,
            };
            // The corner is easier to catch than the edges.
            let corner = !self.rolled && x >= self.width - 2.0 * GRIP && y >= self.height - 2.0 * GRIP;
            let edges = if corner { Edges { right: true, bottom: true, ..Edges::default() } } else { edges };
            if edges.any() {
                return Hit::Edge(edges);
            }
        }
        if y < HEADER {
            return Hit::Header;
        }
        if let Some(thumb) = self.thumb().filter(|thumb| x >= thumb.left) {
            return if thumb.contains(x, y) { Hit::Thumb } else { Hit::Bar(y < thumb.top) };
        }
        self.visible().find(|index| self.cell(*index).contains(x, y)).map_or(Hit::Empty, Hit::Item)
    }

    /// The scroll position that brings an item fully into view.
    pub fn reveal(&self, index: usize) -> f32 {
        let (cell, view) = (self.cell(index), self.view());
        let up = (cell.top - view.top).min(0.0);
        let down = (cell.bottom + FOOT - view.bottom).max(0.0);
        (self.scroll + if up < 0.0 { up } else { down }).clamp(0.0, self.furthest())
    }

    /// The item the keyboard moves to; `None` means the header.
    pub fn step(&self, from: Option<usize>, step: Step) -> Option<usize> {
        let last = self.count.checked_sub(1)?;
        let columns = self.columns();
        let page = ((self.view().height() / CELL_HEIGHT) as usize).max(1) * columns;
        let Some(from) = from else {
            return match step {
                Step::Down | Step::Right | Step::PageDown | Step::First => Some(0),
                Step::Last => Some(last),
                Step::Left | Step::Up | Step::PageUp => None,
            };
        };
        match step {
            Step::Left => Some(from.saturating_sub(1)),
            Step::Right => Some((from + 1).min(last)),
            Step::Up => from.checked_sub(columns),
            // From above a short last row, down goes to its end.
            Step::Down if from + columns > last => Some(if from / columns < last / columns { last } else { from }),
            Step::Down => Some(from + columns),
            Step::PageUp => Some(if from >= page { from - page } else { from % columns }),
            Step::PageDown => Some((from + page).min(last)),
            Step::First => Some(0),
            Step::Last => Some(last),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DesktopGroup, DesktopGroups, DesktopWidget, DesktopWidgetKind, DesktopWidgets, tests::group};

    fn display(left: i32, top: i32, width: i32, height: i32, scale: f64) -> Display {
        let bounds = Pixels::new(left, top, width, height);
        Display { bounds, work: Pixels { bottom: bounds.bottom - round(40.0 * scale), ..bounds }, scale, primary: left == 0 && top == 0 }
    }

    fn saved(left: f64, top: f64) -> Saved {
        Saved { left, top, width: 280.0, height: 220.0, scale: None }
    }

    #[test]
    fn boxes_stay_on_screen() {
        let screen = [display(0, 0, 1920, 1080, 1.0)];
        let rect = |left, top, width| Pixels::new(left, top, width, 220);
        assert!(mostly_visible(&Pixels::new(100, 100, 300, 200), &screen));
        assert!(!mostly_visible(&rect(2300, 100, 280), &screen), "on an unplugged display");
        assert!(!mostly_visible(&rect(1800, 100, 280), &screen), "less than half");
        assert!(mostly_visible(&rect(1700, 100, 280), &screen), "more than half is left alone");
        let work = Pixels::new(0, 0, 1920, 1040);
        assert_eq!(within(&rect(2300, 100, 280), &work), rect(1640, 100, 280));
        assert_eq!(within(&rect(-500, -50, 280), &work), rect(0, 0, 280));
        assert_eq!(within(&rect(100, 100, 3000), &work), rect(0, 100, 3000), "wider than the screen");
    }

    #[test]
    fn saved_places_use_the_scale_of_their_display() {
        let screens = [display(0, 0, 3840, 2160, 2.0), display(3840, 0, 1920, 1080, 1.0)];
        assert_eq!(place(&saved(24.0, 24.0), &screens), Placed { rect: Pixels::new(48, 48, 560, 440), scale: 2.0 });
        assert_eq!(place(&saved(3900.0, 100.0), &screens), Placed { rect: Pixels::new(3900, 100, 280, 220), scale: 1.0 });
        // The second display is gone: the nearest edge of what is left.
        assert_eq!(place(&saved(3900.0, 100.0), &screens[..1]), Placed { rect: Pixels::new(3280, 200, 560, 440), scale: 2.0 });
        // And no display at all, for a moment while they change.
        assert_eq!(place(&saved(10.0, 10.0), &[]).rect, Pixels::new(10, 10, 280, 220));
    }

    #[test]
    fn a_place_two_displays_share_goes_back_where_it_was_put() {
        // At 200% the right display starts at 960 in its own measure, inside the left one's 0 to 1920.
        let screens = [display(0, 0, 1920, 1080, 1.0), display(1920, 0, 3840, 2160, 2.0)];
        assert_eq!(place(&saved(1000.0, 100.0), &screens).scale, 1.0, "without a hint, the main display");
        let there = Saved { scale: Some(2.0), ..saved(1000.0, 100.0) };
        assert_eq!(place(&there, &screens), Placed { rect: Pixels::new(2000, 200, 560, 440), scale: 2.0 });

        // Whatever is put down comes back to the same pixels.
        let screens = [
            display(0, 0, 1920, 1080, 1.0),
            display(1920, -300, 3840, 2160, 1.5),
            display(-2560, 200, 2560, 1440, 1.25),
            display(300, 1080, 3000, 2000, 2.0),
        ];
        let mut tried = 0;
        for left in (-2500..5000).step_by(97) {
            for top in (-300..3000).step_by(89) {
                let Some(on) = screens.iter().find(|screen| {
                    let (width, height) = pixel_size(280.0, 220.0, screen.scale);
                    screen.bounds.contains(Pixels::new(left, top, width, height).center())
                }) else {
                    continue;
                };
                let (width, height) = pixel_size(280.0, 220.0, on.scale);
                let put = Placed { rect: Pixels::new(left, top, width, height), scale: on.scale };
                if !mostly_visible(&put.rect, &screens) {
                    continue;
                }
                let (x, y) = saved_corner(&put);
                assert_eq!(place(&Saved { scale: Some(on.scale), ..saved(x, y) }, &screens), put);
                tried += 1;
            }
        }
        assert!(tried > 1000, "{tried}");
    }

    #[test]
    fn a_new_scale_keeps_the_place_on_its_display() {
        let at = Saved { scale: Some(1.0), ..saved(100.0, 50.0) };
        assert_eq!(place(&at, &[display(0, 0, 1920, 1080, 1.5)]), Placed { rect: Pixels::new(150, 75, 420, 330), scale: 1.5 });
    }

    #[test]
    fn moving_lines_up_with_edges_and_other_boxes() {
        let others = [Pixels::new(300, 100, 280, 220)];
        let snap = Snap { others: &others, work: Pixels::new(0, 0, 1920, 1040), scale: 1.0 };
        let at = |left, top| {
            let moved = snap.moved(&Pixels::new(left, top, 280, 220));
            (moved.left, moved.top)
        };
        assert_eq!(at(5, 700), (0, 700), "the display's edge");
        assert_eq!(at(20, 1040 - 220 - 20), (24, 1040 - 220 - 24), "the margin inside it");
        assert_eq!(at(585, 104), (588, 100), "beside another box, with a gap, tops level");
        assert_eq!(at(7, 200), (12, 200), "before it: the nearer of the gap and the edge");
        assert_eq!(at(296, 330), (300, 328), "below it");
        assert_eq!(at(585, 700), (585, 700), "not beside it, so only its edges count");
        assert_eq!(at(900, 500), (900, 500), "out of reach");
        // Twice the scale, twice the reach.
        let snap = Snap { others: &[], scale: 2.0, ..snap };
        assert_eq!(snap.moved(&Pixels::new(15, 700, 560, 220)).left, 0);
    }

    #[test]
    fn resizing_moves_only_its_edges_and_keeps_a_least_size() {
        let start = Pixels::new(100, 100, 280, 220);
        let corner = Edges { right: true, bottom: true, ..Edges::default() };
        assert_eq!(resize(&start, corner, (50, -20), 1.0), Pixels::new(100, 100, 330, 200));
        assert_eq!(resize(&start, corner, (-500, -500), 1.0), Pixels::new(100, 100, 180, 120));
        let left = Edges { left: true, ..Edges::default() };
        assert_eq!(resize(&start, left, (500, 9), 1.0), Pixels::new(200, 100, 180, 220), "the right edge stays");
        assert_eq!(resize(&start, corner, (0, 0), 2.0).width(), 360, "the least size follows the scale");
        let others = [Pixels::new(500, 0, 100, 150)];
        let snap = Snap { others: &others, work: Pixels::new(0, 0, 1920, 1040), scale: 1.0 };
        assert_eq!(snap.resized(&Pixels::new(100, 100, 397, 220), corner), Pixels::new(100, 100, 392, 220));
        assert_eq!(snap.resized(&Pixels::new(100, 100, 397, 220), left), Pixels::new(100, 100, 397, 220), "the right edge isn't moving");
    }

    #[test]
    fn new_boxes_take_the_first_free_place() {
        let screens = [display(0, 0, 1920, 1080, 1.0)];
        let mut s = DesktopSettings::default();
        assert_eq!(group_spot(&s, &screens), (24.0, 24.0, 1.0));
        s.groups = DesktopGroups(vec![group("a"), DesktopGroup { left: 324.0, ..group("b") }, DesktopGroup { left: 624.0, ..group("c") }]);
        assert_eq!(group_spot(&s, &screens), (924.0, 24.0, 1.0));
        // Not on top of the last group once an earlier one is gone.
        s.groups.0.remove(1);
        assert_eq!(group_spot(&s, &screens), (324.0, 24.0, 1.0));
        // A small display has fewer columns, and its places are measured at its scale.
        assert_eq!(group_spot(&s, &[display(0, 0, 1280, 1400, 2.0)]), (324.0, 24.0, 2.0));

        assert_eq!(widget_spot(&s, &screens), (1660.0, 24.0, 1.0));
        s.widgets = DesktopWidgets(vec![DesktopWidget { kind: DesktopWidgetKind::Clock, left: 1660.0, top: 24.0, scale: None }]);
        assert_eq!(widget_spot(&s, &screens), (1660.0, 174.0, 1.0));
        s.widgets.0[0].top = 174.0;
        assert_eq!(widget_spot(&s, &screens), (1660.0, 24.0, 1.0));
        assert_eq!(widget_spot(&s, &[]).2, 1.0);
    }

    fn grid(count: usize) -> Grid {
        Grid { width: 280.0, height: 220.0, count, ..Default::default() }
    }

    #[test]
    fn items_fill_rows_and_scroll() {
        let g = grid(10);
        assert_eq!(g.columns(), 3);
        assert_eq!((g.cell(0).left, g.cell(0).top, g.cell(4).top), (6.0, HEADER, HEADER + CELL_HEIGHT));
        assert!((g.cell(2).right - 274.0).abs() < 0.01, "a row fills the width");
        assert_eq!(g.visible(), 0..9);
        assert_eq!(g.furthest(), 4.0 * CELL_HEIGHT + 8.0 - 185.0);
        let end = g.scrolled(9999.0);
        assert_eq!(end.scroll, g.furthest());
        assert_eq!(end.visible(), 3..10);
        assert_eq!(grid(3).furthest(), 0.0);
        assert_eq!(grid(3).thumb(), None);
        let thumb = end.thumb().unwrap();
        assert!((thumb.bottom - (219.0 - 4.0)).abs() < 0.01 && thumb.height() >= 24.0);
        assert!((g.dragged(0.0, 1000.0) - g.furthest()).abs() < 0.01 && g.dragged(50.0, -1000.0) == 0.0);
        let rolled = Grid { rolled: true, height: HEADER, ..g };
        assert_eq!((rolled.visible(), rolled.thumb()), (0..0, None));
        assert_eq!(Grid { width: 10.0, ..g }.columns(), 1);
    }

    #[test]
    fn the_pointer_finds_what_is_under_it() {
        let g = grid(10);
        assert_eq!(g.hit(100.0, 10.0, false), Hit::Header);
        assert_eq!(g.hit(10.0, 40.0, false), Hit::Item(0));
        assert_eq!(g.hit(100.0, 40.0 + CELL_HEIGHT, false), Hit::Item(4));
        assert_eq!(g.scrolled(CELL_HEIGHT).hit(10.0, 40.0, false), Hit::Item(3));
        assert_eq!(g.hit(275.0, 40.0, false), Hit::Thumb);
        assert_eq!(g.hit(275.0, 210.0, false), Hit::Bar(false));
        assert_eq!(grid(1).hit(200.0, 40.0, false), Hit::Empty);
        assert_eq!(g.hit(2.0, 100.0, false), Hit::Empty, "edges resize only while arranging");
        assert_eq!(g.hit(2.0, 100.0, true), Hit::Edge(Edges { left: true, ..Edges::default() }));
        let corner = Hit::Edge(Edges { right: true, bottom: true, ..Edges::default() });
        assert_eq!((g.hit(270.0, 210.0, true), g.hit(279.0, 219.0, true)), (corner, corner));
        assert_eq!(g.hit(100.0, 10.0, true), Hit::Header);
        let rolled = Grid { rolled: true, height: HEADER, ..g };
        assert_eq!(rolled.hit(100.0, 33.0, true), Hit::Header, "a rolled up group keeps its height");
    }

    #[test]
    fn the_keyboard_moves_through_the_items() {
        let g = grid(8);
        assert_eq!(g.step(None, Step::Down), Some(0));
        assert_eq!(g.step(None, Step::Up), None);
        assert_eq!(g.step(Some(0), Step::Left), Some(0));
        assert_eq!(g.step(Some(1), Step::Up), None, "above the first row is the header");
        assert_eq!(g.step(Some(1), Step::Down), Some(4));
        assert_eq!(g.step(Some(5), Step::Down), Some(7), "a short last row");
        assert_eq!(g.step(Some(6), Step::Down), Some(6));
        assert_eq!(g.step(Some(7), Step::Right), Some(7));
        assert_eq!((g.step(Some(7), Step::PageUp), g.step(Some(0), Step::PageDown)), (Some(1), Some(6)));
        assert_eq!((g.step(Some(4), Step::First), g.step(None, Step::Last)), (Some(0), Some(7)));
        assert_eq!(grid(0).step(None, Step::Down), None);
        // Whatever it moves to comes into view.
        let shown = g.scrolled(g.reveal(7));
        assert!(shown.cell(7).bottom <= shown.view().bottom && shown.cell(7).top >= shown.view().top);
        let back = shown.scrolled(shown.reveal(0));
        assert_eq!(back.scroll, 0.0);
    }
}
