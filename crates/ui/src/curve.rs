//! Curves edited by hand (equalizer, fans) and small history graphs.

use egui::accesskit::{Live, Role};
use egui::epaint::PathStroke;
use egui::{
    Align2, Color32, CursorIcon, EventFilter, Key, Mesh, Painter, PointerButton, Pos2, Rect, Response, Sense, Shape, Stroke, Ui,
    WidgetInfo, pos2, vec2,
};

use crate::fonts;
use crate::theme::{Palette, RADIUS};

/// How far from a point a press still takes it.
const REACH: f32 = 16.0;

/// Where values are drawn.
#[derive(Clone, Copy)]
struct Plot {
    rect: Rect,
    x: (f32, f32),
    y: (f32, f32),
    /// Equal steps along x are equal ratios.
    log: bool,
}

impl Plot {
    fn x(&self, value: f32) -> f32 {
        let (low, high) = self.x;
        let value = value.clamp(low, high);
        let part = if self.log { (value / low).ln() / (high / low).ln() } else { (value - low) / (high - low) };
        self.rect.left() + part * self.rect.width()
    }
    fn y(&self, value: f32) -> f32 {
        let (low, high) = self.y;
        self.rect.bottom() - (value - low) / (high - low) * self.rect.height()
    }
    fn at(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.x(x), self.y(y))
    }
    fn value(&self, at: Pos2) -> (f32, f32) {
        let part = ((at.x - self.rect.left()) / self.rect.width()).clamp(0.0, 1.0);
        let (low, high) = self.x;
        let x = if self.log { low * (high / low).powf(part) } else { low + part * (high - low) };
        let up = ((self.rect.bottom() - at.y) / self.rect.height()).clamp(0.0, 1.0);
        (x, self.y.0 + up * (self.y.1 - self.y.0))
    }
}

fn surface(ui: &mut Ui, height: f32, name: &str, value: &str) -> (Rect, Response) {
    let (outer, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::labeled(Role::Group, enabled, name));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_value(value);
        node.set_live(Live::Polite);
    });
    if response.has_focus() {
        let filter = EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, filter));
    }
    if response.is_pointer_button_down_on() {
        response.request_focus();
    }
    (Rect::from_min_max(outer.min + vec2(38.0, 10.0), outer.max - vec2(12.0, 22.0)), response)
}

/// The line, and a soft fill between it and `base`.
fn line(painter: &Painter, points: Vec<Pos2>, base: f32, color: Color32) {
    let mut mesh = Mesh::default();
    let tint = color.gamma_multiply(0.14);
    for point in &points {
        mesh.colored_vertex(*point, tint);
        mesh.colored_vertex(pos2(point.x, base), tint);
    }
    for index in 0..points.len().saturating_sub(1) as u32 {
        mesh.add_triangle(index * 2, index * 2 + 1, index * 2 + 2);
        mesh.add_triangle(index * 2 + 1, index * 2 + 3, index * 2 + 2);
    }
    painter.add(mesh);
    painter.add(Shape::line(points, PathStroke::new(2.0, color)));
}

struct Handle<'a> {
    at: Pos2,
    label: &'a str,
    selected: bool,
    hot: bool,
    faint: bool,
}

fn draw_handle(ui: &Ui, focused: bool, handle: &Handle) {
    let p = Palette::of(ui);
    let dim = if ui.is_enabled() { 1.0 } else { 0.45 } * if handle.faint { 0.55 } else { 1.0 };
    let radius = 9.0 + if handle.selected || handle.hot { 1.5 } else { 0.0 };
    let painter = ui.painter();
    if handle.selected && focused {
        painter.circle_stroke(handle.at, radius + 3.5, Stroke::new(1.5, p.bright));
    }
    let accent = p.accent.gamma_multiply(dim);
    let ink = if handle.selected {
        painter.circle_filled(handle.at, radius, accent);
        p.on_accent
    } else {
        painter.circle(handle.at, radius, p.control, Stroke::new(1.5, accent));
        p.text.gamma_multiply(dim)
    };
    painter.text(handle.at, Align2::CENTER_CENTER, handle.label, fonts::semibold(if handle.label.len() > 1 { 9.5 } else { 11.0 }), ink);
}

