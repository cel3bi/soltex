//! Pages, sections and rows.

use egui::accesskit::Role;
use egui::{
    Align, Align2, Color32, CursorIcon, Frame, Id, Layout, Margin, Rect, Response, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2,
    WidgetInfo, pos2, vec2,
};

use crate::theme::{Palette, RADIUS, mix};
use crate::{controls, fonts, icon};

/// Widest a page of settings gets. Beyond this, rows are hard to follow across.
pub const PAGE_WIDTH: f32 = 860.0;
/// Below this row width, wide controls go under their text.
const STACK_BELOW: f32 = 460.0;

/// A scrolling page with a title. `wide` pages (mixers, curves) use all the room.
pub fn page<R>(ui: &mut Ui, title: &str, wide: bool, actions: impl FnOnce(&mut Ui), content: impl FnOnce(&mut Ui) -> R) -> R {
    let p = Palette::of(ui);
    let side = if ui.available_width() < 640.0 { 20 } else { 36 };
    let output = ScrollArea::vertical().id_salt(title).auto_shrink([false, false]).show(ui, |ui| {
        Frame::new()
            .inner_margin(Margin { left: side, right: side, top: 26, bottom: 40 })
            .show(ui, |ui| {
                let width = ui.available_width();
                ui.set_max_width(if wide { width.min(1500.0) } else { width.min(PAGE_WIDTH) });
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let heading = ui.add(egui::Label::new(egui::RichText::new(title).font(fonts::light(fonts::TITLE)).color(p.bright)));
                    ui.ctx().accesskit_node_builder(heading.id, |node| node.set_role(Role::Heading));
                    ui.with_layout(Layout::right_to_left(Align::Center), actions);
                });
                ui.add_space(10.0);
                content(ui)
            })
            .inner
    });
    output.inner
}

/// A heading above a group of rows. `caption` sits beside it ("Inspired by TranslucentTB").
pub fn section(ui: &mut Ui, title: &str, caption: &str) -> Response {
    let p = Palette::of(ui);
    ui.add_space(18.0);
    let wide = |text: &str, font| ui.painter().layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER).size().x;
    let beside = wide(title, fonts::semibold(fonts::SECTION)) + ui.spacing().item_spacing.x + wide(caption, fonts::regular(fonts::SMALL))
        <= ui.available_width();
    let response = ui
        .horizontal(|ui| {
            let heading = ui.add(egui::Label::new(egui::RichText::new(title).font(fonts::semibold(fonts::SECTION)).color(p.bright)));
            ui.ctx().accesskit_node_builder(heading.id, |node| node.set_role(Role::Heading));
            if !caption.is_empty() && beside {
                hint(ui, caption);
            }
        })
        .response;
    if !caption.is_empty() && !beside {
        ui.add_space(-4.0);
        hint(ui, caption);
    }
    ui.add_space(4.0);
    reveal_here(ui, title, response.rect);
    response
}

/// Small grey text that explains something.
pub fn hint(ui: &mut Ui, text: &str) -> Response {
    let p = Palette::of(ui);
    ui.add(egui::Label::new(egui::RichText::new(text).font(fonts::regular(fonts::SMALL)).color(p.muted)).wrap())
}

pub fn hairline(ui: &mut Ui) {
    let p = Palette::of(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0, p.line);
}

/// One setting: words on the left, its control on the right, a hairline under it.
#[must_use = "call show"]
pub struct Row<'a> {
    title: &'a str,
    hint: &'a str,
    anchor: Option<&'a str>,
    icon: Option<&'a str>,
    picture: Option<egui::TextureId>,
    tint: Option<Color32>,
    indent: f32,
    line: bool,
    status: Option<(Color32, &'a str)>,
}

