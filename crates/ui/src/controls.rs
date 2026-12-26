//! Controls. Each one works with the mouse and the keyboard, shows a focus ring, and tells screen
//! readers its name, role and value.

use std::ops::RangeInclusive;

use egui::accesskit::Role;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Key, Popup, PopupCloseBehavior, Pos2, Rect, Response, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, Vec2, WidgetInfo, pos2, vec2,
};

use crate::theme::{CONTROL_HEIGHT, Palette, RADIUS, mix};
use crate::{fonts, icon};

pub(crate) fn focus_ring(ui: &Ui, response: &Response, rect: Rect) {
    if response.has_focus() {
        let p = Palette::of(ui);
        ui.painter().rect_stroke(rect.expand(2.0), CornerRadius::same(6), Stroke::new(1.5, p.bright), StrokeKind::Outside);
    }
}

/// Fades colours while the window is disabled part by part.
fn dim(ui: &Ui, color: Color32) -> Color32 {
    if ui.is_enabled() { color } else { color.gamma_multiply(0.45) }
}

fn hot(ui: &Ui, response: &Response) -> f32 {
    ui.ctx().animate_bool(response.id.with("hot"), response.hovered() && ui.is_enabled())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Normal,
    Primary,
    Quiet,
    Danger,
}

/// A push button.
#[must_use = "call show"]
pub struct Button<'a> {
    text: &'a str,
    icon: Option<&'a str>,
    kind: Kind,
    enabled: bool,
    tip: Option<&'a str>,
    min_width: f32,
    name: Option<&'a str>,
}

impl<'a> Button<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { text, icon: None, kind: Kind::Normal, enabled: true, tip: None, min_width: 0.0, name: None }
    }
    /// The one thing a page is for. At most one per view.
    pub fn primary(mut self) -> Self {
        self.kind = Kind::Primary;
        self
    }
    /// No surface until hovered: links and secondary actions inside rows.
    pub fn quiet(mut self) -> Self {
        self.kind = Kind::Quiet;
        self
    }
    /// Removes or stops something.
    pub fn danger(mut self) -> Self {
        self.kind = Kind::Danger;
        self
    }
    pub fn icon(mut self, icon: &'a str) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn tip(mut self, tip: &'a str) -> Self {
        self.tip = Some(tip);
        self
    }
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }
    /// What a screen reader says when the text alone isn't enough ("Remove Discord").
    pub fn name(mut self, name: &'a str) -> Self {
        self.name = Some(name);
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        ui.add_enabled_ui(self.enabled, |ui| self.paint(ui)).inner
    }

    fn paint(self, ui: &mut Ui) -> Response {
        let p = Palette::of(ui);
        let font = if self.kind == Kind::Primary { fonts::semibold(fonts::BODY) } else { fonts::regular(fonts::BODY) };
        let text = ui.painter().layout_no_wrap(self.text.to_owned(), font, Color32::PLACEHOLDER);
        let glyph_width = if self.icon.is_some() { 16.0 } else { 0.0 };
        let gap = if self.icon.is_some() && !self.text.is_empty() { 8.0 } else { 0.0 };
        let content = glyph_width + gap + text.size().x;
        let pad = if self.kind == Kind::Quiet { 8.0 } else { 14.0 };
        let size = vec2((content + pad * 2.0).max(self.min_width).max(CONTROL_HEIGHT), CONTROL_HEIGHT);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let name = self.name.unwrap_or(self.text);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));

        let hot = hot(ui, &response);
        let pressed = response.is_pointer_button_down_on();
        let (fill, edge, ink) = match self.kind {
            // Faded, the accent's own text can't be read.
            Kind::Primary if !ui.is_enabled() => (p.control, p.edge, p.text),
            Kind::Primary => (mix(p.accent, p.accent_hover, hot), Color32::TRANSPARENT, p.on_accent),
            Kind::Normal => (mix(p.control, p.control_hover, hot), p.edge, p.text),
            Kind::Danger => (mix(p.control, p.control_hover, hot), p.edge, p.bad),
            Kind::Quiet => (p.control_hover.gamma_multiply(hot), Color32::TRANSPARENT, p.accent),
        };
        let fill = if pressed && self.kind != Kind::Primary { p.control_press } else { fill };
        ui.painter().rect(rect, RADIUS, dim(ui, fill), Stroke::new(1.0, dim(ui, edge)), StrokeKind::Inside);
        let ink = dim(ui, ink);
        let mut x = rect.center().x - content / 2.0;
        if let Some(glyph) = self.icon {
            ui.painter().text(pos2(x + 8.0, rect.center().y), Align2::CENTER_CENTER, glyph, fonts::icons(14.0), ink);
            x += glyph_width + gap;
        }
        ui.painter().galley(pos2(x, rect.center().y - text.size().y / 2.0), text, ink);
        focus_ring(ui, &response, rect);
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        match self.tip {
            Some(tip) => response.on_hover_text(tip).on_disabled_hover_text(tip),
            None => response,
        }
    }
}

