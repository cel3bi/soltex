//! SteelSeries Sonar's own channels, for people who have it: the same things as in GG, without opening GG.

use std::sync::Arc;
use std::time::Duration;

use egui::{RichText, Ui, vec2};
use soltex_audio::sonar::{AutomaticOutput, ChannelId, ChatMix, ChatMixState, Sonar, SonarApp, SonarRoute, SonarSnapshot};
use soltex_audio::{Audio, Pending, devices::Direction, levels};
use soltex_ui::{Button, Palette, Row, Slider, Tone, expander, fonts, hint, icon, icon_button, notice, section, select, toggle_button};

use super::held::Held;
use super::order::{self, Line, Use};
use crate::app::App;

pub const LINKED: &str = "One output for every channel";
pub const FAVORITES: &str = "Favorite outputs";
pub const AUTOMATIC: &str = "Switch outputs by itself";
const DEVICE: f32 = 220.0;
const SLIDER: f32 = 150.0;
/// Below this width a channel's device gets a row of its own.
const ONE_LINE: f32 = 640.0;

#[derive(Default)]
pub struct SonarTab {
    volumes: [Held; 6],
    levels: [f32; 6],
    /// Each button shows its new state before Sonar confirms it.
    muting: [Option<(bool, Pending<()>)>; 6],
    /// The channel, or `None` for all of them, on its way to a device.
    moving: Option<(Option<ChannelId>, String, Pending<()>)>,
    sending: Option<(String, ChannelId, Pending<SonarRoute>)>,
    saving: Vec<Pending<()>>,
    balance: Option<(f32, Pending<()>)>,
    apps: bool,
    favorites: bool,
    automatic: bool,
}

fn glyph(id: ChannelId) -> &'static str {
    match id {
        ChannelId::Master => icon::AUDIO,
        ChannelId::Game => icon::GAME,
        ChannelId::Chat => icon::CHAT,
        ChannelId::Media => icon::MUSIC,
        ChannelId::Aux => icon::SPEAKER,
        ChannelId::Mic => icon::MICROPHONE,
    }
}

fn name(id: ChannelId) -> &'static str {
    match id {
        ChannelId::Master => "All channels",
        ChannelId::Mic => "Microphone",
        id => id.name(),
    }
}

impl SonarTab {
    /// Opens what search found.
    pub fn favorites(&mut self) {
        self.favorites = true;
    }

    pub fn automatic(&mut self) {
        self.automatic = true;
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, audio: &Audio) {
        self.answers(app);
        let service = audio.sonar();
        let sonar = if self.apps { service.watch_apps() } else { service.watch() };
        ui.ctx().request_repaint_after(Duration::from_millis(if sonar.now.is_some() { 33 } else { 250 }));
        ui.add_space(8.0);
        if let Some((title, text)) = sonar.state.notice() {
            notice(ui, Tone::Info, &format!("{title}. {text}"), |ui| {
                if Button::new("Try again").show(ui).clicked() {
                    service.refresh();
                }
            });
        }
        let Some(now) = &sonar.now else {
            if sonar.state.notice().is_none() {
                hint(ui, "Asking Sonar\u{2026}");
            }
            return;
        };
        self.outputs(ui, audio, &sonar, now);
        section(ui, "Channels", "");
        let shown = |id: &ChannelId| now.in_use(*id);
        for id in ChannelId::ALL.into_iter().filter(shown) {
            self.channel(ui, app, audio, &sonar, now, id);
        }
        if let Some(mix) = &sonar.chat_mix {
            self.chat_mix(ui, audio, mix);
        }
        ui.add_space(14.0);
        self.app_list(ui, audio, &sonar);
        self.favorite_outputs(ui, app, audio, &sonar, now);
        self.automatic_output(ui, audio, &sonar);
    }

    fn outputs(&mut self, ui: &mut Ui, audio: &Audio, sonar: &Sonar, now: &SonarSnapshot) {
        let mut linked = sonar.preferences.linked;
        let row = Row::new(LINKED).hint("Off: Game, Chat, Media and Aux can each play somewhere else.");
        let row = if linked { row } else { row.last() };
        if row.switch(ui, &mut linked) {
            let mut next = sonar.preferences.clone();
            next.linked = linked;
            self.saving.push(audio.sonar().save_preferences(next));
        }
        if sonar.preferences.linked {
            let chosen = now.linked_output().map(str::to_owned);
            Row::new("Play on").anchor("sonar output").last().show(ui, |ui| {
                self.device(ui, audio, now, None, "Sonar plays on", chosen, 300.0);
            });
        }
    }