fn nearest(points: &[Pos2], selected: usize, at: Pos2) -> Option<usize> {
    let distance = |index: usize| points[index].distance(at) - if index == selected { 2.0 } else { 0.0 };
    (0..points.len()).rev().filter(|index| distance(*index) < REACH).min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
}

#[derive(Clone, Copy)]
struct Drag<T> {
    index: usize,
    /// Where the press and the point were.
    start: Pos2,
    place: Pos2,
    origin: T,
}

/// Follows a press-and-move on a point. Returns the point's value before the drag and where the pointer took it.
fn drag<T: Copy + Send + Sync + 'static>(
    ui: &Ui,
    response: &Response,
    places: &[Pos2],
    selected: &mut usize,
    values: &[T],
) -> Option<(usize, T, Pos2)> {
    let id = response.id.with("drag");
    let origin = ui.input(|input| input.pointer.press_origin());
    if response.is_pointer_button_down_on()
        && ui.input(|input| input.pointer.primary_pressed() || input.pointer.secondary_pressed())
        && let Some(hit) = origin.and_then(|at| nearest(places, *selected, at))
    {
        *selected = hit;
    }
    if response.drag_started_by(PointerButton::Primary) {
        ui.data_mut(|data| data.remove::<Drag<T>>(id));
        if let Some(start) = origin
            && let Some(index) = nearest(places, *selected, start)
        {
            ui.data_mut(|data| data.insert_temp(id, Drag { index, start, place: places[index], origin: values[index] }));
        }
    }
    if !response.dragged_by(PointerButton::Primary) {
        return None;
    }
    let drag: Drag<T> = ui.data(|data| data.get_temp(id))?;
    let pointer = response.interact_pointer_pos()?;
    // Shift moves a quarter as far, for fine changes.
    let share = if ui.input(|input| input.modifiers.shift) { 0.25 } else { 1.0 };
    Some((drag.index, drag.origin, drag.place + (pointer - drag.start) * share))
}

/// What an editor did this frame.
pub struct Edited {
    /// The values changed.
    pub changed: bool,
    /// An edit ended (the mouse was released, a key was pressed): the time to save.
    pub finished: bool,
    pub response: Response,
}

// ---- equalizer ----

pub const EQ_LOWEST: f32 = 20.0;
pub const EQ_HIGHEST: f32 = 20_000.0;
/// Most a band can raise or lower the level, in dB.
pub const EQ_RANGE: f32 = 18.0;
pub const EQ_FLAT_WIDTH: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqPoint {
    pub hz: f32,
    /// `None` for shapes without a level (cuts and notches).
    pub db: Option<f32>,
    pub q: f32,
    pub on: bool,
}

/// Three significant digits, as a person would type it.
fn round_hz(hz: f32) -> f32 {
    let hz = hz.clamp(EQ_LOWEST, EQ_HIGHEST);
    let step = 10_f32.powi(hz.log10().floor() as i32 - 2);
    (hz / step).round() * step
}

/// "440 Hz" or "2.5 kHz"
pub fn hertz(hz: f32) -> String {
    if hz < 1000.0 {
        return format!("{hz:.0} Hz");
    }
    let text = format!("{:.2}", hz / 1000.0);
    format!("{} kHz", text.trim_end_matches('0').trim_end_matches('.'))
}

fn eq_words(points: &[EqPoint], selected: usize) -> String {
    let Some(point) = points.get(selected) else { return String::new() };
    let level = point.db.map(|db| format!(", {db:+.1} dB")).unwrap_or_default();
    format!("Band {}, {}{level}{}", selected + 1, hertz(point.hz), if point.on { "" } else { ", off" })
}