/// A square button with only a glyph. `name` is its tooltip and its screen-reader name.
pub fn icon_button(ui: &mut Ui, glyph: &str, name: &str) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(CONTROL_HEIGHT), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
    let hot = hot(ui, &response);
    ui.painter().rect_filled(rect, RADIUS, p.control_hover.gamma_multiply(hot));
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, fonts::icons(14.0), dim(ui, mix(p.muted, p.bright, hot)));
    focus_ring(ui, &response, rect);
    response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(name)
}

/// A square button that stays lit while `on`: mute, for one.
pub fn toggle_button(ui: &mut Ui, glyph: &str, name: &str, on: bool) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(CONTROL_HEIGHT), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), on, name));
    let hot = hot(ui, &response);
    let fill = if on { mix(p.selected, p.control_hover, hot) } else { p.control_hover.gamma_multiply(hot) };
    ui.painter().rect_filled(rect, RADIUS, fill);
    let ink = if on { p.accent } else { mix(p.muted, p.bright, hot) };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, fonts::icons(16.0), dim(ui, ink));
    focus_ring(ui, &response, rect);
    response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(name)
}

/// One of several things of which one is in use: its glyph, its name, and a tick on the one in use.
pub fn option_row(ui: &mut Ui, glyph: &str, text: &str, chosen: bool) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), chosen, text));
    let hot = hot(ui, &response);
    let fill = if chosen { p.selected } else { p.hover.gamma_multiply(hot) };
    ui.painter().rect_filled(rect, RADIUS, fill);
    let ink = if chosen { p.accent } else { mix(p.muted, p.bright, hot) };
    ui.painter().text(pos2(rect.left() + 22.0, rect.center().y), Align2::CENTER_CENTER, glyph, fonts::icons(17.0), dim(ui, ink));
    let area = Rect::from_min_max(rect.min + vec2(44.0, 0.0), rect.max - vec2(34.0, 0.0));
    let font = if chosen { fonts::semibold(fonts::BODY) } else { fonts::regular(fonts::BODY) };
    clipped_text(ui, area, text, font, dim(ui, if chosen { p.bright } else { mix(p.text, p.bright, hot) }));
    if chosen {
        ui.painter().text(
            pos2(rect.right() - 18.0, rect.center().y),
            Align2::CENTER_CENTER,
            icon::CHECK,
            fonts::icons(13.0),
            dim(ui, p.accent),
        );
    }
    focus_ring(ui, &response, rect.shrink(2.0));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// On or off. Flat, with a square thumb.