impl<'a> Row<'a> {
    pub fn new(title: &'a str) -> Self {
        Self { title, hint: "", anchor: None, icon: None, picture: None, tint: None, indent: 0.0, line: true, status: None }
    }
    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }
    /// The name search uses to find this row. The title is used when none is given.
    pub fn anchor(mut self, anchor: &'a str) -> Self {
        self.anchor = Some(anchor);
        self
    }
    pub fn icon(mut self, icon: &'a str) -> Self {
        self.icon = Some(icon);
        self
    }
    /// The colour of the icon, for one that says how things are.
    pub fn tint(mut self, color: Color32) -> Self {
        self.tint = Some(color);
        self
    }
    /// An app's own icon; `glyph` stands in while there is none.
    pub fn picture(mut self, picture: Option<egui::TextureId>, glyph: &'a str) -> Self {
        (self.picture, self.icon) = (picture, Some(glyph));
        self
    }
    /// Belongs to the row above.
    pub fn child(mut self) -> Self {
        self.indent = 20.0;
        self
    }
    pub fn last(mut self) -> Self {
        self.line = false;
        self
    }
    /// A coloured line under the title: what just happened to this setting.
    pub fn status(mut self, color: Color32, text: &'a str) -> Self {
        self.status = Some((color, text));
        self
    }

    pub fn show<R>(self, ui: &mut Ui, control: impl FnOnce(&mut Ui) -> R) -> R {
        let p = Palette::of(ui);
        ui.spacing_mut().item_spacing.y = 0.0;
        let anchor = self.anchor.unwrap_or(self.title);
        let id = ui.make_persistent_id(("row", anchor));
        let full = ui.available_width();
        let left = self.indent + if self.icon.is_some() { 36.0 } else { 0.0 };
        let known: Option<(f32, Vec2)> = ui.ctx().data(|d| d.get_temp(id));
        let known = known.filter(|(width, _)| *width == full).map(|(_, size)| size);
        let control_size = known.unwrap_or(vec2(120.0, 32.0));
        let stacked = full < STACK_BELOW && control_size.x > 110.0;
        let text_width = if stacked { full - left } else { (full - left - control_size.x - 24.0).max(120.0) };
        let layout = |text: &str, size: f32, color: Color32| ui.painter().layout(text.to_owned(), fonts::regular(size), color, text_width);
        let ink = if ui.is_enabled() { p.text } else { p.text.gamma_multiply(0.5) };
        let title = layout(self.title, fonts::BODY, ink);
        let hint = (!self.hint.is_empty()).then(|| layout(self.hint, fonts::SMALL, p.muted));
        let status = self.status.filter(|(_, text)| !text.is_empty()).map(|(color, text)| layout(text, fonts::SMALL, color));
        let text_height = title.size().y + [&hint, &status].into_iter().flatten().map(|g| g.size().y + 2.0).sum::<f32>();
        let pad = 11.0;
        let inner =
            if stacked { text_height + 8.0 + control_size.y } else { text_height.max(control_size.y.min(32.0)).max(control_size.y) };
        let (rect, response) = ui.allocate_exact_size(vec2(full, inner + pad * 2.0), Sense::hover());
        flash(ui, anchor, rect);

        let mut y = if stacked { rect.top() + pad } else { rect.center().y - text_height / 2.0 };
        let icon_y = if stacked { y + text_height / 2.0 } else { rect.center().y };
        if let Some(picture) = self.picture {
            let place = Rect::from_center_size(pos2(rect.left() + self.indent + 12.0, icon_y), Vec2::splat(24.0));
            ui.painter().image(picture, place, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else if let Some(glyph) = self.icon {
            ui.painter().text(
                pos2(rect.left() + self.indent + 12.0, icon_y),
                Align2::CENTER_CENTER,
                glyph,
                fonts::icons(16.0),
                self.tint.unwrap_or(p.muted),
            );
        }
        let x = rect.left() + left;
        for (index, galley) in [Some(title), hint, status].into_iter().flatten().enumerate() {
            if index > 0 {
                y += 2.0;
            }
            let height = galley.size().y;
            ui.painter().galley(pos2(x, y), galley, p.text);
            y += height;
        }
        response.widget_info(|| {
            let status = self.status.map_or("", |(_, text)| text);
            let parts: Vec<&str> = [self.title, self.hint, status].into_iter().filter(|part| !part.is_empty()).collect();
            WidgetInfo::labeled(Role::Label, true, parts.join(". "))
        });

        // The first time at a width, the control is measured with all the room there is: it may make do with less.
        let room = if known.is_some() { control_size.x.min(full - left) } else { full - left };
        // Only as high as the control, which would otherwise count the height of the words as its own.
        let control_rect = if stacked {
            Rect::from_min_size(pos2(x, y + 8.0), vec2(room, control_size.y))
        } else {
            let top = rect.center().y - control_size.y / 2.0;
            Rect::from_min_max(pos2(rect.right() - room, top), pos2(rect.right(), top + control_size.y))
        };
        // A fixed id: the keyboard stays on this control when a message appears above the row.
        let mut child = ui.new_child(UiBuilder::new().scope_id(id).max_rect(control_rect).layout(Layout::right_to_left(Align::Center)));
        let result = control(&mut child);
        let used = child.min_rect().size().ceil();
        if known != Some(used) {
            // What grew may have been held back by the room it had, so it is measured afresh.
            if known.is_some_and(|known| used.x > known.x) {
                ui.ctx().data_mut(|d| d.remove::<(f32, Vec2)>(id));
            } else {
                ui.ctx().data_mut(|d| d.insert_temp(id, (full, used)));
            }
            ui.ctx().request_discard("row control size");
        }
        if self.line {
            ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        }
        result
    }

    /// The usual row: a switch. Returns true when it was flipped.
    pub fn switch(self, ui: &mut Ui, on: &mut bool) -> bool {
        let title = self.title;
        self.show(ui, |ui| controls::switch(ui, on, title).changed())
    }
}

/// A row that opens to show more rows. `control` sits before the chevron.
pub fn expander<R>(
    ui: &mut Ui,
    title: &str,
    hint: &str,
    open: &mut bool,
    control: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    Row::new(title).hint(hint).last().show(ui, |ui| {
        let name = if *open { format!("Close {title}") } else { format!("Open {title}") };
        if controls::icon_button(ui, if *open { icon::CHEVRON_UP } else { icon::CHEVRON_DOWN }, &name).clicked() {
            *open = !*open;
        }
        control(ui);
    });
    // Several open ones may have rows of the same name.
    let result = open.then(|| ui.push_id(title, |ui| inset(ui, body)).inner);
    hairline(ui);
    result
}

/// What a row opens to: a quieter area under it.
pub fn inset<R>(ui: &mut Ui, body: impl FnOnce(&mut Ui) -> R) -> R {
    let p = Palette::of(ui);
    let frame = Frame::new().fill(p.inset).corner_radius(RADIUS).inner_margin(Margin::symmetric(16, 2));
    let result = frame
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            body(ui)
        })
        .inner;
    ui.add_space(10.0);
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Good,
    Warn,
    Bad,
}

