//! Cooling: how loud and how cool, a switch for each device, its readings, and the curves behind them. The service that
//! follows the curves goes on with the page closed; it only reads every second while the page is on screen.

mod curves;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use egui::Ui;
use soltex_cooling::page::{self as words, PageText, Presence, descriptions, notices};
use soltex_cooling::{
    CoolingConflict, CoolingPreset, CoolingSettings, CoolingSnapshot, CoolingTarget, CurveSource, HelperState, ProblemSeverity,
};
use soltex_ui::{Button, Row, Tone, hint, notice, page, reading, section, segmented, select};

use super::Page;
use crate::app::App;
use crate::job::Job;
use crate::search::Entry;
use crate::settings::{COOLING, Destination};
use curves::Curves;

const KRAKEN: &str = "Kraken 2023";
const CASE: &str = "Case fans";
const GRAPHICS: &str = "Graphics card";
const BOARD: &str = "Motherboard fans";
const CURVES: &str = "Fan curves";

#[derive(Default)]
pub struct CoolingPage {
    shown: bool,
    helper_included: bool,
    curves: Curves,
    /// The helper being installed (true) or removed.
    helper: Job<(bool, Result<(), String>)>,
    installing: Option<bool>,
    turning_off: Job<(String, Result<(), String>)>,
}

impl Page for CoolingPage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::Cooling
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        if !self.shown {
            self.shown = true;
            self.helper_included = app.cooling_helper().is_some_and(|helper| helper.available());
            if let Some(cooling) = app.cooling() {
                cooling.set_watching(true);
            }
        }
        self.finish(app);
        let settings = app.settings.get(&COOLING);
        let now = app.cooling_snapshot();
        let text = PageText::new(&now, &settings, self.helper_included);
        page(
            ui,
            "Cooling",
            false,
            |_| {},
            |ui| {
                if app.separate {
                    notice(
                        ui,
                        Tone::Info,
                        "This copy runs with a separate profile folder. It reads the fans, but doesn't drive them.",
                        |_| {},
                    );
                }
                self.messages(ui, app, &now);
                let mut next = settings.clone();
                preset(ui, &mut next);
                kraken(ui, &text, &mut next);
                case_fans(ui, &text, &mut next);
                graphics_card(ui, &text);
                self.board(ui, app, &text, &now, &mut next);
                section(ui, CURVES, "Inspired by Fan Control");
                let targets = targets(&text, &now);
                self.curves.ui(ui, &now, &mut next, &targets);
                if next != settings {
                    app.set_cooling(next);
                }
            },
        );
    }

    fn hidden(&mut self, app: &Arc<App>) {
        self.shown = false;
        if let Some(cooling) = app.cooling() {
            cooling.set_watching(false);
        }
    }

    fn entries(&self) -> Vec<Entry> {
        let place = |anchor: &str| match anchor {
            "kraken" => KRAKEN,
            "case" => CASE,
            "gpu" => GRAPHICS,
            "board" => BOARD,
            "curves" => CURVES,
            _ => "Preset",
        };
        words::TOPICS
            .iter()
            // The page itself is found by its name already.
            .filter(|topic| topic.anchor != "top")
            .map(|topic| Entry::new(Destination::Cooling, topic.title, "Cooling", topic.words).at(place(topic.anchor)))
            .chain([
                Entry::new(Destination::Cooling, "Cooling preset", "Cooling", "quiet balanced performance silent loud noise").at("Preset")
            ])
            .collect()
    }
}

/// What a curve can drive on this PC.
fn targets(text: &PageText, now: &CoolingSnapshot) -> Vec<CoolingTarget> {
    let mut targets = Vec::new();
    if text.kraken != Presence::Missing {
        targets.extend([CoolingTarget::Pump, CoolingTarget::RadiatorFans]);
    }
    if text.fan_controller != Presence::Missing {
        targets.push(CoolingTarget::CaseFans);
    }
    if now.board.state != HelperState::NotInstalled {
        targets.push(CoolingTarget::BoardFans);
    }
    targets
}