pub fn switch(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let p = Palette::of(ui);
    let (rect, mut response) = ui.allocate_exact_size(vec2(38.0, 20.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(Role::Switch, ui.is_enabled(), *on, name));
    let t = ui.ctx().animate_bool(response.id, *on);
    let hot = hot(ui, &response);
    let off_fill = mix(p.control, p.control_hover, hot);
    let fill = mix(off_fill, mix(p.accent, p.accent_hover, hot), t);
    let edge = mix(mix(p.edge, p.muted, 0.35 + 0.4 * hot), fill, t);
    ui.painter().rect(rect, RADIUS, dim(ui, fill), Stroke::new(1.0, dim(ui, edge)), StrokeKind::Inside);
    let thumb = Rect::from_center_size(pos2(egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, t), rect.center().y), Vec2::splat(12.0));
    ui.painter().rect_filled(thumb, CornerRadius::same(2), dim(ui, mix(p.muted, p.on_accent, t)));
    focus_ring(ui, &response, rect);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// A tick box with its words; clicking either ticks it. Long text wraps.
pub fn checkbox(ui: &mut Ui, on: &mut bool, text: &str) -> Response {
    const SIDE: f32 = 16.0;
    const TEXT_AT: f32 = 26.0;
    let p = Palette::of(ui);
    let width = ui.available_width();
    let galley = ui.painter().layout(text.to_owned(), fonts::regular(fonts::BODY), Color32::PLACEHOLDER, (width - TEXT_AT).max(40.0));
    let line = galley.size().y / galley.rows.len().max(1) as f32;
    let (rect, mut response) = ui.allocate_exact_size(vec2(TEXT_AT + galley.size().x, galley.size().y.max(SIDE) + 12.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, ui.is_enabled(), *on, text));
    let hot = hot(ui, &response);
    let square = Rect::from_center_size(pos2(rect.left() + SIDE / 2.0 + 1.0, rect.top() + 6.0 + line / 2.0), Vec2::splat(SIDE));
    let (fill, edge) = if *on {
        (mix(p.accent, p.accent_hover, hot), mix(p.accent, p.accent_hover, hot))
    } else {
        (p.control, mix(p.edge, p.muted, 0.35 + 0.4 * hot))
    };
    ui.painter().rect(square, CornerRadius::same(3), dim(ui, fill), Stroke::new(1.0, dim(ui, edge)), StrokeKind::Inside);
    if *on {
        ui.painter().text(square.center(), Align2::CENTER_CENTER, icon::CHECK, fonts::icons(11.0), dim(ui, p.on_accent));
    }
    ui.painter().galley(pos2(rect.left() + TEXT_AT, rect.top() + 6.0), galley, dim(ui, p.text));
    focus_ring(ui, &response, rect.expand2(vec2(4.0, -2.0)));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Two to four choices side by side.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, name: &str, value: &mut T, choices: &[(T, &str)]) -> Response {
    let p = Palette::of(ui);
    let galleys: Vec<_> = choices
        .iter()
        .map(|(_, text)| ui.painter().layout_no_wrap((*text).to_owned(), fonts::regular(fonts::BODY), Color32::PLACEHOLDER))
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| (g.size().x + 28.0).max(56.0).round()).collect();
    let (rect, mut group) = ui.allocate_exact_size(vec2(widths.iter().sum(), CONTROL_HEIGHT), Sense::hover());
    group.widget_info(|| WidgetInfo::labeled(Role::RadioGroup, ui.is_enabled(), name));
    ui.painter().rect(rect, RADIUS, dim(ui, p.control), Stroke::new(1.0, dim(ui, p.edge)), StrokeKind::Inside);
    let mut x = rect.left();
    let mut focus = None;
    for (index, ((choice, text), galley)) in choices.iter().zip(galleys).enumerate() {
        let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(widths[index], rect.height()));
        x += widths[index];
        let id = group.id.with(index);
        let response = ui.interact(cell, id, Sense::click());
        let mut selected = *value == *choice;
        if response.clicked() && !selected {
            *value = *choice;
            selected = true;
            group.mark_changed();
        }
        response.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), selected, format!("{name}: {text}")));
        if response.has_focus() {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
            let step = ui.input_mut(|i| {
                i32::from(i.consume_key(egui::Modifiers::NONE, Key::ArrowRight))
                    - i32::from(i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft))
            });
            if step != 0 {
                let next = (index as i32 + step).clamp(0, choices.len() as i32 - 1) as usize;
                focus = Some((next, group.id.with(next)));
            }
        }
        let hot = hot(ui, &response);
        let ink = if selected {
            ui.painter().rect(cell, RADIUS, dim(ui, p.selected), Stroke::new(1.0, dim(ui, p.accent)), StrokeKind::Inside);
            p.bright
        } else {
            ui.painter().rect_filled(cell.shrink(1.0), RADIUS, p.control_hover.gamma_multiply(hot));
            mix(p.text, p.bright, hot)
        };
        let at = cell.center() - galley.size() / 2.0;
        ui.painter().galley(at, galley, dim(ui, ink));
        focus_ring(ui, &response, cell);
        response.on_hover_cursor(CursorIcon::PointingHand);
    }
    if let Some((next, id)) = focus {
        *value = choices[next].0;
        group.mark_changed();
        ui.memory_mut(|m| m.request_focus(id));
    }
    group
}

