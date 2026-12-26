//! Game, Chat, Media and Aux: each with its own volume, output and sound. What few people need waits behind a chevron.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{RichText, Ui, vec2};
use soltex_audio::microphone::Endpoint;
use soltex_audio::{Audio, levels};
use soltex_engine::host::{
    AudioBus, AudioProfile, AudioView, ChannelProfile, ChannelState, HostSnapshot, PerBus, StreamSend, load_profile, save_profile,
};
use soltex_ui::{Button, Palette, Row, Slider, Tone, expander, fonts, icon, icon_button, inset, notice, section, select, toggle_button};

use super::editor::{self, SoundEditor};
use super::order::{self, Line, Use};
use super::shared::{self, Needle, edit};
use crate::app::{Action, App, Channels};
use crate::dialogs::{Ask, Choose};
use crate::job::Job;
use crate::system;

pub const ALL: &str = "Soltex channels";
pub const STREAM: &str = "Stream mix";
const PLAYBACK: [AudioBus; 4] = [AudioBus::Game, AudioBus::Chat, AudioBus::Media, AudioBus::Aux];
const DEVICE: f32 = 300.0;
const SLIDER: f32 = 170.0;
/// Below this width a channel's volume moves into its details.
const ONE_LINE: f32 = 560.0;
const KINDS: &[(&str, &str)] = &[("Audio profile", "*.json")];

#[derive(Default)]
pub struct ChannelsTab {
    /// The channel whose sound is being edited, in place of the list.
    editing: Option<AudioBus>,
    editor: SoundEditor,
    open: [bool; 5],
    ordering: [bool; 5],
    streaming: bool,
    levels: [Needle; 5],
    personal: Needle,
    stream: Needle,
    to: Job<Vec<PathBuf>>,
    from: Job<Vec<PathBuf>>,
    work: Job<Result<Box<AudioProfile>, String>>,
}

fn glyph(bus: AudioBus) -> &'static str {
    match bus {
        AudioBus::Game => icon::GAME,
        AudioBus::Chat => icon::CHAT,
        AudioBus::Media => icon::MUSIC,
        AudioBus::Aux => icon::SPEAKER,
        AudioBus::Microphone => icon::MICROPHONE,
    }
}

/// What the tab draws from.
struct Now<'a> {
    app: &'a Arc<App>,
    channels: &'a Channels,
    view: &'a AudioView,
    host: &'a HostSnapshot,
    endpoints: Vec<Endpoint>,
    /// The output everything else plays on.
    usual: Option<String>,
}

impl Now<'_> {
    fn edit(&self, change: impl Fn(&mut AudioProfile) + Send + 'static) {
        edit(self.app, self.channels, change);
    }

    fn channel(&self, bus: AudioBus, change: impl Fn(&mut ChannelProfile) + Send + 'static) {
        self.edit(move |profile| change(&mut profile.channels[bus]));
    }
}

impl ChannelsTab {
    /// Opens the stream mix, for search.
    pub fn stream(&mut self) {
        (self.editing, self.streaming) = (None, true);
    }

    pub fn hidden(&mut self) {
        self.editor.close();
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, channels: &Channels, audio: &Audio) {
        self.files(app, channels);
        let view = channels.view();
        let Some(host) = shared::connected(ui, channels, &view) else { return };
        let usual = audio.sound().output.chosen;
        let now = Now { app, channels, view: &view, host, endpoints: shared::endpoints(host), usual };
        ui.add_space(8.0);
        if let Some(bus) = self.editing {
            self.sound(ui, &now, bus);
            return;
        }
        if !shared::has_cable(&now.endpoints) {
            notice(ui, Tone::Info, "Each channel needs a virtual cable that apps can play into. None is installed on this PC.", |ui| {
                if Button::new("Get VB-CABLE").icon(icon::OPEN).show(ui).clicked() {
                    system::open(shared::CABLE_PAGE);
                }
            });
            ui.add_space(8.0);
        }
        self.whole(ui, &now);
        section(ui, "Channels", "Give games, chat and music their own volume, output and sound");
        for bus in PLAYBACK {
            self.channel(ui, &now, bus);
        }
        ui.add_space(14.0);
        self.stream_mix(ui, &now);
        self.profile_file(ui, app);
    }

