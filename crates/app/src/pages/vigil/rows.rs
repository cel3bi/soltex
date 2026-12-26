//! Rows for Vigil's settings: each shows one, and saves it when it is changed.

use std::ops::RangeInclusive;
use std::sync::Arc;

use egui::{Color32, Ui};
use soltex_ui::{Button, Row, Slider, color_button, select, swatches, switch};
use soltex_vigil::VigilConfig;
use soltex_vigil::theme::Rgb;

use super::desk::{Desk, FileFor};
use crate::app::App;

pub fn color(color: Rgb) -> Color32 {
    Color32::from_rgb(color.0, color.1, color.2)
}

/// "45 s", "1 min", "1 min 30 s".
pub fn time(seconds: f32) -> String {
    let seconds = seconds.round() as i32;
    match (seconds / 60, seconds % 60) {
        (0, seconds) => format!("{seconds} s"),
        (minutes, 0) => format!("{minutes} min"),
        (minutes, seconds) => format!("{minutes} min {seconds} s"),
    }
}

pub struct Range {
    pub range: RangeInclusive<f32>,
    pub step: f32,
    pub reading: fn(f32) -> String,
}

type Get<T> = fn(&VigilConfig) -> T;
type Put<T> = fn(&mut VigilConfig, T);

impl Desk {
    pub fn switch(&mut self, ui: &mut Ui, row: Row, name: &'static str, get: Get<bool>, put: Put<bool>) {
        let mut on = get(&self.config);
        if row.show(ui, |ui| switch(ui, &mut on, name).changed()) {
            self.set(name, move |config| put(config, on));
        }
    }

    pub fn choose<T: Copy + PartialEq + Send + 'static>(
        &mut self,
        ui: &mut Ui,
        row: Row,
        (name, width): (&'static str, f32),
        choices: &[(T, &str)],
        get: Get<T>,
        put: Put<T>,
    ) {
        let mut chosen = get(&self.config);
        let choices: Vec<(T, String)> = choices.iter().map(|(choice, text)| (*choice, (*text).to_owned())).collect();
        if row.show(ui, |ui| select(ui, name, &mut chosen, &choices, width).changed()) {
            self.set(name, move |config| put(config, chosen));
        }
    }

    pub fn slide(&mut self, ui: &mut Ui, row: Row, name: &'static str, range: Range, get: Get<i32>, put: Put<i32>) {
        let mut value = get(&self.config) as f32;
        let usual = get(&VigilConfig::default()) as f32;
        let slider = Slider::new(name, range.range).step(range.step).default(usual).reading(range.reading);
        if row.show(ui, |ui| slider.show(ui, &mut value).changed()) {
            let value = value.round() as i32;
            self.set(name, move |config| put(config, value));
        }
    }

    /// One of a few colours, or any other. The first of `choices` is the usual one, saved as none.
    pub fn tint(
        &mut self,
        ui: &mut Ui,
        row: Row,
        name: &'static str,
        choices: &[(&'static str, Rgb)],
        get: Get<Option<String>>,
        put: Put<Option<String>>,
    ) {
        let now = get(&self.config).as_deref().and_then(Rgb::parse).unwrap_or(choices[0].1);
        let mut offered: Vec<(Color32, &str)> = choices.iter().map(|(name, rgb)| (color(*rgb), *name)).collect();
        let mut chosen = choices.iter().position(|(_, rgb)| *rgb == now);
        if chosen.is_none() {
            chosen = Some(offered.len());
            offered.push((color(now), "Your own"));
        }
        let picked = row.show(ui, |ui| {
            let mut own = color(now);
            let other = color_button(ui, &format!("Another {}", name.to_lowercase()), &mut own).changed();
            if swatches(ui, name, &mut chosen, &offered).changed() {
                return chosen.and_then(|index| choices.get(index)).map(|(_, rgb)| *rgb);
            }
            other.then(|| Rgb(own.r(), own.g(), own.b()))
        });
        if let Some(picked) = picked {
            let saved = (picked != choices[0].1).then(|| picked.to_string());
            self.set(name, move |config| put(config, saved.clone()));
        }
    }

    /// A sound or picture of the owner's own. `none` says what there is without one.
    pub fn file(&mut self, ui: &mut Ui, app: &Arc<App>, name: &'static str, none: &str, what: FileFor, child: bool) {
        let chosen = what.now(&self.config).cloned();
        let gone = chosen.as_deref().is_some_and(|file| !what.is_there(&self.home, file));
        let about = match &chosen {
            Some(file) if gone => format!("{file} is gone from Vigil's folder."),
            Some(file) => file.clone(),
            None => none.to_owned(),
        };
        let problem = self.file_problem.as_ref().filter(|(about, _)| *about == what).map(|(_, problem)| problem.clone());
        let bad = soltex_ui::Palette::of(ui).bad;
        let row = Row::new(name).hint(&about).status(bad, problem.as_deref().unwrap_or(""));
        let row = if child { row.child() } else { row };
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::new("Choose\u{2026}").enabled(!self.busy()).name(&format!("Choose: {name}")).show(ui).clicked() {
                self.pick(app, what);
            }
            if chosen.is_some() && Button::new("Remove").quiet().name(&format!("Remove: {name}")).show(ui).clicked() {
                self.set("file", move |config| what.clear(config));
                self.save(app);
            }
        });
    }
}