/// A drop-down list. Returns the response of the closed box; `changed()` is set when a choice is made.
pub fn select<T: PartialEq + Clone>(ui: &mut Ui, name: &str, value: &mut T, choices: &[(T, String)], width: f32) -> Response {
    let p = Palette::of(ui);
    let width = width.min(ui.available_width().max(80.0));
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, CONTROL_HEIGHT), Sense::click());
    let current = choices.iter().find(|(choice, _)| choice == value).map_or("Choose", |(_, text)| text.as_str());
    let popup_id = response.id.with("list");
    let open = Popup::is_id_open(ui.ctx(), popup_id);
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ComboBox, ui.is_enabled(), name);
        info.current_text_value = Some(current.to_owned());
        info
    });
    let hot = hot(ui, &response).max(f32::from(u8::from(open)));
    let edge = if open { p.accent } else { p.edge };
    ui.painter().rect(rect, RADIUS, dim(ui, mix(p.control, p.control_hover, hot)), Stroke::new(1.0, dim(ui, edge)), StrokeKind::Inside);
    clipped_text(
        ui,
        Rect::from_min_max(rect.min + vec2(11.0, 0.0), rect.max - vec2(30.0, 0.0)),
        current,
        fonts::regular(fonts::BODY),
        dim(ui, p.text),
    );
    ui.painter().text(
        pos2(rect.right() - 16.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon::CHEVRON_DOWN,
        fonts::icons(10.0),
        dim(ui, p.muted),
    );
    focus_ring(ui, &response, rect);

    // Arrow keys change the choice without opening the list, as in Windows.
    if response.has_focus() && !open {
        ui.memory_mut(|m| m.set_focus_lock_filter(response.id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
        let step = ui.input_mut(|i| {
            i32::from(i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)) - i32::from(i.consume_key(egui::Modifiers::NONE, Key::ArrowUp))
        });
        if step != 0 && !choices.is_empty() {
            let now = choices.iter().position(|(c, _)| c == value).map_or(-1, |i| i as i32);
            let next = (now + step).clamp(0, choices.len() as i32 - 1) as usize;
            if choices[next].0 != *value {
                *value = choices[next].0.clone();
                response.mark_changed();
            }
        }
    }

    let mut picked = None;
    Popup::menu(&response).id(popup_id).width(width).gap(4.0).close_behavior(PopupCloseBehavior::CloseOnClick).show(|ui| {
        ui.set_min_width(width - 10.0);
        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for (index, (choice, text)) in choices.iter().enumerate() {
                let selected = choice == value;
                let item = list_item(ui, text, selected);
                if selected && !ui.ctx().data(|d| d.get_temp::<bool>(popup_id).unwrap_or(false)) {
                    item.scroll_to_me(Some(egui::Align::Center));
                    ui.ctx().data_mut(|d| d.insert_temp(popup_id, true));
                }
                if item.clicked() {
                    picked = Some(index);
                }
            }
        });
    });
    if !open {
        ui.ctx().data_mut(|d| d.remove::<bool>(popup_id));
    }
    if let Some(index) = picked
        && choices[index].0 != *value
    {
        *value = choices[index].0.clone();
        response.mark_changed();
    }
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// One line in a list or a popup.
pub fn list_item(ui: &mut Ui, text: &str, selected: bool) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, ui.is_enabled(), selected, text));
    let lit = response.hovered() || response.has_focus();
    if lit || selected {
        ui.painter().rect_filled(rect, RADIUS, if lit { p.control_hover } else { p.selected });
    }
    if selected {
        ui.painter().text(pos2(rect.left() + 14.0, rect.center().y), Align2::CENTER_CENTER, icon::CHECK, fonts::icons(11.0), p.accent);
    }
    let area = Rect::from_min_max(rect.min + vec2(28.0, 0.0), rect.max - vec2(8.0, 0.0));
    clipped_text(ui, area, text, fonts::regular(fonts::BODY), dim(ui, if selected { p.bright } else { p.text }));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// One line of text that ends in "…" when it doesn't fit.