    /// The device of one channel, or of all of them.
    #[allow(clippy::too_many_arguments)]
    fn device(
        &mut self,
        ui: &mut Ui,
        audio: &Audio,
        now: &SonarSnapshot,
        id: Option<ChannelId>,
        label: &str,
        current: Option<String>,
        width: f32,
    ) {
        let direction = id.map_or(Direction::Output, ChannelId::direction);
        let mut choices: Vec<_> = now.choices(direction).into_iter().map(|choice| (Some(choice.id), choice.name)).collect();
        let asked = self.moving.as_ref().filter(|(moving, ..)| *moving == id).map(|(_, to, _)| to.clone());
        let before = asked.or(current);
        if before.is_some() && !choices.iter().any(|(choice, _)| *choice == before) {
            let away = id.map_or_else(|| "Not connected".to_owned(), |id| now.device_name(id));
            choices.push((before.clone(), away));
        }
        let mut chosen = before.clone();
        select(ui, label, &mut chosen, &choices, width);
        if chosen != before
            && let Some(to) = chosen
        {
            let answer = match id {
                Some(id) => audio.sonar().set_device(id, &to),
                None => audio.sonar().set_linked_output(&to),
            };
            self.moving = Some((id, to, answer));
        }
    }

    fn channel(&mut self, ui: &mut Ui, app: &Arc<App>, audio: &Audio, sonar: &Sonar, now: &SonarSnapshot, id: ChannelId) {
        let Some(channel) = now.channel(id) else { return };
        let p = Palette::of(ui);
        let index = id as usize;
        let muted = self.muting[index].as_ref().map_or(channel.muted, |(muted, _)| *muted);
        let ready = now.channel_ready(id);
        let own_device = id == ChannelId::Mic || (id != ChannelId::Master && !sonar.preferences.linked);
        let words = match () {
            () if !ready => "Its device isn't connected.",
            () if muted => "Muted",
            () => "",
        };
        let peak = now.meter_device(id).and_then(|device| audio.windows().peak(device)).filter(|_| !muted);
        let since = Duration::from_secs_f32(ui.input(|input| input.unstable_dt).clamp(0.0, 1.0));
        self.levels[index] = levels::falling(self.levels[index], levels::meter_position(peak), since);

        let one_line = ui.available_width() >= ONE_LINE;
        let anchor = format!("sonar {}", id.name());
        let row = Row::new(name(id)).anchor(&anchor).hint(words).icon(glyph(id));
        let row = row.tint(if ready { p.muted } else { p.warn });
        let row = if own_device && !one_line { row.last() } else { row };
        let label = format!("Where {} plays", name(id));
        let label = if id == ChannelId::Mic { "Sonar listens to" } else { &label };
        let device = channel.device_id.clone();
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            let button = match (id == ChannelId::Mic, muted) {
                (true, false) => icon::MICROPHONE,
                (true, true) => icon::MICROPHONE_OFF,
                (false, false) => icon::AUDIO,
                (false, true) => icon::MUTED,
            };
            let what = format!("{} Sonar {}", if muted { "Unmute" } else { "Mute" }, id.name());
            if toggle_button(ui, button, &what, muted).clicked() {
                self.muting[index] = Some((!muted, audio.sonar().set_muted(id, !muted)));
            }
            let set = |volume| vec![audio.sonar().set_volume(id, volume)];
            let slider = format!("Sonar {} volume", id.name());
            if let Some(problem) = self.volumes[index].show(ui, &slider, SLIDER, self.levels[index], Some(channel.volume), set) {
                app.show(Tone::Warn, "Audio", problem);
            }
            if own_device && one_line {
                ui.add_space(6.0);
                self.device(ui, audio, now, Some(id), label, device.clone(), DEVICE);
            }
        });
        if own_device && !one_line {
            let title = if id == ChannelId::Mic { "Listens to" } else { "Plays on" };
            let row = Row::new(title).anchor(label).child();
            row.show(ui, |ui| self.device(ui, audio, now, Some(id), label, device, 300.0));
        }
    }

    fn chat_mix(&mut self, ui: &mut Ui, audio: &Audio, mix: &ChatMix) {
        let free = mix.state == ChatMixState::Adjustable;
        let shown = self.balance.as_ref().map_or(mix.balance, |(balance, _)| *balance);
        let words = if free { levels::balance(shown) } else { mix.text() };
        Row::new("Game or chat louder").anchor("sonar balance").hint(&words).last().show(ui, |ui| {
            ui.add_enabled_ui(free, |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.label(RichText::new("Chat").font(fonts::regular(fonts::SMALL)));
                let mut balance = (shown * 100.0).round();
                let slider = Slider::new("Sonar balance between game and chat", -100.0..=100.0).step(5.0).width(170.0).default(0.0);
                if slider.show(ui, &mut balance).changed() {
                    self.balance = Some((balance / 100.0, audio.sonar().set_chat_mix(balance / 100.0)));
                }
                ui.label(RichText::new("Game").font(fonts::regular(fonts::SMALL)));
            });
        });
    }

    fn app_list(&mut self, ui: &mut Ui, audio: &Audio, sonar: &Sonar) {
        let mut open = self.apps;
        expander(
            ui,
            "Apps in Sonar",
            "Which channel each app plays into.",
            &mut open,
            |_| {},
            |ui| {
                let apps = match (&sonar.apps, &sonar.apps_problem) {
                    (_, Some(problem)) => return quiet(ui, &format!("Sonar can't list the apps: {problem}")),
                    (None, None) => return quiet(ui, "Looking for apps\u{2026}"),
                    (Some(apps), None) => apps,
                };
                if apps.is_empty() {
                    return quiet(ui, "No app is using sound right now.");
                }
                for (index, found) in apps.iter().enumerate() {
                    self.one_app(ui, audio, found, index + 1 == apps.len());
                }
            },
        );
        self.apps = open;
    }

    fn one_app(&mut self, ui: &mut Ui, audio: &Audio, found: &SonarApp, last: bool) {
        let side = if found.direction == Direction::Input { "microphone" } else { "sound" };
        let key = format!("{} {} {side}", found.name, found.process_id);
        let row = Row::new(&found.name).anchor(&key).hint(if found.direction == Direction::Input { "Its microphone" } else { "" });
        let row = if last { row.last() } else { row };
        row.show(ui, |ui| {
            if found.channels.is_empty() {
                hint(ui, "Can't be moved");
                return;
            }
            let asked = self.sending.as_ref().filter(|(sending, ..)| *sending == key).map(|(_, to, _)| *to);
            let before = asked.or(found.channel);
            let mut choices: Vec<_> = found.channels.iter().map(|id| (Some(*id), name(*id).to_owned())).collect();
            if !choices.iter().any(|(id, _)| *id == before) {
                choices.insert(0, (before, "Not in a channel".to_owned()));
            }
            let mut chosen = before;
            select(ui, &format!("Channel of {}", found.name), &mut chosen, &choices, DEVICE);
            if let Some(to) = chosen.filter(|_| chosen != before) {
                self.sending = Some((key.clone(), to, audio.sonar().route_app(found, to)));
            }
        });
    }

    fn favorite_outputs(&mut self, ui: &mut Ui, app: &Arc<App>, audio: &Audio, sonar: &Sonar, now: &SonarSnapshot) {
        let preferences = &sonar.preferences;
        let mut next = preferences.clone();
        let mut open = self.favorites;
        let words =
            if preferences.shortcuts { "Ctrl + Alt + 1 and 2 switch from any app." } else { "Switch from any app with two shortcuts." };
        expander(
            ui,
            FAVORITES,
            words,
            &mut open,
            |_| {},
            |ui| {
                Row::new("Shortcuts").switch(ui, &mut next.shortcuts);
                for (index, favorite) in next.favorites.iter_mut().enumerate() {
                    let title = format!("Ctrl + Alt + {}", index + 1);
                    let mut choices: Vec<_> =
                        now.choices(Direction::Output).into_iter().map(|choice| (Some(choice.id), choice.name)).collect();
                    if favorite.is_some() && !choices.iter().any(|(id, _)| id == favorite) {
                        let known = sonar.automatic.known.iter().find(|known| Some(&known.id) == favorite.as_ref());
                        choices.push((favorite.clone(), known.map_or("Not connected", |known| known.name.as_str()).to_owned()));
                    }
                    choices.insert(0, (None, "None".to_owned()));
                    let row = Row::new(&title);
                    let row = if index == 1 { row.last() } else { row };
                    row.show(ui, |ui| select(ui, &format!("{title} plays on"), favorite, &choices, 300.0));
                }
            },
        );
        self.favorites = open;
        if next != *preferences {
            app.use_shortcuts(next.shortcuts);
            self.saving.push(audio.sonar().save_preferences(next));
        }
    }

    fn automatic_output(&mut self, ui: &mut Ui, audio: &Audio, sonar: &Sonar) {
        let mut next: AutomaticOutput = sonar.automatic.clone();
        let mut open = self.automatic;
        let words = if next.enabled { sonar.automatic_status.as_str() } else { "Plays on the best output that is connected." };
        expander(
            ui,
            AUTOMATIC,
            words,
            &mut open,
            |_| {},
            |ui| {
                let mut lines: Vec<Line> = next
                    .rows()
                    .into_iter()
                    .map(|row| Line {
                        connected: sonar
                            .now
                            .as_ref()
                            .is_some_and(|now| now.choices(Direction::Output).iter().any(|choice| choice.id == row.id)),
                        used: if row.excluded {
                            Use::Never
                        } else if row.included {
                            Use::Yes
                        } else {
                            Use::No
                        },
                        id: row.id,
                        name: row.name,
                    })
                    .collect();
                Row::new("Automatic switching")
                    .anchor("automatic output on")
                    .hint("Choose at least one output below first.")
                    .switch(ui, &mut next.enabled);
                Row::new("Go back when a better one returns").switch(ui, &mut next.return_to_preferred);
                if next.enabled && next.manual.is_some() {
                    let words = next.manual_text();
                    Row::new("Chosen by hand").hint(&words).show(ui, |ui| {
                        if icon_button(ui, icon::CLOSE, "Forget the output chosen by hand").clicked() {
                            next.clear_manual();
                        }
                    });
                }
                if lines.is_empty() {
                    return quiet(ui, "Outputs show up here once Sonar has seen them.");
                }
                if order::list(ui, &mut lines) {
                    next.priority = lines.iter().filter(|line| line.used == Use::Yes).map(|line| line.id.clone()).collect();
                    next.excluded = lines.iter().filter(|line| line.used == Use::Never).map(|line| line.id.clone()).collect();
                }
            },
        );
        self.automatic = open;
        if next != sonar.automatic {
            self.saving.push(audio.sonar().save_automatic(next));
        }
    }

    /// Takes in what Sonar answered. Only failures need words.
    fn answers(&mut self, app: &Arc<App>) {
        let mut problems = Vec::new();
        for muting in &mut self.muting {
            if let Some(result) = muting.as_mut().and_then(|(_, answer)| answer.try_take()) {
                *muting = None;
                problems.extend(result.err());
            }
        }
        if let Some(result) = self.moving.as_mut().and_then(|(.., answer)| answer.try_take()) {
            self.moving = None;
            problems.extend(result.err());
        }
        if let Some(result) = self.balance.as_mut().and_then(|(_, answer)| answer.try_take()) {
            self.balance = None;
            problems.extend(result.err());
        }
        self.saving.retain_mut(|answer| match answer.try_take() {
            Some(result) => {
                problems.extend(result.err());
                false
            }
            None => true,
        });
        if let Some(result) = self.sending.as_mut().and_then(|(.., answer)| answer.try_take()) {
            self.sending = None;
            match result {
                Ok(SonarRoute::Playing) => {}
                Ok(SonarRoute::Saved) => {
                    app.show(Tone::Info, "Audio", "Saved. If the app is playing now, stop and start its sound to move it.")
                }
                Ok(SonarRoute::NotConfirmed) => app.show(Tone::Warn, "Audio", "Sonar did not confirm the change. Try it again."),
                Err(error) => problems.push(error),
            }
        }
        for problem in problems {
            app.show(Tone::Warn, "Audio", problem.to_string());
        }
    }
}

fn quiet(ui: &mut Ui, text: &str) {
    ui.add_space(10.0);
    hint(ui, text);
    ui.add_space(10.0);
}