/// A line that tells the person something happened or needs them, with room for a button.
pub fn notice(ui: &mut Ui, tone: Tone, text: &str, action: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui);
    let (color, glyph) = match tone {
        Tone::Info => (p.text, icon::INFO),
        Tone::Good => (p.good, icon::CHECK),
        Tone::Warn => (p.warn, icon::WARNING),
        Tone::Bad => (p.bad, icon::ERROR),
    };
    // Never the accent for plain information: a red one would look like something went wrong.
    let around = if tone == Tone::Info { p.muted } else { color };
    let response = Frame::new()
        .fill(mix(p.canvas, around, 0.10))
        .stroke(Stroke::new(1.0, mix(p.canvas, around, 0.35)))
        .corner_radius(RADIUS)
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                let (at, _) = ui.allocate_exact_size(vec2(18.0, 32.0), Sense::hover());
                ui.painter().text(at.center(), Align2::CENTER_CENTER, glyph, fonts::icons(14.0), color);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    action(ui);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(text).color(p.text)).wrap());
                    });
                });
            });
        })
        .response;
    ui.ctx().accesskit_node_builder(response.id, |node| node.set_live(egui::accesskit::Live::Polite));
    ui.add_space(8.0);
}

/// Things side by side in equal parts, a gap apart. Unlike `Ui::columns`, text isn't stretched to both edges.
pub fn columns<R>(ui: &mut Ui, count: usize, gap: f32, content: impl FnOnce(&mut [Ui]) -> R) -> R {
    let (width, start) = (ui.available_width(), ui.cursor().min);
    let each = (width - gap * (count as f32 - 1.0)) / count as f32;
    let mut parts: Vec<Ui> = (0..count)
        .map(|index| {
            let rect = Rect::from_min_size(start + vec2(index as f32 * (each + gap), 0.0), vec2(each, ui.available_height()));
            let mut part = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::LEFT)));
            part.set_width(each);
            part
        })
        .collect();
    let result = content(&mut parts);
    let height = parts.iter().map(|part| part.min_size().y).fold(0.0, f32::max);
    ui.advance_cursor_after_rect(Rect::from_min_size(start, vec2(width, height)));
    result
}