pub fn clipped_text(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, color);
}

/// A value on a track, with its reading at the right.
#[must_use = "call show"]
pub struct Slider<'a> {
    name: &'a str,
    range: RangeInclusive<f32>,
    step: f32,
    width: f32,
    reading: Option<Box<dyn Fn(f32) -> String + 'a>>,
    default: Option<f32>,
    level: Option<f32>,
}

impl<'a> Slider<'a> {
    pub fn new(name: &'a str, range: RangeInclusive<f32>) -> Self {
        Self { name, range, step: 1.0, width: 200.0, reading: None, default: None, level: None }
    }
    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }
    pub fn reading(mut self, reading: impl Fn(f32) -> String + 'a) -> Self {
        self.reading = Some(Box::new(reading));
        self
    }
    /// What is being heard right now, from 0 to 1, as a thin bar under the track.
    pub fn level(mut self, level: f32) -> Self {
        self.level = Some(level.clamp(0.0, 1.0));
        self
    }
    /// Double-click goes back to this value.
    pub fn default(mut self, value: f32) -> Self {
        self.default = Some(value);
        self
    }

    pub fn show(self, ui: &mut Ui, value: &mut f32) -> Response {
        let p = Palette::of(ui);
        let reading_width = if self.reading.is_some() { 58.0 } else { 0.0 };
        let (rect, mut response) = ui.allocate_exact_size(vec2(self.width + reading_width, 24.0), Sense::click_and_drag());
        let track = Rect::from_min_size(rect.min, vec2(self.width, rect.height()));
        let (low, high) = (*self.range.start(), *self.range.end());
        let before = *value;
        let snap = |v: f32| (((v - low) / self.step).round() * self.step + low).clamp(low, high);
        if (response.dragged() || response.is_pointer_button_down_on())
            && let Some(at) = response.interact_pointer_pos()
        {
            let t = ((at.x - track.left() - 7.0) / (track.width() - 14.0)).clamp(0.0, 1.0);
            *value = snap(low + (high - low) * t);
        }
        if response.double_clicked()
            && let Some(default) = self.default
        {
            *value = default;
        }
        if response.has_focus() {
            ui.memory_mut(|m| m.set_focus_lock_filter(response.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
            let steps = ui.input(|i| {
                let big = if i.modifiers.shift { 10 } else { 1 };
                (i.num_presses(Key::ArrowRight) as i32 - i.num_presses(Key::ArrowLeft) as i32) * big
                    + (i.num_presses(Key::PageUp) as i32 - i.num_presses(Key::PageDown) as i32) * 10
            });
            if steps != 0 {
                *value = snap(*value + self.step * steps as f32);
            }
        }
        use egui::accesskit::Action;
        let steps = ui.input(|i| {
            i.num_accesskit_action_requests(response.id, Action::Increment) as i32
                - i.num_accesskit_action_requests(response.id, Action::Decrement) as i32
        });
        if steps != 0 {
            *value = snap(*value + self.step * steps as f32);
        }
        if (*value - before).abs() > f32::EPSILON {
            response.mark_changed();
        }
        response.widget_info(|| WidgetInfo::slider(ui.is_enabled(), f64::from(*value), self.name));
        let text = self.reading.as_ref().map(|reading| reading(*value));
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_min_numeric_value(f64::from(low));
            node.set_max_numeric_value(f64::from(high));
            node.set_numeric_value_step(f64::from(self.step));
            if let Some(text) = &text {
                node.set_value(text.clone());
            }
        });

        let t = if high > low { ((*value - low) / (high - low)).clamp(0.0, 1.0) } else { 0.0 };
        let center = pos2(track.left() + 7.0 + (track.width() - 14.0) * t, track.center().y);
        let line = Rect::from_center_size(track.center(), vec2(track.width() - 14.0, 4.0));
        ui.painter().rect_filled(line, CornerRadius::same(2), dim(ui, p.track));
        ui.painter().rect_filled(Rect::from_min_max(line.min, pos2(center.x, line.max.y)), CornerRadius::same(2), dim(ui, p.accent));
        let hot = hot(ui, &response).max(f32::from(u8::from(response.dragged())));
        let thumb = Rect::from_center_size(center, vec2(10.0, 16.0 + 2.0 * hot));
        ui.painter().rect(thumb, CornerRadius::same(3), dim(ui, p.bright), Stroke::new(2.0, p.canvas), StrokeKind::Outside);
        if let Some(level) = self.level {
            let bar = Rect::from_min_size(pos2(line.left(), line.bottom() + 6.0), vec2(line.width(), 2.0));
            ui.painter().rect_filled(bar, CornerRadius::same(1), dim(ui, p.track));
            let lit = Rect::from_min_size(bar.min, vec2(bar.width() * level, bar.height()));
            ui.painter().rect_filled(lit, CornerRadius::same(1), dim(ui, if level > 0.92 { p.bad } else { p.good }));
        }
        if let Some(text) = text {
            ui.painter().text(rect.right_center(), Align2::RIGHT_CENTER, text, fonts::regular(fonts::SMALL), dim(ui, p.muted));
        }
        if response.has_focus() {
            ui.painter().rect_stroke(thumb.expand(3.0), CornerRadius::same(5), Stroke::new(1.5, p.bright), StrokeKind::Outside);
        }
        response.on_hover_cursor(CursorIcon::PointingHand)
    }
}

