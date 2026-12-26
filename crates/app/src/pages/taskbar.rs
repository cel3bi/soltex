//! The Taskbar page's own rows: how the taskbar looks in each state, its details, and what Windows keeps itself.

use std::sync::Arc;

use egui::{Color32, Ui};
use soltex_taskbar::catalog::{self, edit};
use soltex_taskbar::{TaskbarSettings, TaskbarState, TaskbarStateLook, TaskbarStatus, auto_hide};
use soltex_ui::{Button, Palette, Row, Slider, Tone, color_button, expander, hint, is_revealing, notice, select, swatches, switch};

use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::settings::Destination;

/// What Windows said about auto-hide; `None` when there is no taskbar to ask.
struct AutoHide {
    on: Option<bool>,
    /// What was asked for, when this answers a change.
    wanted: Option<bool>,
}

#[derive(Default)]
pub struct TaskbarPanel {
    open: Vec<TaskbarState>,
    /// A look while its slider or colour is dragged. It is saved once the mouse button is up.
    draft: Option<(TaskbarState, TaskbarStateLook)>,
    auto_hide: Option<AutoHide>,
    asked: Option<bool>,
    work: Job<AutoHide>,
}

fn rgb(color: u32) -> Color32 {
    Color32::from_rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
}

fn number(color: Color32) -> u32 {
    u32::from(color.r()) << 16 | u32::from(color.g()) << 8 | u32::from(color.b())
}

impl TaskbarPanel {
    pub fn read_auto_hide(&mut self, app: &App) {
        if self.asked.is_none() && !self.work.running() {
            self.work.start(app, || AutoHide { on: auto_hide::is_on(), wanted: None });
        }
    }

    pub fn look(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let settings = app.taskbar();
        let status = app.taskbar_status();
        if let Some(text) = status.look_note(&settings) {
            note(ui, app, &status, text);
        }
        if self.draft.is_some() && !ui.input(|input| input.pointer.any_down()) {
            self.save_draft(app, &settings);
        }
        let settings = app.taskbar();
        ui.add_enabled_ui(status.usable(), |ui| {
            for info in &catalog::STATES {
                self.state(ui, app, &settings, &status, info);
            }
        });
    }

    fn save_draft(&mut self, app: &App, settings: &TaskbarSettings) {
        if let Some((state, look)) = self.draft.take() {
            app.set_taskbar(settings.clone().with_state(state, |_| look));
        }
    }

    fn state(&mut self, ui: &mut Ui, app: &App, settings: &TaskbarSettings, status: &TaskbarStatus, info: &catalog::StateInfo) {
        let state = info.state;
        let look = self.draft.filter(|(draft, _)| *draft == state).map_or_else(|| settings.look(state), |(_, look)| look);
        let mut open = self.open.contains(&state) || is_revealing(ui.ctx(), info.title);
        let mut enabled = look.enabled;
        let toggle = |ui: &mut Ui| {
            if let Some(name) = info.switch_name {
                switch(ui, &mut enabled, name);
            }
        };
        let mut next = look;
        let mut dragged = None;
        expander(ui, info.title, &catalog::row_summary(state, look), &mut open, toggle, |ui| {
            ui.add_space(8.0);
            hint(ui, info.description);
            let mut kind = look.kind;
            let styles: Vec<_> = catalog::STYLES.iter().map(|(name, kind)| (*kind, (*name).to_owned())).collect();
            Row::new(catalog::STYLE_LABEL).show(ui, |ui| {
                if select(ui, catalog::STYLE_LABEL, &mut kind, &styles, 180.0).changed() {
                    next = edit::style(look, kind);
                }
            });
            if look.kind.has_color() {
                Row::new(catalog::COLOR_LABEL).show(ui, |ui| color_row(ui, look, status.accent, &mut next, &mut dragged));
            }
            if look.kind.has_opacity() {
                Row::new(catalog::OPACITY_LABEL).show(ui, |ui| {
                    let mut percent = catalog::opacity(look.color) as f32;
                    let slider = Slider::new(catalog::OPACITY_LABEL, 0.0..=100.0).step(1.0).reading(|value| format!("{value:.0}%"));
                    if slider.show(ui, &mut percent).changed() {
                        dragged = Some(edit::opacity(look, percent.round() as u32));
                    }
                });
            }
            let mut line = look.line;
            if Row::new(catalog::LINE_LABEL).last().switch(ui, &mut line) {
                next = edit::line(look, line);
            }
        });
        if enabled != look.enabled {
            next.enabled = enabled;
        }
        self.open.retain(|open| *open != state);
        if open {
            self.open.push(state);
        }
        if let Some(look) = dragged {
            // The keyboard changes a value in steps, so nothing is being dragged: the next frame saves it.
            self.draft = Some((state, look));
            ui.ctx().request_repaint();
        } else if next != look {
            self.draft = None;
            app.set_taskbar(settings.clone().with_state(state, |_| next));
        }
    }