/// A block of page content with its own surface: a curve editor, a mixer strip.
pub fn panel<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    let p = Palette::of(ui);
    Frame::new().fill(p.inset).stroke(Stroke::new(1.0, p.line)).corner_radius(RADIUS).inner_margin(Margin::same(16)).show(ui, content).inner
}

/// A big reading with a small name under it (temperature, speed, use).
pub fn reading(ui: &mut Ui, value: &str, unit: &str, name: &str) -> Response {
    let p = Palette::of(ui);
    let big = ui.painter().layout_no_wrap(value.to_owned(), fonts::light(28.0), p.bright);
    let small = ui.painter().layout_no_wrap(unit.to_owned(), fonts::regular(fonts::SMALL), p.muted);
    let label = ui.painter().layout_no_wrap(name.to_owned(), fonts::regular(fonts::SMALL), p.muted);
    // Words without a number, such as "No fan", start where the name under them does.
    let gap = if value.is_empty() { 0.0 } else { 4.0 };
    let width = (big.size().x + gap + small.size().x).max(label.size().x);
    let (rect, response) = ui.allocate_exact_size(vec2(width, big.size().y + label.size().y), Sense::hover());
    let baseline = rect.top() + big.size().y;
    let big_width = big.size().x;
    ui.painter().galley(rect.min, big, p.bright);
    ui.painter().galley(pos2(rect.left() + big_width + gap, baseline - small.size().y - 4.0), small, p.muted);
    ui.painter().galley(pos2(rect.left(), baseline), label, p.muted);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{name}: {}", format!("{value} {unit}").trim())));
    response
}

/// Whole-row button that goes somewhere, with a chevron.
pub fn link_row(ui: &mut Ui, glyph: &str, title: &str, hint: &str) -> Response {
    let p = Palette::of(ui);
    let height = if hint.is_empty() { 48.0 } else { 58.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), title));
    if response.hovered() {
        ui.painter().rect_filled(rect, RADIUS, p.hover);
    }
    ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), Align2::CENTER_CENTER, glyph, fonts::icons(16.0), p.muted);
    let area = Rect::from_min_max(pos2(rect.left() + 40.0, rect.top()), pos2(rect.right() - 36.0, rect.bottom()));
    if hint.is_empty() {
        controls::clipped_text(ui, area, title, fonts::regular(fonts::BODY), p.text);
    } else {
        let split = rect.center().y;
        controls::clipped_text(
            ui,
            Rect::from_min_max(pos2(area.left(), split - 21.0), pos2(area.right(), split)),
            title,
            fonts::regular(fonts::BODY),
            p.text,
        );
        controls::clipped_text(
            ui,
            Rect::from_min_max(pos2(area.left(), split), pos2(area.right(), split + 18.0)),
            hint,
            fonts::regular(fonts::SMALL),
            p.muted,
        );
    }
    ui.painter().text(pos2(rect.right() - 16.0, rect.center().y), Align2::CENTER_CENTER, icon::CHEVRON_RIGHT, fonts::icons(10.0), p.muted);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
    controls::focus_ring(ui, &response, rect.shrink(2.0));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

#[derive(Clone)]
struct Reveal {
    anchor: String,
    started: Option<f64>,
}

fn reveal_id() -> Id {
    Id::unique("soltex-reveal")
}

/// Asks before something big. `None` while the question is open.
pub fn confirm(ctx: &egui::Context, title: &str, text: &str, action: &str, danger: bool) -> Option<bool> {
    ask(ctx, title, text, action, "Cancel", danger)
}

