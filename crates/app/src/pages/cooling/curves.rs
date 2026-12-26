//! The curve editor: one curve at a time, kept here while it is being dragged and saved when it is let go.

use egui::Ui;
use soltex_cooling::page::{descriptions, source_temperature};
use soltex_cooling::{CoolingPreset, CoolingSettings, CoolingSnapshot, CoolingTarget, CurveSource, FanCurve};
use soltex_ui::{Button, FanLimits, FanPoint, fan_editor, hint, segmented, select};

/// Below this width the curves are picked from a list.
const SIDE_BY_SIDE: f32 = 520.0;

#[derive(Default)]
pub struct Curves {
    target: Option<CoolingTarget>,
    /// What was loaded, to notice when it changes elsewhere (a preset, another source).
    loaded: Option<(CoolingTarget, CurveSource, FanCurve)>,
    points: Vec<FanPoint>,
    selected: usize,
}

fn label(target: CoolingTarget) -> &'static str {
    match target {
        CoolingTarget::Pump => "Pump",
        CoolingTarget::RadiatorFans => "Radiator fans",
        CoolingTarget::CaseFans => "Case fans",
        CoolingTarget::BoardFans => "Motherboard",
    }
}

fn is_controlled(target: CoolingTarget, settings: &CoolingSettings) -> bool {
    match target {
        CoolingTarget::Pump | CoolingTarget::RadiatorFans => settings.control_kraken,
        CoolingTarget::CaseFans => settings.control_case_fans,
        CoolingTarget::BoardFans => settings.control_board_fans,
    }
}

impl Curves {
    pub fn ui(&mut self, ui: &mut Ui, now: &CoolingSnapshot, settings: &mut CoolingSettings, targets: &[CoolingTarget]) {
        let Some(first) = targets.first() else {
            hint(ui, "The curves appear here once Soltex finds a cooler or fan controller it can set.");
            return;
        };
        let mut target = self.target.filter(|target| targets.contains(target)).unwrap_or(*first);
        ui.add_space(6.0);
        if ui.available_width() >= SIDE_BY_SIDE {
            let choices: Vec<_> = targets.iter().map(|target| (*target, label(*target))).collect();
            segmented(ui, "Curve", &mut target, &choices);
        } else {
            let choices: Vec<_> = targets.iter().map(|target| (*target, label(*target).to_owned())).collect();
            select(ui, "Curve", &mut target, &choices, 220.0);
        }
        ui.add_space(8.0);
        self.target = Some(target);

        let source = settings.source_for(target);
        let saved = (target, source, settings.curve_for(target).clone());
        if self.loaded.as_ref() != Some(&saved) {
            self.points = saved.2.points.iter().map(|point| FanPoint { temperature: point.temperature, duty: point.duty }).collect();
            if self.loaded.as_ref().is_none_or(|(before, ..)| *before != target) {
                self.selected = 0;
            }
            self.loaded = Some(saved);
        }
        let range = settings.range_for(target);
        let limits = FanLimits {
            lowest: range.lowest,
            highest: range.highest,
            full_speed: range.full_speed,
            minimum: target.minimum(),
            most_points: FanCurve::MAXIMUM_POINTS,
        };
        let temperature = source_temperature(target, settings, now).map(|value| value as f32);
        let name = format!("{} curve", label(target));
        let edited = fan_editor(ui, &name, &mut self.points, &mut self.selected, limits, temperature);
        if edited.finished {
            let points: Vec<_> = self.points.iter().map(|point| (point.temperature, point.duty)).collect();
            let curve = FanCurve::new(&points);
            // Selecting a point is no change, and must not turn a preset into a custom one.
            if curve != *settings.curve_for(target) {
                *settings = settings.clone().with_curve(target, &curve);
            }
        }
        let follows = match source {
            CurveSource::Coolant => "coolant temperature",
            CurveSource::GraphicsCard => "graphics card temperature",
            CurveSource::Processor => "processor temperature",
        };
        let state = if is_controlled(target, settings) { "" } else { " Not in use yet: turn its control on above." };
        hint(ui, &format!("Follows the {follows}, with 100% from {} °C.{state}", range.full_speed));
        ui.add_space(4.0);
        hint(ui, descriptions::CURVE);
        ui.add_space(8.0);
        let custom = settings.preset == CoolingPreset::Custom;
        if custom && Button::new("Back to Quiet").quiet().name("Put every curve back to the Quiet preset").show(ui).clicked() {
            *settings = settings.clone().with_preset(CoolingPreset::Quiet);
        }
    }
}