/// The equalizer as one curve. `total` is what the filters really do, as (Hz, dB); `solo` is the picked band alone.
///
/// Drag a point to move it, turn the wheel over it to change its width, double-click to flatten it. From the keyboard:
/// 1 to 0 pick a band, arrows move it, Page Up and Page Down change its width, Space turns it on or off, Delete flattens it.
pub fn eq_editor(
    ui: &mut Ui,
    name: &str,
    points: &mut [EqPoint],
    selected: &mut usize,
    total: &[(f32, f32)],
    solo: &[(f32, f32)],
) -> Edited {
    let p = Palette::of(ui);
    let before = points.to_vec();
    let (rect, response) = surface(ui, 240.0, name, &eq_words(points, *selected));
    let plot = Plot { rect, x: (EQ_LOWEST, EQ_HIGHEST), y: (-EQ_RANGE, EQ_RANGE), log: true };
    let places: Vec<Pos2> = points.iter().map(|point| plot.at(point.hz, point.db.unwrap_or(0.0))).collect();
    let hovered = response.hover_pos().and_then(|at| nearest(&places, *selected, at));
    let mut finished = response.drag_stopped();

    if let Some((index, origin, at)) = drag(ui, &response, &places, selected, &before) {
        let (hz, db) = plot.value(at);
        points[index].hz = round_hz(hz);
        points[index].db = origin.db.map(|_| (db * 10.0).round() / 10.0);
    } else if let Some(index) = hovered {
        ui.ctx().set_cursor_icon(CursorIcon::Move);
        if response.double_clicked() {
            flatten(&mut points[index]);
            finished = true;
        }
        // Only over a point: elsewhere the wheel scrolls the page.
        let turned = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta).y);
        if turned != 0.0 {
            *selected = index;
            points[index].q = (points[index].q * 1.12_f32.powf(turned / 50.0)).clamp(0.1, 20.0);
            finished = true;
        }
    }

    if response.has_focus() && !points.is_empty() {
        const NUMBERS: [Key; 10] =
            [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9, Key::Num0];
        ui.input(|input| {
            if let Some(index) = NUMBERS.iter().position(|key| input.key_pressed(*key)).filter(|index| *index < points.len()) {
                *selected = index;
            }
            let point = &mut points[*selected];
            let (octaves, step) = if input.modifiers.shift { (1.0 / 3.0, 3.0) } else { (1.0 / 12.0, 0.5) };
            let count = |key| input.num_presses(key) as f32;
            let sideways = count(Key::ArrowRight) - count(Key::ArrowLeft);
            if sideways != 0.0 {
                point.hz = round_hz(point.hz * 2_f32.powf(sideways * octaves));
            }
            let up = count(Key::ArrowUp) - count(Key::ArrowDown);
            if let Some(db) = point.db.as_mut().filter(|_| up != 0.0) {
                *db = (*db + up * step).clamp(-EQ_RANGE, EQ_RANGE);
            }
            let narrower = count(Key::PageUp) - count(Key::PageDown);
            if narrower != 0.0 {
                point.q = (point.q * 1.25_f32.powf(narrower)).clamp(0.1, 20.0);
            }
            if input.key_pressed(Key::Space) {
                point.on = !point.on;
            }
            if input.key_pressed(Key::Delete) || input.key_pressed(Key::Backspace) {
                flatten(point);
            }
        });
        finished |= points != before.as_slice() && !response.dragged();
    }

    let painter = ui.painter().with_clip_rect(rect.expand(1.0));
    painter.rect_filled(rect, RADIUS, p.canvas);
    for decade in [10.0_f32, 100.0, 1000.0, 10_000.0] {
        for step in 1..10 {
            let hz = decade * step as f32;
            if hz > EQ_LOWEST && hz < EQ_HIGHEST {
                let color = if step == 1 { p.line } else { p.line.gamma_multiply(0.45) };
                painter.vline(plot.x(hz), rect.y_range(), Stroke::new(1.0, color));
            }
        }
    }
    for db in [-12.0, -6.0, 6.0, 12.0] {
        painter.hline(rect.x_range(), plot.y(db), Stroke::new(1.0, p.line));
    }
    let zero = plot.y(0.0);
    painter.hline(rect.x_range(), zero, Stroke::new(1.0, p.edge));
    let along = |values: &[(f32, f32)]| values.iter().map(|(hz, db)| plot.at(*hz, *db)).collect::<Vec<_>>();
    painter.extend(Shape::dashed_line(&along(solo), Stroke::new(1.0, p.accent.gamma_multiply(0.5)), 4.0, 4.0));
    line(&painter, along(total), zero, if ui.is_enabled() { p.accent } else { p.accent.gamma_multiply(0.45) });

    let small = fonts::regular(11.0);
    for (db, text) in [(12.0, "+12"), (6.0, "+6"), (0.0, "0"), (-6.0, "\u{2212}6"), (-12.0, "\u{2212}12")] {
        ui.painter().text(pos2(rect.left() - 8.0, plot.y(db)), Align2::RIGHT_CENTER, text, small.clone(), p.muted);
    }
    for (hz, text) in
        [(50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10_000.0, "10k")]
    {
        ui.painter().text(pos2(plot.x(hz), rect.bottom() + 5.0), Align2::CENTER_TOP, text, small.clone(), p.muted);
    }
    let order = (0..points.len()).filter(|index| index != selected).chain((*selected < points.len()).then_some(*selected));
    for index in order {
        let point = points[index];
        let handle = Handle {
            at: plot.at(point.hz, point.db.unwrap_or(0.0)),
            label: &(index + 1).to_string(),
            selected: index == *selected,
            hot: hovered == Some(index),
            faint: !point.on,
        };
        draw_handle(ui, response.has_focus(), &handle);
    }
    Edited { changed: points != before.as_slice(), finished, response }
}

