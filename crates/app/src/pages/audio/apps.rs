//! Every app that has sound open: its volume, and where it plays.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use egui::{Ui, vec2};
use soltex_audio::devices::Reading;
use soltex_audio::mixer::{self, Target};
use soltex_audio::routing::RouteOutcome;
use soltex_audio::sessions::Session;
use soltex_audio::{Audio, Pending, levels};
use soltex_ui::{Row, Tone, hint, icon, select, toggle_button};

use super::held::Held;
use crate::app::{Action, App};
use crate::icons::Icons;

/// Below this width an app's output goes under its volume.
const ONE_LINE: f32 = 680.0;
const SLIDER: f32 = 150.0;
const OUTPUT: f32 = 190.0;

#[derive(Default)]
pub struct AppsTab {
    apps: HashMap<String, Known>,
    moving: Option<Moving>,
    icons: Icons,
}

/// What is remembered for an app between drawings.
#[derive(Default)]
struct Known {
    volume: Held,
    muting: Option<(bool, Vec<Pending<()>>)>,
    level: f32,
    last_seen: u64,
}

/// An app on its way to another output.
struct Moving {
    key: String,
    app: Box<Session>,
    to: Target,
    answer: Pending<RouteOutcome>,
}

fn key(app: &mixer::App) -> String {
    let first = app.sessions.first();
    match first.and_then(|session| session.executable_path.as_deref()) {
        Some(path) => path.to_lowercase(),
        None => format!("{} {}", app.name, first.map_or(0, |session| session.key.process_id)),
    }
}