    // ---- everything together ----

    fn whole(&mut self, ui: &mut Ui, now: &Now<'_>) {
        let p = Palette::of(ui);
        let profile = &now.view.profile;
        let used = PLAYBACK.iter().any(|bus| profile.channels[*bus].enabled);
        let is_on = now.host.start_requested;
        let stream = now.host.stream_mix.as_ref();
        let problem = now.view.notice.as_ref().is_some_and(|notice| notice.is_problem)
            || now.host.last_error.is_some()
            || stream.is_some_and(|mix| mix.failure.is_some());
        let words = match () {
            () if problem => now.view.status(),
            () if stream.is_some_and(|mix| mix.running) => "On, with the stream mix.".to_owned(),
            () if now.host.running => "On".to_owned(),
            () if is_on => "Waiting for your devices.".to_owned(),
            () if used => "Off. Apps that play into a channel are not heard.".to_owned(),
            () => "Switch on the channels you want below, then turn this on.".to_owned(),
        };
        let color = if problem {
            p.warn
        } else if now.host.running {
            p.good
        } else {
            p.muted
        };
        let mut on = is_on;
        let enabled = !now.view.is_switching && (is_on || used || profile.channels[AudioBus::Microphone].enabled);
        ui.add_enabled_ui(enabled, |ui| {
            if Row::new(ALL).hint(&words).icon(icon::AUDIO).tint(color).switch(ui, &mut on) {
                if on { now.channels.start() } else { now.channels.stop() }
            }
        });
        if !used {
            return;
        }

        let shared_output = now.view.shared_output().map(str::to_owned);
        // Into a cable nobody would hear them.
        let audible =
            |id: &String| now.host.endpoint(id).is_some_and(|output| output.transport_id.is_none()) || shared_output.as_ref() == Some(id);
        let outputs = now.view.outputs().into_iter().filter(|output| audible(&output.id));
        let outputs: Vec<_> = outputs.map(|output| (Some(output.id), output.label)).collect();
        let mut chosen = shared_output.clone();
        let words = if shared_output.is_none() { "The channels use different outputs now." } else { "" };
        Row::new("Play all channels on").hint(words).show(ui, |ui| select(ui, "Play all channels on", &mut chosen, &outputs, DEVICE));
        if let Some(id) = chosen.filter(|id| Some(id) != shared_output.as_ref())
            && let Err(error) = now.channels.switch_output(&id)
        {
            now.app.show(Tone::Warn, "Audio", error.to_string());
        }

        let (gain, muted) = (profile.master_gain_db, profile.master_mute);
        Row::new("Volume of all channels").show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if mute(ui, "all channels", muted) {
                now.edit(move |profile| profile.master_mute = !muted);
            }
            if let Some(gain) = shared::level(ui, "Volume of all channels", SLIDER, None, gain) {
                now.edit(move |profile| profile.master_gain_db = gain);
            }
        });

        if profile.channels[AudioBus::Game].enabled && profile.channels[AudioBus::Chat].enabled {
            let problem = now.view.balance_problem().map(|_| "Needs Game and Chat on the same output.");
            let mut balance = (profile.chat_mix * 100.0).round() as f32;
            let words = problem.map_or_else(|| levels::balance(balance / 100.0), str::to_owned);
            Row::new("Game or chat louder").hint(&words).show(ui, |ui| {
                ui.add_enabled_ui(problem.is_none(), |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.label(RichText::new("Chat").font(fonts::regular(fonts::SMALL)));
                    let slider = Slider::new("Balance between game and chat", -100.0..=100.0).step(5.0).width(SLIDER).default(0.0);
                    if slider.show(ui, &mut balance).changed() {
                        let balance = f64::from(balance) / 100.0;
                        now.edit(move |profile| profile.chat_mix = balance);
                    }
                    ui.label(RichText::new("Game").font(fonts::regular(fonts::SMALL)));
                });
            });
        }
    }

    // ---- one channel ----

    fn channel(&mut self, ui: &mut Ui, now: &Now<'_>, bus: AudioBus) {
        let p = Palette::of(ui);
        let profile = &now.view.profile.channels[bus];
        let index = bus as usize;
        let status = now.host.channel(bus);
        let state = status.map_or(ChannelState::Stopped, |status| status.state);
        let shown = now.view.channel(bus);
        let name_of = |id: &Option<String>| now.host.endpoint(id.as_ref()?).map(|endpoint| shared::short(&endpoint.name).to_owned());
        let complete = profile.capture_endpoint_id.is_some() && profile.render_endpoint_id.is_some();
        let (color, words) = match state {
            _ if !profile.enabled => (p.muted, "Off".to_owned()),
            _ if !complete => (p.warn, "Choose where its sound comes from and where it plays.".to_owned()),
            _ if !now.host.start_requested => {
                let place = name_of(&profile.render_endpoint_id).unwrap_or_else(|| "an output that is not connected".to_owned());
                (p.muted, format!("Ready to play on {place}"))
            }
            ChannelState::Running => {
                let place = status.and_then(|status| name_of(&status.active_render_id));
                (p.good, place.map_or_else(|| shown.destination.clone(), |place| format!("Plays on {place}")))
            }
            ChannelState::Failed | ChannelState::Unavailable => (p.warn, shown.reason.clone()),
            ChannelState::Stopped => (p.muted, shown.reason.clone()),
        };
        let level = self.levels[index].follow(ui, shown.peak.filter(|_| !profile.mute));
        let wide = ui.available_width() >= ONE_LINE;
        let mut open = self.open[index];
        let row = Row::new(bus.name()).hint(&words).icon(glyph(bus)).tint(color);
        let row = if open { row.last() } else { row };
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let label = format!("{} {} details", if open { "Close" } else { "Open" }, bus.name());
            if icon_button(ui, if open { icon::CHEVRON_UP } else { icon::CHEVRON_DOWN }, &label).clicked() {
                open = !open;
            }
            let mut on = profile.enabled;
            if soltex_ui::switch(ui, &mut on, bus.name()).changed() {
                let usual = now.usual.clone();
                now.channel(bus, move |channel| {
                    channel.enabled = on;
                    if on && channel.render_endpoint_id.is_none() {
                        channel.render_endpoint_id = usual.clone();
                    }
                });
                open |= on && profile.capture_endpoint_id.is_none();
            }
            if wide && profile.enabled {
                volume(ui, now, bus, level);
            }
        });
        self.open[index] = open;
        if open {
            ui.push_id(bus.name(), |ui| inset(ui, |ui| self.details(ui, now, bus, wide, level)));
            soltex_ui::hairline(ui);
        }
    }

    fn details(&mut self, ui: &mut Ui, now: &Now<'_>, bus: AudioBus, wide: bool, level: f32) {
        let profile = &now.view.profile.channels[bus];
        if !wide {
            Row::new("Volume").show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                volume(ui, now, bus, level);
            });
        }
        let list = |choices: Vec<soltex_engine::host::DeviceChoice>| -> Vec<(Option<String>, String)> {
            choices.into_iter().map(|choice| (Some(choice.id), choice.label)).collect()
        };
        let mut source = profile.capture_endpoint_id.clone();
        let feeds = source.as_deref().and_then(|source| shared::feeding_output(source, &now.endpoints));
        let words = match &feeds {
            Some(output) => format!("In an app or on the Apps tab, choose \u{201C}{}\u{201D} as the output.", shared::short(&output.name)),
            None => "Usually a virtual cable that apps play into.".to_owned(),
        };
        let name = format!("{} takes sound from", bus.name());
        let sources = list(now.view.sources(bus));
        if Row::new("Takes sound from").hint(&words).show(ui, |ui| select(ui, &name, &mut source, &sources, DEVICE)).changed() {
            now.channel(bus, move |channel| channel.capture_endpoint_id = source.clone());
        }

        let mut output = profile.render_endpoint_id.clone();
        let name = format!("{} plays on", bus.name());
        let outputs = list(now.view.destinations(bus));
        if Row::new("Plays on").show(ui, |ui| select(ui, &name, &mut output, &outputs, DEVICE)).changed() {
            now.channel(bus, move |channel| (channel.render_endpoint_id, channel.manual_pin) = (output.clone(), true));
        }

        let steps = editor::summary(&profile.dsp);
        let pressed = Row::new("Sound")
            .hint(&steps)
            .show(ui, |ui| Button::new("Adjust\u{2026}").name(&format!("Adjust {} sound", bus.name())).show(ui).clicked());
        if pressed {
            self.editor.close();
            self.editing = Some(bus);
        }
        self.away(ui, now, bus);
    }

    /// Which outputs take over while the chosen one is away.
    fn away(&mut self, ui: &mut Ui, now: &Now<'_>, bus: AudioBus) {
        let profile = &now.view.profile.channels[bus];
        let open = &mut self.ordering[bus as usize];
        let count = profile.output_priority_ids.len();
        let words = match count {
            0 => "The channel waits until its output is back.".to_owned(),
            1 => "1 other output takes over.".to_owned(),
            _ => format!("{count} other outputs can take over."),
        };
        let was = *open;
        Row::new("When that output is away").hint(&words).last().show(ui, |ui| {
            let label = format!("{} the other outputs of {}", if was { "Close" } else { "Open" }, bus.name());
            if icon_button(ui, if was { icon::CHEVRON_UP } else { icon::CHEVRON_DOWN }, &label).clicked() {
                *open = !was;
            }
        });
        if !was {
            return;
        }
        let mut lines = lines(now, profile);
        if order::list(ui, &mut lines) {
            now.channel(bus, move |channel| {
                let ids = |used: Use| lines.iter().filter(|line| line.used == used).map(|line| line.id.clone()).collect();
                (channel.output_priority_ids, channel.excluded_output_ids) = (ids(Use::Yes), ids(Use::Never));
            });
        }
        let (mut returns, mut first) = (profile.auto_return, profile.manual_pin);
        if Row::new("Go back when it returns").switch(ui, &mut returns) {
            now.channel(bus, move |channel| channel.auto_return = returns);
        }
        let row = Row::new("Prefer the output chosen above").hint("Off: the first connected one in this list is used.").last();
        if row.switch(ui, &mut first) {
            now.channel(bus, move |channel| channel.manual_pin = first);
        }
    }

    fn sound(&mut self, ui: &mut Ui, now: &Now<'_>, bus: AudioBus) {
        let profile = &now.view.profile.channels[bus];
        let mut back = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            back = icon_button(ui, icon::CHEVRON_LEFT, "Back to the channels").clicked();
            let p = Palette::of(ui);
            ui.label(RichText::new(format!("{} sound", bus.name())).font(fonts::semibold(fonts::TITLE)).color(p.bright));
        });
        ui.add_space(6.0);
        back |= ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if let Some(dsp) = self.editor.ui(ui, false, &profile.dsp) {
            now.channel(bus, move |channel| channel.dsp = dsp);
        }
        if back {
            self.editor.close();
            self.editing = None;
        }
    }

    // ---- a second mix ----

    fn stream_mix(&mut self, ui: &mut Ui, now: &Now<'_>) {
        let running = now.host.stream_mix.as_ref().is_some_and(|mix| mix.running);
        let words = if running { "On" } else { "A second mix with its own volumes, for OBS or a call." };
        let mut open = self.streaming;
        expander(ui, STREAM, words, &mut open, |_| {}, |ui| self.stream_rows(ui, now, running));
        self.streaming = open;
    }

    fn stream_rows(&mut self, ui: &mut Ui, now: &Now<'_>, running: bool) {
        let mix = &now.view.profile.stream_mix;
        let outputs: Vec<_> = now.view.outputs().into_iter().map(|output| (Some(output.id), output.label)).collect();
        let (mut mine, mut theirs) = (mix.personal_render_endpoint_id.clone(), mix.stream_render_endpoint_id.clone());
        let idle = !now.host.start_requested;
        ui.add_enabled_ui(idle, |ui| {
            if Row::new("You hear it on").show(ui, |ui| select(ui, "You hear it on", &mut mine, &outputs, DEVICE)).changed() {
                now.edit(move |profile| profile.stream_mix.personal_render_endpoint_id = mine.clone());
            }
            let row = Row::new("The stream gets it on").hint("A virtual cable or a second output. Capture it in your streaming app.");
            if row.show(ui, |ui| select(ui, "The stream gets it on", &mut theirs, &outputs, DEVICE)).changed() {
                now.edit(move |profile| profile.stream_mix.stream_render_endpoint_id = theirs.clone());
            }
        });
        for bus in AudioBus::ALL {
            if now.view.profile.channels[bus].enabled {
                send(ui, now, bus, &mix.sends);
            }
        }
        if let Some(status) = now.host.stream_mix.as_ref().filter(|mix| mix.running) {
            Row::new("Your mix").child().show(ui, |ui| self.personal.show(ui, Some(status.personal_peak), SLIDER));
            Row::new("The stream").child().show(ui, |ui| self.stream.show(ui, Some(status.stream_peak), SLIDER));
        }
        let chosen = mix.personal_render_endpoint_id.is_some() && mix.stream_render_endpoint_id.is_some();
        let words = match () {
            () if running => "Your own volume and the game and chat balance change only what you hear.",
            () if !idle => "Turn off the Soltex channels first.",
            () if !chosen => "Choose two different outputs first.",
            () => "Every channel that is on goes into both mixes.",
        };
        Row::new(if running { "The stream mix is on" } else { "Start the stream mix" }).hint(words).last().show(ui, |ui| {
            if running {
                if Button::new("Stop").min_width(78.0).name("Stop the stream mix").show(ui).clicked() {
                    now.channels.stop();
                }
            } else if Button::new("Start").min_width(78.0).enabled(idle && chosen).name("Start the stream mix").show(ui).clicked() {
                now.channels.start_stream_mix();
            }
        });
    }

    // ---- files ----

    fn profile_file(&mut self, ui: &mut Ui, app: &Arc<App>) {
        section(ui, "Audio profile", "");
        let row = Row::new("Keep a copy of this page")
            .hint("Every channel, the microphone and the stream mix. Devices are only found again on this PC.");
        let busy = self.to.running() || self.from.running() || self.work.running();
        row.last().show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if Button::new("Open\u{2026}").enabled(!busy).name("Open an audio profile").show(ui).clicked() {
                app.ask_for_files(&mut self.from, Ask { title: "Open an audio profile", choose: Choose::File, kinds: KINDS });
            }
            if Button::new("Save\u{2026}").enabled(!busy).name("Save the audio profile").show(ui).clicked() {
                let choose = Choose::Save("audio-profile.json");
                app.ask_for_files(&mut self.to, Ask { title: "Save the audio profile", choose, kinds: KINDS });
            }
        });
    }

    fn files(&mut self, app: &Arc<App>, channels: &Channels) {
        let now = channels.view();
        if let Some(path) = self.to.take().and_then(|files| files.into_iter().next()) {
            match save_profile(&path, &now.profile) {
                Ok(()) => app.show(Tone::Good, "Audio", "Audio profile saved."),
                Err(error) => app.show(Tone::Warn, "Audio", format!("The audio profile could not be saved: {error}")),
            }
        }
        if let Some(path) = self.from.take().and_then(|files| files.into_iter().next()) {
            self.work.start(app, move || match load_profile(&path) {
                Ok(Some(profile)) => profile.validate().map(|()| Box::new(profile)).map_err(|error| error.to_string()),
                Ok(None) => Err("There is no file.".to_owned()),
                Err(error) => Err(error.to_string()),
            });
        }
        match self.work.take() {
            Some(Ok(profile)) => {
                let was = now.profile.clone();
                edit(app, channels, move |current| *current = (*profile).clone());
                let back: Action = Arc::new(move |app: &Arc<App>| {
                    if let Some(channels) = app.channels() {
                        let was = was.clone();
                        edit(app, &channels, move |current| *current = was.clone());
                    }
                });
                app.offer(Tone::Good, "Audio", "Audio profile opened.", Some(("Undo", back)));
            }
            Some(Err(why)) => app.show(Tone::Warn, "Audio", format!("That audio profile could not be opened: {why}")),
            None => {}
        }
    }
}