/// A row of colours. The chosen one has a tick; `None` when the colour in use isn't among them.
pub fn swatches(ui: &mut Ui, name: &str, chosen: &mut Option<usize>, choices: &[(Color32, &str)]) -> Response {
    let p = Palette::of(ui);
    let side = 24.0;
    let gap = 8.0;
    let (rect, mut group) = ui.allocate_exact_size(vec2(choices.len() as f32 * (side + gap) - gap, CONTROL_HEIGHT), Sense::hover());
    group.widget_info(|| WidgetInfo::labeled(Role::RadioGroup, ui.is_enabled(), name));
    for (index, (color, label)) in choices.iter().enumerate() {
        let cell = Rect::from_min_size(pos2(rect.left() + index as f32 * (side + gap), rect.center().y - side / 2.0), Vec2::splat(side));
        let response = ui.interact(cell, group.id.with(index), Sense::click());
        if response.clicked() && *chosen != Some(index) {
            *chosen = Some(index);
            group.mark_changed();
        }
        let selected = *chosen == Some(index);
        response.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), selected, format!("{name}: {label}")));
        ui.painter().rect(cell, RADIUS, dim(ui, *color), Stroke::new(1.0, p.bright.gamma_multiply(0.16)), StrokeKind::Inside);
        if selected {
            ui.painter().rect_stroke(cell.expand(3.0), CornerRadius::same(6), Stroke::new(1.5, p.bright), StrokeKind::Inside);
            ui.painter().text(cell.center(), Align2::CENTER_CENTER, icon::CHECK, fonts::icons(12.0), crate::theme::readable_on(*color));
        } else if response.hovered() {
            ui.painter().rect_stroke(cell.expand(3.0), CornerRadius::same(6), Stroke::new(1.0, p.muted), StrokeKind::Inside);
        }
        focus_ring(ui, &response, cell.expand(1.0));
        response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(*label);
    }
    group
}