fn flatten(point: &mut EqPoint) {
    *point = EqPoint { db: point.db.map(|_| 0.0), q: EQ_FLAT_WIDTH, on: true, ..*point };
}

// ---- fans ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FanPoint {
    pub temperature: i32,
    /// Speed in percent.
    pub duty: i32,
}

/// The limits a fan curve is drawn and edited in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FanLimits {
    pub lowest: i32,
    pub highest: i32,
    /// From here everything runs at 100 %. The last point sits here and stays.
    pub full_speed: i32,
    /// Slowest allowed speed.
    pub minimum: i32,
    pub most_points: usize,
}

/// Speed the curve gives at a temperature.
pub fn duty_at(points: &[FanPoint], temperature: f32) -> f32 {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return 100.0 };
    if temperature <= first.temperature as f32 {
        return first.duty as f32;
    }
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if temperature <= b.temperature as f32 {
            let part = (temperature - a.temperature as f32) / ((b.temperature - a.temperature).max(1) as f32);
            return a.duty as f32 + part * (b.duty - a.duty) as f32;
        }
    }
    last.duty as f32
}

/// Moves a point, kept between its neighbours and never slower than the point before it.
fn move_fan_point(points: &mut [FanPoint], index: usize, temperature: i32, duty: i32, limits: FanLimits) {
    if index + 1 >= points.len() {
        return;
    }
    let before = index.checked_sub(1).map(|index| points[index]);
    let low = before.map_or(limits.lowest, |point| point.temperature + 1);
    let high = (points[index + 1].temperature - 1).max(low);
    let floor = before.map_or(limits.minimum, |point| point.duty.max(limits.minimum));
    let ceiling = points[index + 1].duty.max(floor);
    points[index] = FanPoint { temperature: temperature.clamp(low, high), duty: duty.clamp(floor, ceiling) };
}

