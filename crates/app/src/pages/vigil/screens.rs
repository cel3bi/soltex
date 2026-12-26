//! The Screens tab: what each monitor does while the PC is locked, and how the lock screen looks.

use std::sync::Arc;

use egui::accesskit::Role;
use egui::{Align2, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2};
use soltex_ui::theme::RADIUS;
use soltex_ui::{Button, Palette, Row, Slider, clipped_text, confirm, fonts, hint, icon, link, section, segmented, select};
use soltex_vigil::config::{ClockHours, ClockPlace, IDLE, MAX_NOTE, MonitorMode, MonitorSetting, SettingsGroup, TEXT_SIZES};
use soltex_vigil::theme::{THEMES, Theme};
use soltex_vigil::{PreviewState, VigilConfig};

use super::desk::{Desk, FileFor, Preview};
use super::rows::{Range, color, time};
use super::{Tab, entry};
use crate::app::App;
use crate::search::Entry;
use crate::vigil::{Facts, Screen};

const MONITORS: &str = "While the PC is locked";
const PICTURE: &str = "Picture on that monitor";
const DARK: &str = "Go dark after";
const THEME: &str = "Look";
const ACCENT: &str = "Lock screen accent";
const BLACK: &str = "Pure black background";
const BACKDROP: &str = "Picture behind it";
const DIM: &str = "Darken the picture";
const NOTE: &str = "Note";
const CLOCK: &str = "Clock";
const PLACE: &str = "Where the clock goes";
const HOURS: &str = "Hours";
const SECONDS: &str = "Seconds";
const DATE: &str = "Date";
const SIZE: &str = "Text size on the lock screen";

pub fn entries() -> Vec<Entry> {
    let tab = Tab::Screens;
    vec![
        entry(tab, MONITORS, "monitor black off clock picture visible second screen"),
        entry(tab, DARK, "idle prompt seconds"),
        entry(tab, THEME, "lock screen theme color harbor ember fern plum graphite"),
        entry(tab, ACCENT, "color"),
        entry(tab, BLACK, "lock screen oled dark"),
        entry(tab, BACKDROP, "lock screen wallpaper photo video image"),
        entry(tab, NOTE, "lock screen message words back at"),
        entry(tab, CLOCK, "lock screen time"),
        entry(tab, HOURS, "lock screen clock 24 12"),
        entry(tab, DATE, "lock screen day"),
        entry(tab, SIZE, "lock screen bigger letters"),
    ]
}

/// The monitor the PIN shows on: the chosen one if it's connected, else Windows' main one.
pub fn prompt_screen<'a>(config: &VigilConfig, screens: &'a [Screen]) -> Option<&'a Screen> {
    let chosen = config.prompt_monitor.as_deref().and_then(|id| screens.iter().find(|screen| screen.id.eq_ignore_ascii_case(id)));
    chosen.or_else(|| screens.iter().find(|screen| screen.main)).or_else(|| screens.first())
}

fn does(mode: MonitorMode) -> &'static str {
    match mode {
        MonitorMode::Black => "Black",
        MonitorMode::PowerOff => "Turns off",
        MonitorMode::Leave => "Left visible",
        MonitorMode::Clock => "Clock",
        MonitorMode::Picture => "Picture",
    }
}

#[derive(Default)]
pub struct ScreensTab {
    /// The id of the monitor being set up.
    chosen: Option<String>,
    preview: Preview,
    resets: bool,
}