    pub fn details(&mut self, ui: &mut Ui, app: &Arc<App>) {
        let settings = app.taskbar();
        let status = app.taskbar_status();
        if let Some(text) = status.details_note(&settings) {
            note(ui, app, &status, text);
        }
        ui.add_enabled_ui(status.usable(), |ui| {
            for (index, tweak) in catalog::TWEAKS.iter().enumerate() {
                let row = Row::new(tweak.title).hint(tweak.description);
                let row = if index + 1 == catalog::TWEAKS.len() { row.last() } else { row };
                let mut choice = catalog::choice_index(tweak, &settings.tweaks);
                let changed = if tweak.switch {
                    let mut on = choice == 0;
                    let changed = row.switch(ui, &mut on);
                    choice = usize::from(!on);
                    changed
                } else {
                    let labels: Vec<_> = tweak.options.iter().enumerate().map(|(index, option)| (index, option.label.to_owned())).collect();
                    row.show(ui, |ui| select(ui, tweak.title, &mut choice, &labels, 180.0).changed())
                };
                if changed {
                    app.set_taskbar(settings.clone().with_tweak(tweak, choice));
                }
            }
        });
    }

    /// Auto-hide and scroll for volume, above the settings of the Behavior section.
    pub fn behavior(&mut self, ui: &mut Ui, app: &Arc<App>) {
        if let Some(answer) = self.work.take() {
            if answer.wanted.is_some() && answer.on != answer.wanted {
                app.log(Tone::Warn, "Taskbar", catalog::AUTO_HIDE_FAILED);
            }
            self.asked = None;
            self.auto_hide = Some(answer);
        } else if !self.work.running() {
            self.asked = None;
        }
        let p = Palette::of(ui);
        let known = self.auto_hide.as_ref();
        let status = match known {
            Some(AutoHide { on: None, .. }) => catalog::AUTO_HIDE_UNAVAILABLE,
            Some(AutoHide { on, wanted: Some(wanted) }) if *on != Some(*wanted) => catalog::AUTO_HIDE_FAILED,
            _ => "",
        };
        let answered = known.and_then(|answer| answer.on);
        let mut on = self.asked.or(answered).unwrap_or(false);
        ui.add_enabled_ui(answered.is_some() && self.asked.is_none(), |ui| {
            if Row::new(catalog::AUTO_HIDE_TITLE).hint(catalog::AUTO_HIDE_DESCRIPTION).status(p.warn, status).switch(ui, &mut on) {
                self.asked = Some(on);
                self.work.start(app, move || AutoHide { on: auto_hide::set(on), wanted: Some(on) });
            }
        });

        let settings = app.taskbar();
        let taskbar = app.taskbar_status();
        let mut scroll = settings.scroll_volume;
        let problem = taskbar.scroll_volume_note(&settings).unwrap_or_default();
        ui.add_enabled_ui(!app.separate || taskbar.usable(), |ui| {
            if Row::new(catalog::SCROLL_VOLUME_TITLE)
                .hint(catalog::SCROLL_VOLUME_DESCRIPTION)
                .status(p.warn, problem)
                .switch(ui, &mut scroll)
            {
                app.set_taskbar(TaskbarSettings { scroll_volume: scroll, ..settings });
            }
        });
    }
}

/// The palette, Windows' accent colour, and any other.
fn color_row(ui: &mut Ui, look: TaskbarStateLook, accent: u32, next: &mut TaskbarStateLook, dragged: &mut Option<TaskbarStateLook>) {
    let mut colors: Vec<(Color32, &str)> = catalog::PALETTE.iter().map(|(name, color)| (rgb(*color), *name)).collect();
    let accent_at = colors.len();
    colors.push((rgb(accent), catalog::ACCENT_COLOR));
    let mut chosen =
        if look.use_accent { Some(accent_at) } else { catalog::PALETTE.iter().position(|(_, color)| *color == look.color & 0xFF_FFFF) };
    let mut custom = rgb(if look.use_accent { accent } else { look.color });
    if color_button(ui, "Custom color", &mut custom).changed() {
        *dragged = Some(edit::color(look, number(custom)));
    }
    if chosen.is_none() {
        chosen = Some(colors.len());
        colors.push((custom, catalog::CUSTOM_COLOR));
    }
    if swatches(ui, catalog::COLOR_LABEL, &mut chosen, &colors).changed()
        && let Some(index) = chosen
    {
        *next = if index == accent_at { edit::accent(look) } else { edit::color(look, number(colors[index].0)) };
    }
}

fn note(ui: &mut Ui, app: &App, status: &TaskbarStatus, text: &str) {
    notice(ui, if status.usable() { Tone::Warn } else { Tone::Info }, text, |ui| {
        if status.usable() && Button::new("Try again").enabled(!status.busy).show(ui).clicked() {
            app.try_taskbar_again();
        }
    });
    ui.add_space(6.0);
}

pub fn entries() -> Vec<Entry> {
    let page = Destination::Taskbar;
    let mut entries = vec![
        Entry::new(page, "Taskbar look", "Taskbar", "transparent translucent clear blur acrylic opaque color background").at("Look"),
        Entry::new(page, catalog::AUTO_HIDE_TITLE, "Taskbar, Behavior", "autohide auto hide slide away"),
        Entry::new(page, catalog::SCROLL_VOLUME_TITLE, "Taskbar, Behavior", "mouse wheel sound louder quieter"),
    ];
    entries.extend(
        catalog::STATES.iter().map(|info| Entry::new(page, info.search_title, "Taskbar, Look", &info.synonyms.join(" ")).at(info.title)),
    );
    entries.extend(catalog::TWEAKS.iter().map(|tweak| Entry::new(page, tweak.title, "Taskbar, Details", tweak.description)));
    entries
}