impl AppsTab {
    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, audio: &Audio) {
        self.finish(app);
        let sessions = audio.windows().sessions();
        let apps = mixer::apps(&sessions);
        ui.add_space(10.0);
        match sessions.reading {
            Reading::Starting => {
                hint(ui, "Looking for apps\u{2026}");
                return;
            }
            Reading::Unavailable => {
                let why = sessions.problems.first().map_or("Windows didn't answer.", String::as_str);
                hint(ui, &format!("Apps can't be read right now: {why}"));
                return;
            }
            _ if apps.is_empty() => {
                hint(ui, "No app is using sound right now. Play something and the app shows up here.");
                return;
            }
            _ => {}
        }
        let targets = mixer::targets(&audio.windows().devices());
        let frame = ui.ctx().cumulative_frame_nr();
        for (index, found) in apps.iter().enumerate() {
            let last = index + 1 == apps.len();
            self.app(ui, app, audio, found, &targets, last);
        }
        if sessions.reading == Reading::Partial {
            ui.add_space(8.0);
            hint(ui, "Some apps can't be read right now. The others still work.");
        }
        self.apps.retain(|_, known| known.last_seen + 1 >= frame);
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }

    fn app(&mut self, ui: &mut Ui, app: &Arc<App>, audio: &Audio, found: &mixer::App, targets: &[Target], last: bool) {
        let key = key(found);
        let known = self.apps.entry(key.clone()).or_default();
        known.last_seen = ui.ctx().cumulative_frame_nr();
        let mut problem = None;
        if let Some((_, answers)) = &mut known.muting {
            answers.retain_mut(|answer| match answer.try_take() {
                Some(result) => {
                    problem = problem.take().or(result.err().map(|error| error.to_string()));
                    false
                }
                None => true,
            });
            if answers.is_empty() {
                known.muting = None;
            }
        }
        let muted = known.muting.as_ref().map_or(found.muted, |(muted, _)| *muted);
        let since = Duration::from_secs_f32(ui.input(|input| input.unstable_dt).clamp(0.0, 1.0));
        known.level = levels::falling(known.level, levels::meter_position(found.peak.filter(|_| !muted)), since);

        let controllable: Vec<&Session> = found.sessions.iter().filter(|session| session.can_control).collect();
        let movable = found.sessions.iter().find(|session| session.can_route());
        let now = movable.and_then(|session| mixer::target_of(&session.output, targets)).cloned();
        let now = self.moving.as_ref().filter(|moving| moving.key == key).map(|moving| moving.to.clone()).or(now);
        let one_line = ui.available_width() >= ONE_LINE;
        let mut target = now.clone();
        let output = |ui: &mut Ui, target: &mut Option<Target>| {
            let choices: Vec<_> = targets.iter().map(|target| (Some(target.clone()), target.name.clone())).collect();
            select(ui, &format!("Where {} plays", found.name), target, &choices, OUTPUT);
        };

        let program = found.sessions.first().and_then(|session| session.executable_path.as_deref());
        let picture = program.and_then(|path| self.icons.of(ui.ctx(), path));
        let row = Row::new(&found.name).hint(&found.status).picture(picture, icon::APP);
        let row = if last || (!one_line && movable.is_some()) { row.last() } else { row };
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            if one_line {
                if movable.is_some() {
                    output(ui, &mut target);
                } else {
                    ui.allocate_space(vec2(OUTPUT, 32.0));
                }
                ui.add_space(6.0);
            }
            let volume = found.volume.filter(|_| !controllable.is_empty());
            let set = |volume| controllable.iter().map(|session| audio.windows().set_session_volume(&session.key, volume)).collect();
            let failed = known.volume.show(ui, &format!("{} volume", found.name), SLIDER, known.level, volume, set);
            problem = problem.take().or(failed);
            ui.add_enabled_ui(!controllable.is_empty(), |ui| {
                let name = format!("{} {}", if muted { "Unmute" } else { "Mute" }, found.name);
                if toggle_button(ui, if muted { icon::MUTED } else { icon::AUDIO }, &name, muted).clicked() {
                    let answers = controllable.iter().map(|session| audio.windows().set_session_muted(&session.key, !muted)).collect();
                    known.muting = Some((!muted, answers));
                }
            });
        });
        if !one_line && movable.is_some() {
            let anchor = format!("{} output", found.name);
            let row = Row::new("Plays on").anchor(&anchor).child();
            let row = if last { row.last() } else { row };
            row.show(ui, |ui| output(ui, &mut target));
        }

        if let Some(problem) = problem {
            app.show(Tone::Warn, "Audio", problem);
        }
        if target != now
            && let (Some(to), Some(session)) = (target, movable)
        {
            let answer = audio.windows().route(session, to.id.as_deref());
            self.moving = Some(Moving { key, app: Box::new(session.clone()), to, answer });
        }
    }

    fn finish(&mut self, app: &Arc<App>) {
        let Some(result) = self.moving.as_mut().and_then(|moving| moving.answer.try_take()) else { return };
        let Some(moving) = self.moving.take() else { return };
        let name = moving.app.name.clone();
        let outcome = match result {
            Ok(outcome) if outcome.done => outcome,
            Ok(outcome) => return app.show(Tone::Warn, "Audio", outcome.message),
            Err(error) => return app.show(Tone::Warn, "Audio", error.to_string()),
        };
        let place = if moving.to.id.is_none() { "the Windows default".to_owned() } else { moving.to.name };
        let text = if outcome.playing_there {
            format!("{name} now plays on {place}.")
        } else {
            format!("{name} will play on {place}. If it is playing now, stop and start its sound to move it.")
        };
        let undo = outcome.undo.map(|id| -> (&str, Action) {
            let session = moving.app;
            let put_back = move |app: &Arc<App>| {
                let (id, session) = (id.clone(), session.clone());
                app.background("undo app output", move |app| {
                    let Some(audio) = app.audio() else { return };
                    match audio.windows().undo_route(&id, &session).wait() {
                        Ok(outcome) if outcome.done => {
                            app.show(Tone::Good, "Audio", format!("{} plays where it did before.", session.name))
                        }
                        Ok(outcome) => app.show(Tone::Warn, "Audio", outcome.message),
                        Err(error) => app.show(Tone::Warn, "Audio", error.to_string()),
                    }
                });
            };
            ("Undo", Arc::new(put_back))
        });
        app.offer(Tone::Good, "Audio", text, undo);
    }
}
