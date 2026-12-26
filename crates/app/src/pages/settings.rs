//! How the app looks, starts and behaves.

use std::sync::Arc;

use egui::{Color32, Ui};
use soltex_ui::{Accent, Button, Palette, Row, Slider, Tone, fonts, hint, icon, page, section, segmented, select, swatches};

use super::Page;
use super::setup::{self, SetupPanel};
use crate::app::App;
use crate::search::Entry;
use crate::settings::{
    ACCENT, CONFIRM_QUIT, Destination, HIDDEN_PAGES, HIDE_VIGIL, MOTION, MotionPreference, SCALE, START_AUDIO, START_PAGE, THEME,
    ThemePreference,
};
use crate::shell::{is_hidden, main_pages};
use crate::startup::{Startup, State};
use crate::system;

const SHORTCUTS: [(&str, &str); 4] = [
    ("Ctrl+K", "Search settings and tools"),
    ("Tab, Shift+Tab", "Move between controls"),
    ("Arrow keys", "Change a slider or a choice"),
    ("Ctrl+Q", "Quit. Closing the window keeps Soltex running in the notification area."),
];

pub struct SettingsPage {
    startup: Startup,
    state: State,
    windows: String,
    /// The slider's own value while it is dragged: resizing the window's text under the pointer would make it jump.
    scale: Option<f32>,
    pages_open: bool,
    setup: SetupPanel,
}

impl SettingsPage {
    pub fn new(app: &Arc<App>) -> Self {
        let startup = Startup::new();
        let state = if app.separate { State::Off } else { startup.state() };
        Self { startup, state, windows: system::windows_name(), scale: None, pages_open: false, setup: SetupPanel::default() }
    }

    fn look(&mut self, ui: &mut Ui, app: &Arc<App>) {
        section(ui, "Look", "");
        Row::new("Theme").show(ui, |ui| {
            let mut theme = app.settings.get(&THEME);
            let choices = [(ThemePreference::System, "Windows"), (ThemePreference::Light, "Light"), (ThemePreference::Dark, "Dark")];
            if segmented(ui, "Theme", &mut theme, &choices).changed() {
                app.set(&THEME, theme);
            }
        });
        Row::new("Accent color").show(ui, |ui| {
            let light = Palette::of(ui).mode == soltex_ui::Mode::Light;
            let shown = |accent: Accent| if light { accent.on_light() } else { accent.on_dark() };
            let mut choices: Vec<(Color32, &str)> = Accent::PRESETS.iter().map(|accent| (shown(*accent), accent.name())).collect();
            let current = system::accent(&app.settings.get(&ACCENT));
            let mut custom = shown(current);
            if soltex_ui::color_button(ui, "Custom accent color", &mut custom).changed() {
                app.set_accent(format!("#{:02X}{:02X}{:02X}", custom.r(), custom.g(), custom.b()));
            }
            let mut chosen = Accent::PRESETS.iter().position(|accent| *accent == current);
            if chosen.is_none() {
                chosen = Some(choices.len());
                choices.push((custom, "Custom"));
            }
            if swatches(ui, "Accent color", &mut chosen, &choices).changed()
                && let Some(accent) = chosen.and_then(|index| Accent::PRESETS.get(index))
            {
                app.set_accent(accent.name().to_owned());
            }
        });
        Row::new("Text and control size").show(ui, |ui| {
            let saved = app.settings.get(&SCALE) as f32;
            let mut value = self.scale.unwrap_or(saved);
            let slider = Slider::new("Text and control size", 100.0..=200.0)
                .step(5.0)
                .default(100.0)
                .reading(|value| format!("{value:.0}%"))
                .show(ui, &mut value);
            self.scale = slider.dragged().then_some(value);
            if self.scale.is_none() && value.round() != saved {
                app.set(&SCALE, value.round() as u32);
            }
        });
        let mut still = app.settings.get(&MOTION) == MotionPreference::Reduced;
        if Row::new("Reduce animations").last().switch(ui, &mut still) {
            app.set(&MOTION, if still { MotionPreference::Reduced } else { MotionPreference::System });
        }
    }