/// Every output that is connected or was put in the list once: those in use first, in their order.
fn lines(now: &Now<'_>, profile: &ChannelProfile) -> Vec<Line> {
    let line = |id: &String, used: Use| {
        let endpoint = now.host.endpoint(id);
        let name = endpoint.map_or_else(|| "Saved device".to_owned(), |endpoint| endpoint.name.clone());
        Line { id: id.clone(), name, connected: endpoint.is_some_and(|endpoint| endpoint.is_active), used }
    };
    let mut lines: Vec<Line> = profile.output_priority_ids.iter().map(|id| line(id, Use::Yes)).collect();
    let known = |lines: &[Line], id: &str| lines.iter().any(|line| line.id.eq_ignore_ascii_case(id));
    for output in now.view.outputs() {
        let is_chosen = profile.render_endpoint_id.as_deref() == Some(output.id.as_str());
        let is_cable = now.host.endpoint(&output.id).is_some_and(|endpoint| endpoint.transport_id.is_some());
        if !is_chosen && !is_cable && !known(&lines, &output.id) && !profile.excluded_output_ids.contains(&output.id) {
            lines.push(line(&output.id, Use::No));
        }
    }
    for id in &profile.excluded_output_ids {
        if !known(&lines, id) {
            lines.push(line(id, Use::Never));
        }
    }
    lines
}