impl ScreensTab {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) {
        self.monitors(ui, app, desk, facts);
        self.look(ui, app, desk);
        ui.add_space(12.0);
        if link(ui, "Put the screens back to how they came").clicked() {
            self.resets = true;
        }
        if self.resets
            && let Some(yes) = confirm(
                ui.ctx(),
                "Put the screens back?",
                "Every monitor goes black again, and the lock screen looks how it came.",
                "Put back",
                false,
            )
        {
            self.resets = false;
            if yes {
                desk.set("reset", |config| {
                    config.reset(SettingsGroup::Monitors);
                    config.reset(SettingsGroup::Appearance);
                });
                desk.save(app);
            }
        }
    }

    fn monitors(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk, facts: &Facts) {
        let several = facts.screens.len() > 1;
        section(ui, MONITORS, if several { "Pick a monitor to choose what happens to it." } else { "" });
        let Some(prompt) = prompt_screen(&desk.config, &facts.screens).cloned() else {
            hint(ui, "Windows doesn't say which monitors there are.");
            return;
        };
        if self.chosen.as_ref().is_none_or(|id| facts.screens.iter().all(|screen| screen.id != *id)) {
            self.chosen = Some(prompt.id.clone());
        }
        if several {
            self.map(ui, desk, &facts.screens, &prompt);
        }
        let Some((index, screen)) = facts.screens.iter().enumerate().find(|(_, screen)| Some(&screen.id) == self.chosen.as_ref()) else {
            return;
        };
        let is_prompt = screen.id == prompt.id;
        let title = if several { format!("{}  {}", index + 1, screen.name) } else { screen.name.clone() };
        if is_prompt {
            let about =
                if several { "You unlock on this one. It goes dark until you touch a key." } else { "It goes dark until you touch a key." };
            Row::new(&title).hint(about).icon(icon::LOCK).show(ui, |_| {});
        } else {
            let mode = desk.config.monitor_mode(&screen.id);
            let about = match mode {
                MonitorMode::Black => "Nothing on it can be seen.",
                MonitorMode::PowerOff => "One that can't be told to turn off stays black.",
                MonitorMode::Leave => "What's on it can be seen, but not used.",
                MonitorMode::Clock => "And your note, if you've written one.",
                MonitorMode::Picture => "A picture or video of your own.",
            };
            let choices: Vec<(MonitorMode, String)> = MonitorMode::ALL.iter().map(|mode| (*mode, does(*mode).to_owned())).collect();
            let mut chosen = mode;
            let mut unlock_here = false;
            let changed = Row::new(&title).hint(about).icon(icon::MONITOR).show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let changed = select(ui, &format!("What {} does", screen.name), &mut chosen, &choices, 150.0).changed();
                let button = Button::new("Unlock on this one").quiet().enabled(mode != MonitorMode::Leave);
                unlock_here = button.show(ui).clicked();
                changed
            });
            if changed {
                let setting = MonitorSetting { id: screen.id.clone(), name: screen.name.clone(), mode: chosen };
                desk.set("monitor", move |config| {
                    config.monitors.retain(|monitor| !monitor.id.eq_ignore_ascii_case(&setting.id));
                    config.monitors.push(setting.clone());
                });
                // The next one chosen mustn't replace this change.
                desk.save(app);
            }
            if unlock_here {
                let id = screen.id.clone();
                desk.set("prompt", move |config| config.prompt_monitor = Some(id.clone()));
            }
        }
        if desk.config.monitors.iter().any(|monitor| monitor.mode == MonitorMode::Picture) {
            desk.file(ui, app, PICTURE, "None chosen yet, so it's black.", FileFor::IdlePicture, true);
        }
        let row = Row::new(DARK).hint("When nobody has typed anything for a while.").last();
        let range = Range { range: IDLE.0 as f32..=IDLE.1 as f32, step: 5.0, reading: time };
        desk.slide(ui, row, DARK, range, |c| c.idle_seconds, |c, seconds| c.idle_seconds = seconds);
    }

    /// The monitors, the way they really stand.
    fn map(&mut self, ui: &mut Ui, desk: &Desk, screens: &[Screen], prompt: &Screen) {
        const GAP: f32 = 6.0;
        let place = |screen: &Screen| {
            let area = screen.area;
            Rect::from_min_size(pos2(area.x as f32, area.y as f32), vec2(area.width.max(1) as f32, area.height.max(1) as f32))
        };
        let all = screens.iter().map(place).reduce(Rect::union).unwrap_or(Rect::from_min_size(Pos2::ZERO, vec2(1.0, 1.0)));
        let room = vec2(ui.available_width().min(560.0), 220.0);
        let scale = (room.x / all.width()).min(room.y / all.height());
        let (rect, _) = ui.allocate_exact_size(all.size() * scale, Sense::hover());
        let p = Palette::of(ui);
        for (index, screen) in screens.iter().enumerate() {
            let real = place(screen);
            let tile = Rect::from_min_size(rect.min + (real.min - all.min) * scale, real.size() * scale).shrink(GAP / 2.0);
            let response = ui.interact(tile, ui.scope_id().with(("monitor", &screen.id)), Sense::click());
            let selected = self.chosen.as_ref() == Some(&screen.id);
            let what = if screen.id == prompt.id { "You unlock here" } else { does(desk.config.monitor_mode(&screen.id)) };
            response.widget_info(|| {
                WidgetInfo::selected(Role::RadioButton, true, selected, format!("Monitor {}, {}: {what}", index + 1, screen.name))
            });
            let fill = if response.hovered() { p.control_hover } else { p.control };
            let edge = if selected || response.has_focus() { Stroke::new(1.5, p.accent) } else { Stroke::new(1.0, p.edge) };
            ui.painter().rect(tile, RADIUS, fill, edge, StrokeKind::Inside);
            let middle = tile.center();
            let line = |y: f32| Rect::from_center_size(pos2(middle.x, y), vec2(tile.width() - 16.0, 18.0));
            ui.painter().text(middle - vec2(0.0, 14.0), Align2::CENTER_CENTER, index + 1, fonts::light(24.0), p.bright);
            centered(ui, line(middle.y + 10.0), &screen.name, p.text);
            if tile.height() > 84.0 {
                centered(ui, line(middle.y + 27.0), what, p.muted);
            }
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.chosen = Some(screen.id.clone());
            }
        }
        ui.add_space(8.0);
    }

    fn look(&mut self, ui: &mut Ui, app: &Arc<App>, desk: &mut Desk) {
        section(ui, "Lock screen", "");
        let width = 480.0_f32.min(ui.available_width());
        self.preview.show(ui, app, desk, PreviewState::LockThumbnail, width);
        ui.add_space(14.0);
        self.themes(ui, desk);
        let theme = THEMES.iter().find(|theme| theme.id == desk.config.theme).unwrap_or(&THEMES[0]);
        let mut colors = vec![("The look's own", theme.accent)];
        colors.extend(THEMES.iter().filter(|other| other.accent != theme.accent).map(|other| (other.name, other.accent)));
        desk.tint(ui, Row::new(ACCENT), ACCENT, &colors, |c| c.accent.clone(), |c, color| c.accent = color);
        desk.file(ui, app, BACKDROP, "A picture or video behind the prompt.", FileFor::Backdrop, false);
        if desk.config.backdrop.is_some() {
            let range = Range { range: 0.0..=90.0, step: 5.0, reading: |value| format!("{value:.0}%") };
            let row = Row::new(DIM).hint("So the words stay readable.").child();
            desk.slide(ui, row, DIM, range, |c| c.backdrop_dim, |c, value| c.backdrop_dim = value);
        } else {
            let row = Row::new(BLACK).hint("Instead of dark gray.");
            desk.switch(ui, row, BLACK, |c| c.black_background, |c, on| c.black_background = on);
        }
        Row::new(NOTE).hint("A few words for whoever walks up.").show(ui, |ui| {
            let now = desk.config.note.clone();
            desk.text(ui, NOTE, "Back at 3", (260.0, MAX_NOTE), now, |c, text| c.note = text);
        });
        desk.switch(ui, Row::new(CLOCK), CLOCK, |c| c.show_clock, |c, on| c.show_clock = on);
        if desk.config.show_clock {
            let mut place = desk.config.clock_place;
            let choices = [(ClockPlace::Corner, "Corner"), (ClockPlace::Center, "Center")];
            if Row::new(PLACE).child().show(ui, |ui| segmented(ui, PLACE, &mut place, &choices).changed()) {
                desk.set(PLACE, move |config| config.clock_place = place);
            }
            let choices = [(ClockHours::System, "Same as Windows"), (ClockHours::Twelve, "12 hours"), (ClockHours::TwentyFour, "24 hours")];
            desk.choose(ui, Row::new(HOURS).child(), (HOURS, 170.0), &choices, |c| c.clock_hours, |c, hours| c.clock_hours = hours);
            desk.switch(ui, Row::new(SECONDS).child(), SECONDS, |c| c.clock_seconds, |c, on| c.clock_seconds = on);
        }
        desk.switch(ui, Row::new(DATE), DATE, |c| c.show_date, |c, on| c.show_date = on);
        let mut size = desk.config.text_size as f32;
        let slider =
            Slider::new(SIZE, TEXT_SIZES[0] as f32..=TEXT_SIZES[3] as f32).step(25.0).default(100.0).reading(|v| format!("{v:.0}%"));
        if Row::new("Text size").anchor(SIZE).last().show(ui, |ui| slider.show(ui, &mut size).changed()) {
            desk.set(SIZE, move |config| config.text_size = size.round() as i32);
        }
    }

    fn themes(&mut self, ui: &mut Ui, desk: &mut Desk) {
        let theme = |id: usize| -> &'static Theme { &THEMES[id] };
        let now = THEMES.iter().position(|theme| theme.id == desk.config.theme).unwrap_or(0);
        let mut chosen = now;
        let choices: Vec<(usize, &str)> = THEMES.iter().enumerate().map(|(index, theme)| (index, theme.name)).collect();
        soltex_ui::tiles(ui, THEME, &mut chosen, &choices, vec2(92.0, 56.0), |painter, rect, index, _| {
            let theme = theme(index);
            let rect = rect.expand(5.0);
            painter.rect_filled(rect, CornerRadius::same(3), color(theme.surface));
            let field = Rect::from_center_size(rect.center() + vec2(0.0, 8.0), vec2(rect.width() * 0.56, 11.0));
            painter.rect(field, CornerRadius::same(2), color(theme.input), Stroke::new(1.0, color(theme.edge)), StrokeKind::Inside);
            for dot in 0..4 {
                painter.circle_filled(field.left_center() + vec2(8.0 + 7.0 * dot as f32, 0.0), 1.8, color(theme.accent));
            }
            let clock = Rect::from_center_size(rect.center() - vec2(0.0, 11.0), vec2(26.0, 5.0));
            painter.rect_filled(clock, CornerRadius::same(2), egui::Color32::from_gray(0xCC));
        });
        if chosen != now {
            desk.set(THEME, move |config| config.theme = THEMES[chosen].id.to_owned());
        }
        ui.add_space(12.0);
    }
}

/// A line in the middle, shortened if it has to be.
fn centered(ui: &Ui, rect: Rect, text: &str, ink: egui::Color32) {
    let font = fonts::regular(fonts::SMALL);
    let width = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), ink).size().x;
    if width <= rect.width() {
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, font, ink);
    } else {
        clipped_text(ui, rect, text, font, ink);
    }
}
