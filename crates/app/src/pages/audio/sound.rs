//! What most visits are for: where sound plays, and which microphone apps hear. Every device is in plain view, and one
//! click switches.

use std::time::Duration;

use egui::{Ui, vec2};
use soltex_audio::devices::{Direction, Reading};
use soltex_audio::names::DeviceKind;
use soltex_audio::sound::{Chosen, Side};
use soltex_audio::{Audio, Pending, levels};
use soltex_ui::{Tone, hint, icon, link, option_row, section, toggle_button};

use super::held::Held;
use crate::app::App;

pub const OUTPUT: &str = "Play sound on";
pub const INPUT: &str = "Microphone";
/// The two lists sit side by side from this width on.
const SIDE_BY_SIDE: f32 = 620.0;
const GAP: f32 = 40.0;

#[derive(Default)]
pub struct SoundTab {
    output: Column,
    input: Column,
}

#[derive(Default)]
struct Column {
    /// The device that was clicked, until it is in use.
    choosing: Option<(String, Pending<Chosen>)>,
    muting: Option<(bool, Pending<()>)>,
    volume: Held,
    level: f32,
}

fn glyph(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Headphones => icon::HEADPHONES,
        DeviceKind::Speakers | DeviceKind::Virtual => icon::SPEAKER,
        DeviceKind::Monitor => icon::MONITOR,
        DeviceKind::Microphone => icon::MICROPHONE,
    }
}

/// What people listen on most comes first.
fn rank(kind: DeviceKind) -> u8 {
    match kind {
        DeviceKind::Headphones => 0,
        DeviceKind::Speakers | DeviceKind::Microphone => 1,
        DeviceKind::Monitor => 2,
        DeviceKind::Virtual => 3,
    }
}

impl SoundTab {
    /// Returns something to tell the person.
    pub fn ui(&mut self, ui: &mut Ui, app: &App, audio: &Audio) -> Option<(Tone, String)> {
        let sound = audio.sound();
        match sound.reading {
            Reading::Starting => {
                ui.add_space(18.0);
                hint(ui, "Looking for your devices\u{2026}");
                return None;
            }
            Reading::Unavailable => {
                ui.add_space(18.0);
                let devices = audio.windows().devices();
                let why = devices.problems.first().map_or("Windows didn't answer.", String::as_str);
                hint(ui, &format!("Your devices can't be read right now: {why}"));
                return None;
            }
            _ => {}
        }
        let (output, input) = (&mut self.output, &mut self.input);
        let message = if ui.available_width() >= SIDE_BY_SIDE {
            ui.spacing_mut().item_spacing.x = GAP;
            ui.columns(2, |columns| {
                let first = output.ui(&mut columns[0], app, audio, &sound.output);
                first.or(input.ui(&mut columns[1], app, audio, &sound.input))
            })
        } else {
            let first = output.ui(ui, app, audio, &sound.output);
            first.or(input.ui(ui, app, audio, &sound.input))
        };
        // Levels move on their own; nothing else asks for the next drawing.
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        message
    }
}

impl Column {
    fn ui(&mut self, ui: &mut Ui, app: &App, audio: &Audio, side: &Side) -> Option<(Tone, String)> {
        ui.spacing_mut().item_spacing = vec2(8.0, 2.0);
        let is_output = side.direction == Direction::Output;
        let mut message = self.answers(app);
        section(ui, if is_output { OUTPUT } else { INPUT }, "");

        if side.choices.is_empty() {
            hint(ui, if is_output { "No headphones or speakers are connected." } else { "No microphone is connected." });
        }
        let chosen = self.choosing.as_ref().map(|(id, _)| id.as_str()).or(side.chosen.as_deref());
        let mut picked = None;
        let mut choices: Vec<_> = side.choices.iter().collect();
        choices.sort_by_cached_key(|choice| (rank(choice.kind), choice.name.to_lowercase()));
        for choice in choices {
            let is_chosen = chosen == Some(choice.id.as_str());
            let row = option_row(ui, glyph(choice.kind), &choice.name, is_chosen);
            let row = if choice.name == choice.full_name { row } else { row.on_hover_text(&choice.full_name) };
            if row.clicked() && !is_chosen {
                picked = Some(choice.id.clone());
            }
        }
        if let Some(id) = picked {
            let answer = audio.choose(side.direction, &id);
            self.choosing = Some((id, answer));
        }

        ui.add_space(10.0);
        let id = side.chosen.clone().unwrap_or_default();
        let muted = self.muting.as_ref().map_or(side.muted, |(muted, _)| *muted);
        let peak = side.chosen.as_deref().and_then(|id| audio.windows().peak(id)).filter(|_| !muted);
        let since = Duration::from_secs_f32(ui.input(|input| input.unstable_dt).clamp(0.0, 1.0));
        self.level = levels::falling(self.level, levels::meter_position(peak), since);
        ui.add_enabled_ui(side.volume.is_some(), |ui| {
            let slider = (ui.available_width() - 32.0 - 8.0 - 58.0).max(80.0);
            ui.horizontal(|ui| {
                let on = if is_output { icon::AUDIO } else { icon::MICROPHONE };
                let off = if is_output { icon::MUTED } else { icon::MICROPHONE_OFF };
                let name = match (is_output, muted) {
                    (true, false) => "Mute sound",
                    (true, true) => "Unmute sound",
                    (false, false) => "Mute microphone",
                    (false, true) => "Unmute microphone",
                };
                if toggle_button(ui, if muted { off } else { on }, name, muted).clicked() {
                    self.muting = Some((!muted, audio.windows().set_muted(&id, !muted)));
                }
                let name = if is_output { "Volume" } else { "Microphone volume" };
                let problem =
                    self.volume.show(ui, name, slider, self.level, side.volume, |volume| vec![audio.windows().set_volume(&id, volume)]);
                message = message.take().or(problem.map(|problem| (Tone::Warn, problem)));
            });
        });
        if let Some(note) = &side.note {
            ui.add_space(8.0);
            hint(ui, note);
        }
        message
    }

    fn answers(&mut self, app: &App) -> Option<(Tone, String)> {
        let mut message = None;
        if let Some((_, answer)) = &mut self.choosing
            && let Some(result) = answer.try_take()
        {
            self.choosing = None;
            // The tick has moved already; only a failure needs words.
            match result {
                Ok(chosen) if chosen.direction == Direction::Output => app.follow_output(&chosen.id),
                Ok(_) => {}
                Err(error) => message = Some((Tone::Warn, error.to_string())),
            }
        }
        if let Some((_, answer)) = &mut self.muting
            && let Some(result) = answer.try_take()
        {
            self.muting = None;
            message = message.or(result.err().map(|error| (Tone::Warn, error.to_string())));
        }
        message
    }
}

/// The way to everything Windows itself offers.
pub fn windows_settings(ui: &mut Ui) -> bool {
    ui.add_space(22.0);
    link(ui, "Windows sound settings").clicked()
}