/// Adds a point on the curve. Returns its place, or `None` when there is no room for one there.
fn add_fan_point(points: &mut Vec<FanPoint>, temperature: i32, limits: FanLimits) -> Option<usize> {
    let free = !points.iter().any(|point| point.temperature == temperature);
    if points.len() >= limits.most_points || temperature < limits.lowest || temperature >= limits.full_speed || !free {
        return None;
    }
    let duty = (duty_at(points, temperature as f32).ceil() as i32).clamp(limits.minimum, 100);
    let index = points.iter().position(|point| point.temperature > temperature).unwrap_or(points.len());
    points.insert(index, FanPoint { temperature, duty });
    Some(index)
}

fn remove_fan_point(points: &mut Vec<FanPoint>, index: usize) -> bool {
    let removable = points.len() > 2 && index + 1 < points.len();
    if removable {
        points.remove(index);
    }
    removable
}

/// A fan curve: temperature left to right, speed bottom to top, with a line at the temperature now.
///
/// Drag a point to move it, double-click empty space to add one, double-click a point to remove it. From the keyboard:
/// 1 to 9 pick a point, arrows move it, Insert adds one after it, Delete removes it.
pub fn fan_editor(
    ui: &mut Ui,
    name: &str,
    points: &mut Vec<FanPoint>,
    selected: &mut usize,
    limits: FanLimits,
    now: Option<f32>,
) -> Edited {
    let p = Palette::of(ui);
    let before = points.clone();
    *selected = (*selected).min(points.len().saturating_sub(2));
    let words = points
        .get(*selected)
        .map_or_else(String::new, |point| format!("Point {}, {} °C, {}%", *selected + 1, point.temperature, point.duty));
    let (rect, response) = surface(ui, 240.0, name, &words);
    let plot = Plot { rect, x: (limits.lowest as f32, limits.highest as f32), y: (0.0, 100.0), log: false };
    let places: Vec<Pos2> = points.iter().map(|point| plot.at(point.temperature as f32, point.duty as f32)).collect();
    let hovered = response.hover_pos().and_then(|at| nearest(&places, *selected, at)).filter(|index| index + 1 < points.len());
    let mut finished = response.drag_stopped();

    if let Some((index, _, at)) = drag(ui, &response, &places, selected, &before) {
        let (temperature, duty) = plot.value(at);
        move_fan_point(points, index, temperature.round() as i32, duty.round() as i32, limits);
    } else if response.double_clicked() {
        match hovered {
            Some(index) => {
                if remove_fan_point(points, index) {
                    *selected = index.saturating_sub(1);
                }
            }
            None => {
                if let Some(at) = response.interact_pointer_pos()
                    && let Some(index) = add_fan_point(points, plot.value(at).0.round() as i32, limits)
                {
                    *selected = index;
                }
            }
        }
        finished = true;
    }
    if hovered.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::Move);
    }

    if response.has_focus() && points.len() > 1 {
        const NUMBERS: [Key; 9] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        ui.input(|input| {
            if let Some(index) = NUMBERS.iter().position(|key| input.key_pressed(*key)).filter(|index| index + 1 < points.len()) {
                *selected = index;
            }
            let step = if input.modifiers.shift { 5 } else { 1 };
            let count = |key| input.num_presses(key) as i32;
            let (sideways, up) = (count(Key::ArrowRight) - count(Key::ArrowLeft), count(Key::ArrowUp) - count(Key::ArrowDown));
            if (sideways, up) != (0, 0) {
                let point = points[*selected];
                move_fan_point(points, *selected, point.temperature + sideways * step, point.duty + up * step, limits);
            }
            if input.key_pressed(Key::Insert) {
                let (from, to) = (points[*selected].temperature, points[*selected + 1].temperature);
                if let Some(index) = add_fan_point(points, (from + to) / 2, limits) {
                    *selected = index;
                }
            }
            if input.key_pressed(Key::Delete) && remove_fan_point(points, *selected) {
                *selected = selected.saturating_sub(1);
            }
        });
        finished |= *points != before && !response.dragged();
    }

    let painter = ui.painter().with_clip_rect(rect.expand(1.0));
    painter.rect_filled(rect, RADIUS, p.canvas);
    // Below the slowest allowed speed: shaded, the curve can't go there.
    painter.rect_filled(Rect::from_min_max(pos2(rect.left(), plot.y(limits.minimum as f32)), rect.max), 0, p.line.gamma_multiply(0.6));
    let tens = (limits.lowest + 9) / 10 * 10;
    for temperature in (tens..=limits.highest).step_by(10) {
        painter.vline(plot.x(temperature as f32), rect.y_range(), Stroke::new(1.0, p.line));
    }
    for duty in [25.0, 50.0, 75.0] {
        painter.hline(rect.x_range(), plot.y(duty), Stroke::new(1.0, p.line));
    }
    let full = plot.x(limits.full_speed as f32);
    painter.extend(Shape::dashed_line(&[pos2(full, rect.top()), pos2(full, rect.bottom())], Stroke::new(1.0, p.edge), 4.0, 4.0));
    let mut along = vec![pos2(rect.left(), plot.y(points.first().map_or(100.0, |point| point.duty as f32)))];
    along.extend(points.iter().map(|point| plot.at(point.temperature as f32, point.duty as f32)));
    along.push(pos2(rect.right(), plot.y(points.last().map_or(100.0, |point| point.duty as f32))));
    line(&painter, along, rect.bottom(), if ui.is_enabled() { p.accent } else { p.accent.gamma_multiply(0.45) });
    let small = fonts::regular(11.0);
    if let Some(now) = now.filter(|now| now.is_finite()) {
        let x = plot.x(now);
        painter.vline(x, rect.y_range(), Stroke::new(1.0, p.muted));
        painter.circle_filled(pos2(x, plot.y(duty_at(points, now))), 3.5, p.bright);
        let left = x > rect.center().x;
        let (align, offset) = if left { (Align2::RIGHT_TOP, -7.0) } else { (Align2::LEFT_TOP, 7.0) };
        painter.text(pos2(x + offset, rect.top() + 6.0), align, format!("{now:.0} °C now"), small.clone(), p.text);
    }
    for duty in [0, 25, 50, 75, 100] {
        ui.painter().text(pos2(rect.left() - 8.0, plot.y(duty as f32)), Align2::RIGHT_CENTER, format!("{duty}%"), small.clone(), p.muted);
    }
    for temperature in (tens..=limits.highest).step_by(10) {
        ui.painter().text(
            pos2(plot.x(temperature as f32), rect.bottom() + 5.0),
            Align2::CENTER_TOP,
            format!("{temperature}°"),
            small.clone(),
            p.muted,
        );
    }
    // The last point is where full speed starts: it isn't moved, so it has no handle.
    let movable = points.len().saturating_sub(1);
    for (index, point) in points.iter().enumerate().take(movable) {
        let handle = Handle {
            at: plot.at(point.temperature as f32, point.duty as f32),
            label: &(index + 1).to_string(),
            selected: index == *selected,
            hot: hovered == Some(index),
            faint: false,
        };
        draw_handle(ui, response.has_focus(), &handle);
    }
    if let Some(last) = points.last() {
        ui.painter().circle_filled(plot.at(last.temperature as f32, last.duty as f32), 4.0, p.accent);
    }
    Edited { changed: *points != before, finished, response }
}