/// As [`confirm`], for a question whose no does something too. Escape means no.
pub fn ask(ctx: &egui::Context, title: &str, text: &str, action: &str, other: &str, danger: bool) -> Option<bool> {
    let p = Palette::from_ctx(ctx);
    let id = egui::Id::unique("confirm");
    let first = !ctx.data(|d| d.get_temp::<bool>(id).unwrap_or(false));
    ctx.data_mut(|d| d.insert_temp(id, true));
    let mut answer = None;
    let modal = egui::Modal::new(id)
        .frame(Frame::new().fill(p.raised).stroke((1.0, p.edge)).corner_radius(8).inner_margin(24))
        .backdrop_color(Color32::from_black_alpha(110))
        .show(ctx, |ui| {
            let width = 400.0_f32.min(ctx.content_rect().width() - 80.0);
            ui.set_width(width);
            ui.add(egui::Label::new(egui::RichText::new(title).font(fonts::semibold(16.0)).color(p.bright)).wrap());
            ui.add_space(8.0);
            ui.add(egui::Label::new(egui::RichText::new(text).font(fonts::regular(fonts::BODY)).color(p.text)).wrap());
            ui.add_space(20.0);
            ui.allocate_ui_with_layout(vec2(width, crate::theme::CONTROL_HEIGHT), Layout::right_to_left(Align::Center), |ui| {
                let cancel = controls::Button::new(other).show(ui);
                let go = controls::Button::new(action);
                let go = if danger { go.danger() } else { go.primary() }.show(ui);
                if first {
                    // Enter must never do something dangerous by itself.
                    if danger { &cancel } else { &go }.request_focus();
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
                if go.clicked() {
                    answer = Some(true);
                }
            });
        });
    if answer.is_none() && modal.should_close() {
        answer = Some(false);
    }
    if answer.is_some() {
        ctx.data_mut(|d| d.remove::<bool>(id));
    }
    answer
}

/// Scrolls the row or section called `anchor` into view and flashes it the next time it is drawn.
pub fn reveal(ctx: &egui::Context, anchor: &str) {
    ctx.data_mut(|d| d.insert_temp(reveal_id(), Reveal { anchor: anchor.to_owned(), started: None }));
    ctx.request_repaint();
}

/// True while a [`reveal`] waits for its row. Pages use it to open the tab or expander that holds the row.
pub fn is_revealing(ctx: &egui::Context, anchor: &str) -> bool {
    ctx.data(|d| d.get_temp::<Reveal>(reveal_id())).is_some_and(|r| r.started.is_none() && r.anchor == anchor)
}

/// As [`is_revealing`] for something that has no place of its own, such as a tab: it counts as found.
pub fn revealed(ctx: &egui::Context, anchor: &str) -> bool {
    let found = is_revealing(ctx, anchor);
    if found {
        ctx.data_mut(|d| d.remove::<Reveal>(reveal_id()));
    }
    found
}

fn reveal_here(ui: &Ui, anchor: &str, rect: Rect) {
    let wide = Rect::from_x_y_ranges(ui.max_rect().x_range(), rect.y_range());
    flash(ui, anchor, wide);
}

fn flash(ui: &Ui, anchor: &str, rect: Rect) {
    const SECONDS: f64 = 1.6;
    let Some(mut reveal) = ui.ctx().data(|d| d.get_temp::<Reveal>(reveal_id())) else { return };
    if reveal.anchor != anchor {
        return;
    }
    let now = ui.input(|i| i.time);
    let started = *reveal.started.get_or_insert_with(|| {
        ui.scroll_to_rect(rect, Some(Align::Center));
        now
    });
    let age = now - started;
    if age > SECONDS {
        ui.ctx().data_mut(|d| d.remove::<Reveal>(reveal_id()));
        return;
    }
    ui.ctx().data_mut(|d| d.insert_temp(reveal_id(), reveal));
    let p = Palette::of(ui);
    let strength = (1.0 - (age / SECONDS) as f32).clamp(0.0, 1.0);
    ui.painter().rect_filled(rect.expand2(vec2(8.0, 0.0)), RADIUS, p.accent.gamma_multiply(0.16 * strength));
    ui.ctx().request_repaint();
}