/// A choice between small pictures, each with its name under it. `draw` paints one in the color it is given.
pub fn tiles<T: PartialEq + Copy>(
    ui: &mut Ui,
    name: &str,
    value: &mut T,
    choices: &[(T, &str)],
    size: Vec2,
    draw: impl Fn(&egui::Painter, Rect, T, Color32),
) -> Response {
    let p = Palette::of(ui);
    let below = 22.0;
    let row = ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
        let mut changed = false;
        for (index, (choice, label)) in choices.iter().enumerate() {
            let (rect, response) = ui.allocate_exact_size(size + vec2(0.0, below), Sense::click());
            let selected = *value == *choice;
            response.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), selected, format!("{name}: {label}")));
            let picture = Rect::from_min_size(rect.min, size);
            let hot = hot(ui, &response);
            let edge = if selected { p.accent } else { mix(p.edge, p.muted, hot) };
            ui.painter().rect(picture, RADIUS, dim(ui, p.control), Stroke::new(if selected { 1.5 } else { 1.0 }, edge), StrokeKind::Inside);
            draw(ui.painter(), picture.shrink(6.0), *choice, dim(ui, if selected { p.accent } else { mix(p.muted, p.text, hot) }));
            let color = if selected { p.bright } else { p.muted };
            let at = pos2(picture.center().x, rect.bottom());
            ui.painter().text(at, Align2::CENTER_BOTTOM, *label, fonts::regular(fonts::SMALL), dim(ui, color));
            focus_ring(ui, &response, picture);
            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() && !selected {
                *value = choices[index].0;
                changed = true;
            }
        }
        changed
    });
    let mut response = row.response;
    if row.inner {
        response.mark_changed();
    }
    response
}

/// Opens a picker for any colour. `changed()` is set each time the colour moves.
pub fn color_button(ui: &mut Ui, name: &str, color: &mut Color32) -> Response {
    let mut response = icon_button(ui, icon::PALETTE, name);
    let mut changed = false;
    Popup::menu(&response).id(response.id.with("picker")).gap(4.0).close_behavior(PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.spacing_mut().slider_width = 220.0;
        changed = egui::color_picker::color_picker_color32(ui, color, egui::color_picker::Alpha::Opaque);
    });
    if changed {
        response.mark_changed();
    }
    response
}

/// A one-line text box.
pub fn text_field(ui: &mut Ui, name: &str, text: &mut String, hint: &str, width: f32) -> Response {
    field(ui, name, text, hint, width, false)
}

/// A text box that shows dots.
pub fn secret_field(ui: &mut Ui, name: &str, text: &mut String, hint: &str, width: f32) -> Response {
    field(ui, name, text, hint, width, true)
}

fn field(ui: &mut Ui, name: &str, text: &mut String, hint: &str, width: f32, secret: bool) -> Response {
    let p = Palette::of(ui);
    let width = width.min(ui.available_width().max(60.0));
    let (rect, whole) = ui.allocate_exact_size(vec2(width, CONTROL_HEIGHT), Sense::click());
    let line = ui.text_style_height(&egui::TextStyle::Body);
    let inner = Rect::from_center_size(rect.center(), vec2(width - 22.0, line));
    let edit = egui::TextEdit::singleline(text)
        .hint_text(egui::RichText::new(hint).color(p.muted))
        .password(secret)
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::ZERO)
        .desired_width(inner.width())
        .text_color(p.bright);
    let background = ui.painter().add(egui::Shape::Noop);
    // Beside the row it stands in, so that the row goes on after the box and not after the words in it.
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(layout));
    let response = inside.add(edit).accessible_name(name);
    if whole.on_hover_cursor(CursorIcon::Text).clicked() {
        response.request_focus();
    }
    let edge = if response.has_focus() {
        p.accent
    } else if response.hovered() {
        p.muted
    } else {
        p.edge
    };
    ui.painter().set(
        background,
        egui::epaint::RectShape::new(rect, RADIUS, dim(ui, p.control), Stroke::new(1.0, dim(ui, edge)), StrokeKind::Inside),
    );
    response
}

/// An entry in the navigation.
pub fn nav_item(ui: &mut Ui, glyph: &str, label: &str, selected: bool, compact: bool) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Tab, ui.is_enabled(), selected, label));
    let hot = hot(ui, &response);
    let fill = if selected { p.selected } else { p.hover.gamma_multiply(hot) };
    ui.painter().rect_filled(rect, RADIUS, fill);
    let glyph_x = if compact { rect.center().x } else { rect.left() + 20.0 };
    let glyph_color = if selected { p.accent } else { mix(p.muted, p.bright, hot) };
    ui.painter().text(pos2(glyph_x, rect.center().y), Align2::CENTER_CENTER, glyph, fonts::icons(16.0), glyph_color);
    if !compact {
        let ink = if selected { p.bright } else { mix(p.text, p.bright, hot) };
        ui.painter().text(pos2(rect.left() + 40.0, rect.center().y), Align2::LEFT_CENTER, label, fonts::regular(fonts::BODY), ink);
    }
    focus_ring(ui, &response, rect.shrink(2.0));
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    if compact { response.on_hover_text(label) } else { response }
}