fn mute(ui: &mut Ui, what: &str, muted: bool) -> bool {
    let name = format!("{} {what}", if muted { "Unmute" } else { "Mute" });
    toggle_button(ui, if muted { icon::MUTED } else { icon::AUDIO }, &name, muted).clicked()
}

/// A channel's mute button and slider, right to left.
fn volume(ui: &mut Ui, now: &Now<'_>, bus: AudioBus, level: f32) {
    let profile = &now.view.profile.channels[bus];
    let muted = profile.mute;
    if mute(ui, bus.name(), muted) {
        now.channel(bus, move |channel| channel.mute = !muted);
    }
    if let Some(gain) = shared::level(ui, &format!("{} volume", bus.name()), SLIDER, Some(level), profile.gain_db) {
        now.channel(bus, move |channel| channel.gain_db = gain);
    }
}

/// How loud a channel is in either mix.
fn send(ui: &mut Ui, now: &Now<'_>, bus: AudioBus, sends: &PerBus<StreamSend>) {
    let send = sends[bus];
    let name = bus.name();
    let change = |change: fn(&mut StreamSend, f64, bool), gain: f64, muted: bool| {
        now.edit(move |profile| change(&mut profile.stream_mix.sends[bus], gain, muted));
    };
    let mut line = |title: &str, whose: &str, gain: f64, muted: bool, set: fn(&mut StreamSend, f64, bool)| {
        Row::new(title).anchor(&format!("{name} {whose}")).child().show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            if mute(ui, &format!("{name} in {whose}"), muted) {
                change(set, gain, !muted);
            }
            if let Some(gain) = shared::level(ui, &format!("{name} volume in {whose}"), SLIDER, None, gain) {
                change(set, gain, muted);
            }
        });
    };
    line(&format!("{name}: you hear"), "your mix", send.personal_gain_db, send.personal_mute, |send, gain, muted| {
        (send.personal_gain_db, send.personal_mute) = (gain, muted);
    });
    line(&format!("{name}: the stream hears"), "the stream", send.stream_gain_db, send.stream_mute, |send, gain, muted| {
        (send.stream_gain_db, send.stream_mute) = (gain, muted);
    });
}