    fn starting(&mut self, ui: &mut Ui, app: &Arc<App>) {
        section(ui, "Starting and closing", "");
        let about = match self.state {
            _ if app.separate => "Not available while running with a separate profile folder.",
            State::TurnedOffInTaskManager => "Turned off in Task Manager. Turn it on here to start again when you sign in.",
            _ => "Starts quietly in the notification area.",
        };
        let mut on = self.state == State::On;
        ui.add_enabled_ui(!app.separate, |ui| {
            if Row::new("Start when I sign in to Windows").hint(about).switch(ui, &mut on) {
                let saved = self.startup.set(on);
                self.state = self.startup.state();
                if let Err(error) = saved {
                    app.show(Tone::Warn, "Settings", format!("The sign-in setting could not be changed: {error}"));
                } else if (self.state == State::On) != on {
                    app.show(Tone::Warn, "Settings", "Windows did not keep the sign-in setting. It may be managed by a policy.");
                }
                if self.state != State::On {
                    app.set(&START_AUDIO, false);
                }
            }
        });
        let mut audio = app.settings.get(&START_AUDIO);
        ui.add_enabled_ui(self.state == State::On, |ui| {
            if Row::new("Start audio after sign-in")
                .hint("Turns your sound setup and microphone on as well.")
                .child()
                .switch(ui, &mut audio)
            {
                app.set(&START_AUDIO, audio);
            }
        });
        Row::new("Start page").show(ui, |ui| {
            let mut start = app.settings.get(&START_PAGE);
            let choices: Vec<(Destination, String)> = main_pages()
                .filter(|item| item.page != Destination::Vigil && !is_hidden(app, item.page))
                .map(|item| (item.page, item.label.to_owned()))
                .collect();
            if select(ui, "Start page", &mut start, &choices, 180.0).changed() {
                app.set(&START_PAGE, start);
            }
        });
        let mut ask = app.settings.get(&CONFIRM_QUIT);
        if Row::new("Ask before quitting while audio is running").last().switch(ui, &mut ask) {
            app.set(&CONFIRM_QUIT, ask);
        }
    }

    fn shown_pages(&mut self, ui: &mut Ui, app: &Arc<App>) {
        section(ui, "Pages", "");
        if soltex_ui::is_revealing(ui.ctx(), "Show or hide pages") {
            self.pages_open = true;
        }
        let hidden = main_pages().filter(|item| is_hidden(app, item.page)).count();
        let about = if hidden == 0 { "All pages are shown.".to_owned() } else { format!("{hidden} hidden. Search still finds them.") };
        soltex_ui::expander(
            ui,
            "Show or hide pages",
            &about,
            &mut self.pages_open,
            |_| {},
            |ui| {
                let start = app.settings.get(&START_PAGE);
                let last = main_pages().count() - 1;
                for (index, item) in main_pages().enumerate() {
                    let mut shown = !is_hidden(app, item.page);
                    let is_start = item.page == start;
                    let row = Row::new(item.label)
                        .anchor(item.label)
                        .hint(if is_start { "This is your start page." } else { item.about })
                        .icon(item.glyph);
                    let row = if index == last { row.last() } else { row };
                    ui.add_enabled_ui(!is_start, |ui| {
                        if row.switch(ui, &mut shown) {
                            if item.page == Destination::Vigil {
                                app.set(&HIDE_VIGIL, !shown);
                            } else {
                                let mut list = app.settings.get(&HIDDEN_PAGES);
                                list.retain(|page| *page != item.page);
                                if !shown {
                                    list.push(item.page);
                                }
                                app.set(&HIDDEN_PAGES, list);
                            }
                        }
                    });
                }
            },
        );
    }
}

