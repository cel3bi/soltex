//! Rows on the Start and Appearance pages for what isn't a single Windows setting: the folders next to the power button,
//! light and dark by the time of day, and the pointer.

use std::sync::Arc;

use egui::{Ui, vec2};
use soltex_tools::{
    DarkModeSettings, StartFolder, TimeOfDay, apply_pointers, current_pointers, pointer_label, pointer_schemes, show_start_folder,
    start_folders,
};
use soltex_ui::{Palette, Row, Tone, checkbox, select};

use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::settings::Destination;

const FOLDERS: &str = "Folders next to the power button";
const DARK: &str = "Switch between light and dark by time of day";
const POINTER: &str = "Pointer scheme";
const COLUMN: f32 = 190.0;

#[derive(Default)]
pub struct Extras {
    folders: Vec<StartFolder>,
    pointers: Vec<(String, String)>,
    pointer: String,
    applying: Job<Result<(), String>>,
}

impl Extras {
    /// Reads what other apps and Windows Settings can change too.
    pub fn refresh(&mut self, app: &App, page: Destination) {
        match page {
            Destination::Start => {
                self.folders = start_folders().unwrap_or_else(|error| {
                    app.log(Tone::Warn, "Start", format!("The Start folders could not be read: {error}"));
                    Vec::new()
                });
            }
            Destination::Appearance => {
                self.pointers = pointer_schemes().into_iter().map(|name| (name.clone(), pointer_label(&name).to_owned())).collect();
                self.pointer = current_pointers();
            }
            _ => {}
        }
    }

    pub fn start_folders(&mut self, ui: &mut Ui, app: &Arc<App>) {
        ui.add_space(6.0);
        let across = (ui.available_width() / COLUMN).floor().clamp(1.0, 4.0) as usize;
        let mut asked = None;
        egui::Grid::new("start folders").num_columns(across).min_col_width(COLUMN - 12.0).spacing(vec2(12.0, 6.0)).show(ui, |ui| {
            for (index, folder) in StartFolder::ALL.into_iter().enumerate() {
                let mut shown = self.folders.contains(&folder);
                if checkbox(ui, &mut shown, folder.name()).changed() {
                    asked = Some((folder, shown));
                }
                if (index + 1) % across == 0 {
                    ui.end_row();
                }
            }
        });
        if let Some((folder, shown)) = asked {
            if let Err(problem) = show_start_folder(folder, shown) {
                app.show(Tone::Warn, "Start", problem);
            }
            self.refresh(app, Destination::Start);
        }
    }

    pub fn dark_mode(ui: &mut Ui, app: &Arc<App>) {
        let p = Palette::of(ui);
        let saved = app.dark_mode();
        let mut next = saved;
        let problem = app.dark_mode_problem();
        let row = Row::new(DARK).status(p.warn, problem.as_deref().unwrap_or_default());
        let row = if saved.on { row } else { row.last() };
        row.switch(ui, &mut next.on);
        if saved.on {
            let times: Vec<(usize, String)> = TimeOfDay::half_hours().enumerate().map(|(slot, time)| (slot, time.label())).collect();
            let mut pick = |name: &str,
                            time: TimeOfDay,
                            row: Row<'_>,
                            set: fn(DarkModeSettings, TimeOfDay) -> Result<DarkModeSettings, &'static str>| {
                let mut slot = time.slot();
                let changed = row.show(ui, |ui| select(ui, name, &mut slot, &times, 150.0).changed());
                if changed && let Some(time) = TimeOfDay::half_hours().nth(slot) {
                    match set(next, time) {
                        Ok(settings) => next = settings,
                        Err(problem) => app.show(Tone::Warn, "Appearance", problem),
                    }
                }
            };
            pick("Light from", saved.light_from, Row::new("Light from").child(), DarkModeSettings::with_light_from);
            pick("Dark from", saved.dark_from, Row::new("Dark from").child().last(), DarkModeSettings::with_dark_from);
        }
        if next != saved {
            app.set_dark_mode(next);
        }
    }

    pub fn pointer(&mut self, ui: &mut Ui, app: &Arc<App>) {
        if let Some(result) = self.applying.take() {
            if let Err(problem) = result {
                app.show(Tone::Warn, "Appearance", problem);
            }
            self.refresh(app, Destination::Appearance);
        }
        let changed = Row::new(POINTER).last().show(ui, |ui| select(ui, POINTER, &mut self.pointer, &self.pointers, 230.0).changed());
        if changed {
            let pointer = self.pointer.clone();
            self.applying.start(app, move || apply_pointers(&pointer));
        }
    }
}

pub fn entries() -> Vec<Entry> {
    vec![
        Entry::new(
            Destination::Start,
            FOLDERS,
            "Start",
            "start11 settings documents downloads file explorer start menu folders user personal folder",
        ),
        Entry::new(Destination::Appearance, DARK, "Appearance, Automatic dark mode", "schedule night sunset light mode theme automatic"),
        Entry::new(Destination::Appearance, POINTER, "Appearance, Pointer", "cursor mouse pointer black cursor large cursor"),
    ]
}
