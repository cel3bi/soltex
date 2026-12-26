//! What the Microphone and Channels tabs share.

use std::sync::Arc;
use std::time::Duration;

use egui::{Ui, vec2};
use soltex_audio::levels;
use soltex_audio::microphone::{self, Endpoint};
use soltex_engine::host::{self, AudioProfile, AudioView, Connection, HostSnapshot};
use soltex_ui::{Button, Slider, Tone, hint, meter, notice};

use crate::app::{App, Channels};

/// As loud as a channel gets.
const MOST: f32 = 200.0;
const SILENT: f64 = -80.0;

/// A level as people set it: 100 leaves the sound alone, 200 is as loud as it goes, 0 is silent.
fn percent_of(gain_db: f64) -> f32 {
    if gain_db <= SILENT { 0.0 } else { (100.0 * 10_f64.powf(gain_db / 40.0)).round().min(f64::from(MOST)) as f32 }
}

fn gain_of(percent: f32) -> f64 {
    if percent < 1.0 { SILENT } else { ((4000.0 * (f64::from(percent) / 100.0).log10()).round() / 100.0).clamp(SILENT, 12.0) }
}

/// A channel's level. Returns the new one when it was moved.
pub fn level(ui: &mut Ui, name: &str, width: f32, heard: Option<f32>, gain_db: f64) -> Option<f64> {
    let mut percent = percent_of(gain_db);
    let slider = Slider::new(name, 0.0..=MOST).width(width).default(100.0).reading(|percent| format!("{percent:.0}%"));
    let slider = if let Some(heard) = heard { slider.level(heard) } else { slider };
    slider.show(ui, &mut percent).changed().then(|| gain_of(percent))
}

/// A meter that falls back slowly.
#[derive(Default)]
pub struct Needle(f32);

impl Needle {
    pub fn follow(&mut self, ui: &Ui, peak: Option<f32>) -> f32 {
        let since = Duration::from_secs_f32(ui.input(|input| input.unstable_dt).clamp(0.0, 1.0));
        self.0 = levels::falling(self.0, levels::meter_position(peak), since);
        if self.0 > 0.0 {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
        self.0
    }

    /// As a bar with its reading in words. Used inside a row, so the reading comes first.
    pub fn show(&mut self, ui: &mut Ui, peak: Option<f32>, width: f32) {
        let words = peak.map_or_else(|| "\u{2013}".to_owned(), |peak| format!("{} dB", levels::dbfs(levels::peak_dbfs(peak))));
        let position = self.follow(ui, peak);
        ui.allocate_ui_with_layout(vec2(58.0, 20.0), egui::Layout::right_to_left(egui::Align::Center), |ui| hint(ui, &words));
        meter(ui, position, 0.0, vec2(width, 6.0));
    }
}

/// The engine's word, or, while it doesn't answer, why not.
pub fn connected<'a>(ui: &mut Ui, channels: &Channels, view: &'a AudioView) -> Option<&'a HostSnapshot> {
    match (view.connection, &view.host) {
        (Connection::Connected, Some(host)) => return Some(host),
        (Connection::Lost, _) => {
            ui.add_space(12.0);
            notice(ui, Tone::Warn, &format!("Audio isn't connected. {}", view.status()), |ui| {
                if Button::new("Try again").show(ui).clicked() {
                    channels.refresh();
                }
            });
        }
        _ => {
            ui.add_space(18.0);
            hint(ui, "Connecting to audio\u{2026}");
        }
    }
    None
}

/// Changes the settings, saved and heard at once. What is refused is shown.
pub fn edit(app: &Arc<App>, channels: &Channels, change: impl Fn(&mut AudioProfile) + Send + 'static) {
    if let Err(error) = channels.edit(change) {
        app.show(Tone::Warn, "Audio", error.to_string());
    }
}

/// The engine's devices as microphone setup wants them.
pub fn endpoints(host: &HostSnapshot) -> Vec<Endpoint> {
    let endpoint = |endpoint: &host::Endpoint| Endpoint {
        id: endpoint.id.clone(),
        name: endpoint.name.clone(),
        is_input: endpoint.is_capture,
        is_active: endpoint.is_active,
        cable: endpoint.transport_id.clone(),
    };
    host.endpoints.iter().map(endpoint).collect()
}

/// The output an app has to pick so that its sound comes out of the input `source`.
pub fn feeding_output(source: &str, endpoints: &[Endpoint]) -> Option<Endpoint> {
    let feeds = |output: &&Endpoint| {
        !output.is_input && microphone::receiving_input(output, endpoints).is_some_and(|input| input.id.eq_ignore_ascii_case(source))
    };
    endpoints.iter().find(feeds).cloned()
}

/// Where to get a cable, for people who have none.
pub const CABLE_PAGE: &str = "https://vb-audio.com/Cable/";

pub fn has_cable(endpoints: &[Endpoint]) -> bool {
    endpoints.iter().any(|output| !output.is_input && output.is_active && microphone::receiving_input(output, endpoints).is_some())
}

/// "Headphones (USB Audio Interface)" is "Headphones".
pub fn short(name: &str) -> &str {
    name.split_once(" (").map_or(name, |(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_reads_as_percent_and_keeps_its_ends() {
        assert_eq!([percent_of(0.0), percent_of(12.0), percent_of(-80.0), percent_of(-12.0)], [100.0, 200.0, 0.0, 50.0]);
        assert_eq!([gain_of(100.0), gain_of(200.0), gain_of(0.0), gain_of(1.0)], [0.0, 12.0, -80.0, -80.0]);
        for percent in 1..=200 {
            assert_eq!(percent_of(gain_of(percent as f32)).max(1.0), percent as f32, "{percent} comes back");
        }
    }
}