/// Tabs under a page title. A line marks the open one.
pub fn tabs<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, choices: &[(T, &str)]) -> bool {
    let p = Palette::of(ui);
    let mut changed = false;
    let row = ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(20.0, 0.0);
        for (choice, text) in choices {
            let selected = *value == *choice;
            let font = if selected { fonts::semibold(fonts::BODY) } else { fonts::regular(fonts::BODY) };
            let galley = ui.painter().layout_no_wrap((*text).to_owned(), font, Color32::PLACEHOLDER);
            let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x, 34.0), Sense::click());
            response.widget_info(|| WidgetInfo::selected(Role::Tab, ui.is_enabled(), selected, *text));
            let hot = hot(ui, &response);
            ui.painter().galley(rect.center() - galley.size() / 2.0, galley, if selected { p.bright } else { mix(p.muted, p.bright, hot) });
            if selected {
                let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.right_bottom());
                ui.painter().rect_filled(line, CornerRadius::ZERO, p.accent);
            }
            focus_ring(ui, &response, rect);
            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() && !selected {
                *value = *choice;
                changed = true;
            }
        }
    });
    ui.painter().hline(ui.max_rect().x_range(), row.response.rect.bottom(), Stroke::new(1.0, p.line));
    ui.add_space(8.0);
    changed
}

/// A level meter. `level` and `peak` go from 0 to 1.
pub fn meter(ui: &mut Ui, level: f32, peak: f32, size: Vec2) -> Response {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let vertical = size.y > size.x;
    let radius = CornerRadius::same((size.min_elem() / 2.0).min(2.0) as u8);
    let part = |from: f32, to: f32| -> Rect {
        if vertical {
            Rect::from_min_max(
                pos2(rect.left(), egui::lerp(rect.bottom()..=rect.top(), to)),
                pos2(rect.right(), egui::lerp(rect.bottom()..=rect.top(), from)),
            )
        } else {
            Rect::from_min_max(pos2(egui::lerp(rect.x_range(), from), rect.top()), pos2(egui::lerp(rect.x_range(), to), rect.bottom()))
        }
    };
    ui.painter().rect_filled(rect, radius, p.track);
    let level = level.clamp(0.0, 1.0);
    if level > 0.003 {
        ui.painter().rect_filled(part(0.0, level), radius, if level > 0.92 { p.bad } else { p.good });
    }
    let peak = peak.clamp(0.0, 1.0);
    if peak > 0.01 {
        let color = if peak > 0.92 { p.bad } else { p.bright };
        ui.painter().rect_filled(part((peak - 0.012).max(0.0), peak), CornerRadius::ZERO, color);
    }
    response
}

/// Text that opens something, inside a sentence or at the end of a row.
pub fn link(ui: &mut Ui, text: &str) -> Response {
    let p = Palette::of(ui);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), fonts::regular(fonts::BODY), Color32::PLACEHOLDER);
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Link, ui.is_enabled(), text));
    let ink = dim(ui, if response.hovered() { p.accent_hover } else { p.accent });
    ui.painter().galley(rect.min, galley, ink);
    if response.hovered() {
        ui.painter().hline(rect.x_range(), rect.bottom() - 1.0, Stroke::new(1.0, ink));
    }
    focus_ring(ui, &response, rect);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// A small dot that shows a state next to its words.
pub fn dot(ui: &Ui, center: Pos2, color: Color32) {
    ui.painter().circle_filled(center, 3.5, color);
}

/// The id a control inside a named scope will get, for tests and focus moves.
pub fn control_id(scope: Id, name: &str) -> Id {
    scope.with(name)
}