fn preset(ui: &mut Ui, settings: &mut CoolingSettings) {
    // Custom is what a preset becomes once a curve was changed, not something to pick.
    let choices: Vec<_> = CoolingPreset::ALL
        .into_iter()
        .filter(|preset| *preset != CoolingPreset::Custom || settings.preset == CoolingPreset::Custom)
        .map(|preset| (preset, preset.name()))
        .collect();
    let mut chosen = settings.preset;
    Row::new("Preset").hint(descriptions::PRESET).last().show(ui, |ui| segmented(ui, "Preset", &mut chosen, &choices));
    if chosen != settings.preset {
        *settings = settings.clone().with_preset(chosen);
    }
}

/// Speeds and temperatures side by side, each with its name under it.
fn readings<'a>(ui: &mut Ui, values: impl IntoIterator<Item = (&'a str, &'a str)>) {
    ui.add_space(12.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(40.0, 14.0);
        for (name, text) in values {
            // "1,960 rpm · 50%": the number large, the rest small. Words such as "No fan" stay small altogether.
            let split = text.split_once(' ').filter(|(number, _)| number.starts_with(|first: char| first.is_ascii_digit()));
            let (value, unit) = split.unwrap_or(("", text));
            reading(ui, value, unit, name);
        }
    });
    ui.add_space(6.0);
}

fn kraken(ui: &mut Ui, text: &PageText, settings: &mut CoolingSettings) {
    section(ui, KRAKEN, "Inspired by liquidctl");
    if text.kraken == Presence::Missing {
        Row::new("No Kraken found").hint(descriptions::NO_KRAKEN).last().show(ui, |_| {});
        return;
    }
    let p = soltex_ui::Palette::of(ui);
    Row::new("Control pump and radiator fans")
        .hint(descriptions::KRAKEN_CONTROL)
        .status(p.text, &text.kraken_note)
        .switch(ui, &mut settings.control_kraken);
    readings(ui, [("Coolant", text.coolant.as_str()), ("Pump", &text.pump), ("Radiator fans", &text.radiator_fans)]);
}

fn case_fans(ui: &mut Ui, text: &PageText, settings: &mut CoolingSettings) {
    section(ui, CASE, "NZXT RGB & Fan Controller");
    if text.fan_controller == Presence::Missing {
        Row::new("No fan controller found").hint(descriptions::NO_FAN_CONTROLLER).last().show(ui, |_| {});
        return;
    }
    let p = soltex_ui::Palette::of(ui);
    Row::new("Control case fans")
        .hint(descriptions::CASE_CONTROL)
        .status(p.text, &text.case_note)
        .switch(ui, &mut settings.control_case_fans);
    let mut source = settings.case_source;
    let sources =
        [(CurveSource::Coolant, "Coolant temperature".to_owned()), (CurveSource::GraphicsCard, "Graphics card temperature".to_owned())];
    Row::new("Case fans follow")
        .hint(descriptions::CASE_SOURCE)
        .show(ui, |ui| select(ui, "Case fans follow", &mut source, &sources, 230.0));
    if source != settings.case_source {
        *settings = settings.clone().with_case_source(source);
    }
    let [one, two, three] = &text.fans;
    readings(ui, [("Fan 1", one.as_str()), ("Fan 2", two), ("Fan 3", three)]);
}

fn graphics_card(ui: &mut Ui, text: &PageText) {
    section(ui, GRAPHICS, "");
    hint(ui, descriptions::GRAPHICS_CARD);
    // "38 °C · fans 0 rpm"
    let (temperature, fans) = text.graphics.split_once(" \u{B7} fans ").unwrap_or((&text.graphics, ""));
    let values = [(text.graphics_name.as_str(), temperature), ("Card fans", fans)];
    readings(ui, values.into_iter().filter(|(_, value)| !value.is_empty()));
}