impl Page for SettingsPage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::Settings
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        page(
            ui,
            "Settings",
            false,
            |_| {},
            |ui| {
                self.look(ui, app);
                self.starting(ui, app);
                self.shown_pages(ui, app);
                self.setup.ui(ui, app);
                shortcuts(ui);
                data(ui, app);
                events(ui, app);
                self.about(ui);
            },
        );
    }

    fn entries(&self) -> Vec<Entry> {
        let entry = |title: &str, place: &str, words: &str| Entry::new(Destination::Settings, title, &format!("Settings, {place}"), words);
        vec![
            entry("Theme", "Look", "dark mode light mode app theme colors appearance"),
            entry("Accent color", "Look", "colour highlight coral teal blue"),
            entry("Text and control size", "Look", "scale zoom bigger text font size accessibility"),
            entry("Reduce animations", "Look", "motion animation"),
            entry(
                "Start when I sign in to Windows",
                "Starting and closing",
                "start at sign-in signin with login log in logon run at startup boot autostart",
            ),
            entry("Start audio after sign-in", "Starting and closing", "auto start resume microphone login"),
            entry("Start page", "Starting and closing", "home page default"),
            entry("Ask before quitting while audio is running", "Starting and closing", "quit exit close"),
            entry("Show or hide pages", "Pages", "hide menu sidebar navigation"),
            entry(setup::TITLE, "Your setup", "backup restore save profile transfer another pc settings file"),
            entry("Keyboard shortcuts", "Keyboard shortcuts", "hotkeys keys"),
            entry("Privacy and data", "Privacy and data", "logs crash reports folder telemetry"),
            entry("Recent events", "Recent events", "errors problems log"),
            entry("About", "About", "version licence license source"),
        ]
    }
}

fn shortcuts(ui: &mut Ui) {
    let p = Palette::of(ui);
    section(ui, "Keyboard shortcuts", "");
    for (index, (keys, action)) in SHORTCUTS.iter().enumerate() {
        let row = Row::new(action).anchor(keys);
        let row = if index + 1 == SHORTCUTS.len() { row.last() } else { row };
        row.show(ui, |ui| ui.label(egui::RichText::new(*keys).font(fonts::mono(fonts::SMALL)).color(p.muted)));
    }
}

fn data(ui: &mut Ui, app: &Arc<App>) {
    section(ui, "Privacy and data", "");
    let folder = app.data.display().to_string();
    let open = |path: &std::path::Path| {
        let _ = std::fs::create_dir_all(path);
        if !system::open(&path.display().to_string()) {
            app.show(Tone::Warn, "Settings", format!("The folder could not be opened: {}", path.display()));
        }
    };
    Row::new("Your data stays on this PC").hint(&folder).show(ui, |ui| {
        if Button::new("Open folder").show(ui).clicked() {
            open(&app.data);
        }
    });
    Row::new("Crash reports").hint("Kept here only. Nothing is sent anywhere.").last().show(ui, |ui| {
        if Button::new("Open folder").name("Open crash reports folder").show(ui).clicked() {
            open(&app.crash_folder());
        }
    });
}

fn events(ui: &mut Ui, app: &Arc<App>) {
    let p = Palette::of(ui);
    section(ui, "Recent events", "Since Soltex started");
    let events = app.events();
    if events.is_empty() {
        hint(ui, "Nothing to show.");
    }
    for event in events.iter().take(30) {
        let color = match event.tone {
            Tone::Info => p.muted,
            Tone::Good => p.good,
            Tone::Warn => p.warn,
            Tone::Bad => p.bad,
        };
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 24.0), egui::Sense::hover());
            soltex_ui::dot(ui, rect.center(), color);
            ui.label(egui::RichText::new(&event.time).font(fonts::mono(fonts::SMALL)).color(p.muted));
            ui.label(egui::RichText::new(&event.area).font(fonts::regular(fonts::SMALL)).color(p.muted));
            ui.add(egui::Label::new(egui::RichText::new(&event.text).font(fonts::regular(fonts::SMALL)).color(p.text)).wrap());
        });
    }
}

impl SettingsPage {
    fn about(&self, ui: &mut Ui) {
        let p = Palette::of(ui);
        section(ui, "About", "");
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Soltex").font(fonts::light(20.0)).color(p.bright));
            ui.label(egui::RichText::new(env!("CARGO_PKG_VERSION")).font(fonts::mono(fonts::BODY)).color(p.muted));
        });
        hint(ui, &self.windows);
        hint(ui, "Free software under the GNU General Public License, version 3 or later.");
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            for (label, target) in
                [("Source code", env!("CARGO_PKG_REPOSITORY")), ("Licence", concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/LICENSE"))]
            {
                if Button::new(label).icon(icon::OPEN).show(ui).clicked() {
                    system::open(target);
                }
            }
        });
    }
}
