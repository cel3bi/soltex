//! A volume while it is moved by hand.

use egui::Ui;
use soltex_audio::Pending;
use soltex_ui::Slider;

/// Keeps the slider where the hand put it until Windows confirmed the change, so that it never jumps back.
#[derive(Default)]
pub struct Held {
    value: Option<f32>,
    answers: Vec<Pending<()>>,
}

impl Held {
    /// Draws the slider. `level` is what is heard now, `now` the volume Windows reports, from 0 to 1, or `None` when there is none to set.
    /// Returns what went wrong with an earlier change.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        name: &str,
        width: f32,
        level: f32,
        now: Option<f32>,
        set: impl FnOnce(f32) -> Vec<Pending<()>>,
    ) -> Option<String> {
        let mut problem = None;
        self.answers.retain_mut(|answer| match answer.try_take() {
            Some(result) => {
                problem = problem.take().or(result.err().map(|error| error.to_string()));
                false
            }
            None => true,
        });
        let mut percent = (self.value.or(now).unwrap_or_default() * 100.0).round();
        let slider = Slider::new(name, 0.0..=100.0).width(width).level(level);
        let slider = slider.reading(|percent| if now.is_some() { format!("{percent:.0}%") } else { "\u{2013}".to_owned() });
        let response = ui.add_enabled_ui(now.is_some(), |ui| slider.show(ui, &mut percent)).inner;
        if response.changed() {
            self.value = Some(percent / 100.0);
            self.answers = set(percent / 100.0);
        } else if self.answers.is_empty() && !response.dragged() {
            self.value = None;
        }
        problem
    }
}