impl CoolingPage {
    fn messages(&mut self, ui: &mut Ui, app: &Arc<App>, now: &CoolingSnapshot) {
        for problem in &now.problems {
            let tone = if problem.severity == ProblemSeverity::Critical { Tone::Bad } else { Tone::Warn };
            notice(ui, tone, &problem.message, |_| {});
        }
        for conflict in &now.conflicts {
            let text = format!("{}. {}", words::conflict_heading(conflict), conflict.detail);
            notice(ui, Tone::Warn, &text, |ui| {
                if !conflict.can_turn_off() {
                    return;
                }
                let busy = self.turning_off.running();
                let name = format!("Turn off {}", conflict.name);
                if Button::new("Turn it off").primary().enabled(!busy).name(&name).show(ui).clicked()
                    && let Some(cooling) = app.cooling()
                {
                    let conflict: CoolingConflict = conflict.clone();
                    self.turning_off.start(app, move || (conflict.name.clone(), cooling.turn_off(&conflict)));
                }
            });
        }
    }

    fn board(&mut self, ui: &mut Ui, app: &Arc<App>, text: &PageText, now: &CoolingSnapshot, settings: &mut CoolingSettings) {
        section(ui, BOARD, "Based on LibreHardwareMonitor");
        let p = soltex_ui::Palette::of(ui);
        let busy = self.installing.is_some();
        let installed = now.board.state != HelperState::NotInstalled;
        // While the helper is being installed for it, the switch already stands where it was put.
        let mut on = settings.control_board_fans || self.installing == Some(true);
        let row = Row::new("Control motherboard fans").hint(descriptions::BOARD_CONTROL).status(p.text, &text.board_note);
        let flipped = ui.add_enabled_ui(!busy && (installed || self.helper_included || on), |ui| row.switch(ui, &mut on)).inner;
        if flipped {
            if on && !installed { self.change_helper(app, true) } else { settings.control_board_fans = on }
        }
        let doing = match self.installing {
            Some(true) => "Installing\u{2026} Windows asks for permission first.",
            Some(false) => "Removing\u{2026} Windows asks for permission first.",
            None => &text.helper,
        };
        let row = Row::new("Cooling helper").hint(descriptions::BOARD_HELPER).status(p.text, doing);
        let row = if installed { row } else { row.last() };
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // On its own the button would say nothing the switch above doesn't.
            if let Some(button) = text.helper_button.filter(|_| installed)
                && Button::new(button).primary().enabled(!busy).show(ui).clicked()
            {
                self.change_helper(app, true);
            }
            if text.helper_removable && Button::new("Remove").quiet().enabled(!busy).name("Remove the cooling helper").show(ui).clicked() {
                self.change_helper(app, false);
            }
        });
        if !installed {
            return;
        }
        Row::new("Also drive headers that report no speed").hint(descriptions::BOARD_SILENT).switch(ui, &mut settings.board_include_silent);
        let processor = text.processor.iter().map(|value| ("Processor", value.as_str()));
        readings(ui, processor.chain(text.headers.iter().map(|(name, value)| (name.as_str(), value.as_str()))));
    }

    fn change_helper(&mut self, app: &Arc<App>, install: bool) {
        let Some(setup) = app.cooling_helper() else { return };
        self.installing = Some(install);
        self.helper.start(app, move || (install, if install { setup.install() } else { setup.remove() }));
    }

    fn finish(&mut self, app: &Arc<App>) {
        if let Some((name, result)) = self.turning_off.take() {
            match result {
                Ok(()) => app.show(Tone::Good, "Cooling", notices::turned_off(&name)),
                Err(problem) => app.show(Tone::Warn, "Cooling", problem),
            }
        }
        let result = self.helper.take();
        if !self.helper.running() {
            self.installing = None;
        }
        let Some((install, result)) = result else { return };
        match result {
            Ok(()) => {
                let settings = CoolingSettings { control_board_fans: install, ..app.settings.get(&COOLING) };
                app.set_cooling(settings);
                app.show(Tone::Good, "Cooling", if install { notices::HELPER_INSTALLED } else { notices::HELPER_REMOVED });
            }
            Err(problem) => app.show(Tone::Warn, "Cooling", problem),
        }
        if let Some(cooling) = app.cooling() {
            cooling.refresh_board();
        }
    }
}