// ---- history ----

/// The last readings as a line, newest at the right. `room` is how many fit.
pub fn history(
    ui: &mut Ui,
    name: &str,
    values: impl ExactSizeIterator<Item = f32>,
    room: usize,
    highest: f32,
    size: egui::Vec2,
) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let step = rect.width() / (room.max(2) - 1) as f32;
    let first = rect.right() - step * values.len().saturating_sub(1) as f32;
    let points: Vec<Pos2> = values
        .enumerate()
        .map(|(index, value)| {
            pos2(first + step * index as f32, rect.bottom() - (value / highest).clamp(0.0, 1.0) * (rect.height() - 2.0) - 1.0)
        })
        .collect();
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
    if points.len() > 1 {
        line(&ui.painter().with_clip_rect(rect), points, rect.bottom(), p.accent);
    }
    response.widget_info(|| WidgetInfo::labeled(Role::GraphicsSymbol, true, name));
    response
}

/// How much of something is in use, as a bar along the bottom. `part` goes from 0 to 1.
pub fn used(ui: &mut Ui, name: &str, part: f32, size: egui::Vec2) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 4.0), rect.max);
    ui.painter().rect_filled(bar, 2, p.track);
    let part = part.clamp(0.0, 1.0);
    let lit = Rect::from_min_size(bar.min, vec2(bar.width() * part, bar.height()));
    ui.painter().rect_filled(lit, 2, if part > 0.92 { p.warn } else { p.accent });
    response.widget_info(|| WidgetInfo::labeled(Role::GraphicsSymbol, true, name));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: FanLimits = FanLimits { lowest: 20, highest: 60, full_speed: 50, minimum: 25, most_points: 6 };

    fn points(values: &[(i32, i32)]) -> Vec<FanPoint> {
        values.iter().map(|(temperature, duty)| FanPoint { temperature: *temperature, duty: *duty }).collect()
    }

    #[test]
    fn fan_points_stay_in_order_and_above_the_minimum() {
        let mut curve = points(&[(25, 30), (35, 50), (50, 100)]);
        move_fan_point(&mut curve, 1, 90, 5, LIMITS);
        assert_eq!(curve[1], FanPoint { temperature: 49, duty: 30 });
        move_fan_point(&mut curve, 0, 0, 0, LIMITS);
        assert_eq!(curve[0], FanPoint { temperature: 20, duty: 25 });
        move_fan_point(&mut curve, 2, 30, 30, LIMITS);
        assert_eq!(curve[2], FanPoint { temperature: 50, duty: 100 });
        assert!(!remove_fan_point(&mut curve, 2));
        assert!(remove_fan_point(&mut curve, 1));
        assert!(!remove_fan_point(&mut curve, 0));
    }

    #[test]
    fn added_fan_points_sit_on_the_curve() {
        let mut curve = points(&[(20, 30), (50, 100)]);
        assert_eq!(add_fan_point(&mut curve, 35, LIMITS), Some(1));
        assert_eq!(curve[1].duty, 65);
        for taken in [35, 50, 55, 10] {
            assert_eq!(add_fan_point(&mut curve, taken, LIMITS), None, "{taken}");
        }
        assert_eq!(duty_at(&curve, 0.0), 30.0);
        assert_eq!(duty_at(&curve, 42.5), 82.5);
        assert_eq!(duty_at(&curve, 80.0), 100.0);
        assert_eq!(duty_at(&[], 30.0), 100.0);
    }

    #[test]
    fn frequencies_read_like_a_person_would_say_them() {
        assert_eq!([hertz(62.0), hertz(1000.0), hertz(2500.0), hertz(12_340.0)], ["62 Hz", "1 kHz", "2.5 kHz", "12.34 kHz"]);
        assert_eq!(round_hz(1234.5), 1230.0);
        assert_eq!(round_hz(5.0), 20.0);
    }

    #[test]
    fn places_and_values_agree() {
        let plot =
            Plot { rect: Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, 100.0)), x: (20.0, 20_000.0), y: (-18.0, 18.0), log: true };
        for (hz, db) in [(20.0, -18.0), (440.0, 3.0), (20_000.0, 18.0)] {
            let (x, y) = plot.value(plot.at(hz, db));
            assert!((x / hz - 1.0).abs() < 1e-3 && (y - db).abs() < 1e-3, "{hz} {db} became {x} {y}");
        }
    }
}
