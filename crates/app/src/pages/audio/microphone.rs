//! The microphone, cleaned up and handed to other apps: one switch, the devices, a sound, and a test.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::Ui;
use soltex_audio::devices::{Direction, same_id};
use soltex_audio::microphone::{self as setup, Endpoint, MicrophoneTest, TestResult, Verdict};
use soltex_audio::{Audio, DefaultFor, Pending};
use soltex_engine::host::{AudioBus, AudioView, ChannelProfile, HostSnapshot};
use soltex_engine::microphone::{self as path, PathState, SOUNDS, Setup, Sound};
use soltex_ui::{Button, Palette, Row, Tone, expander, hint, icon, notice, section, select, toggle_button};

use super::editor::{self, SoundEditor};
use super::shared::{self, Needle};
use crate::app::{Action, App, Channels};
use crate::system;

pub const SEND: &str = "Send my voice to other apps";
pub const TEST: &str = "Test my microphone";
pub const ADJUST: &str = "Adjust the sound";
const WIDE: f32 = 300.0;
const METER: f32 = 220.0;
const TEST_LENGTH: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct MicrophoneTab {
    /// The choices before anything is saved.
    draft: Option<Setup>,
    problem: String,
    adjusting: bool,
    editor: SoundEditor,
    test: Option<Test>,
    result: Option<TestResult>,
    making_default: Option<Pending<()>>,
    copied: Option<Instant>,
    into: Needle,
    out: Needle,
}

struct Test {
    heard: MicrophoneTest,
    ends: Instant,
    /// The microphone opened just for the test; `None` while it runs anyway.
    opened: Option<String>,
}

/// The way of the voice as it is now.
struct Now<'a> {
    view: &'a AudioView,
    host: &'a HostSnapshot,
    endpoints: Vec<Endpoint>,
    channel: &'a ChannelProfile,
}

impl MicrophoneTab {
    /// Opens the sound's own controls, for search.
    pub fn adjust(&mut self) {
        self.adjusting = true;
    }

    /// Ends a test nobody watches.
    pub fn hidden(&mut self, channels: Option<&Channels>) {
        if let Some(Test { opened: Some(_), .. }) = self.test.take()
            && let Some(channels) = channels
        {
            channels.test_microphone(None);
        }
        self.editor.close();
    }

    pub fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, channels: &Channels, audio: &Audio) {
        let view = channels.view();
        let Some(host) = shared::connected(ui, channels, &view) else { return };
        let endpoints = shared::endpoints(host);
        let now = Now { view: &view, host, endpoints, channel: &view.profile.channels[AudioBus::Microphone] };
        self.follow_test(ui, app, channels, &now);
        ui.add_space(8.0);
        if now.channel.capture_endpoint_id.is_some() && now.channel.render_endpoint_id.is_some() {
            self.draft = None;
            self.ready(ui, app, channels, audio, &now);
        } else {
            self.first_setup(ui, app, channels, &now);
        }
    }

    fn first_setup(&mut self, ui: &mut Ui, app: &Arc<App>, channels: &Channels, now: &Now<'_>) {
        hint(ui, "Soltex cleans up your microphone and hands the result to Discord, OBS, games and every other app.");
        if !shared::has_cable(&now.endpoints) {
            ui.add_space(8.0);
            notice(ui, Tone::Info, path::NO_CABLE, |ui| {
                if Button::new("Get VB-CABLE").icon(icon::OPEN).show(ui).clicked() {
                    system::open(shared::CABLE_PAGE);
                }
            });
        }
        let draft = self.draft.get_or_insert_with(|| suggested(now));
        // A device that was plugged in since then.
        if draft.microphone.is_none() || draft.destination.is_none() {
            let better = suggested(now);
            draft.microphone = draft.microphone.take().or(better.microphone);
            draft.destination = draft.destination.take().or(better.destination);
        }
        let mut next = draft.clone();
        devices(ui, now, &mut next);
        sounds(ui, &mut next.sound, false);
        if next.microphone != draft.microphone {
            next.input = setup::suggest_input(name_of(now, next.microphone.as_deref()));
        }
        *draft = next;
        ui.add_space(14.0);
        if Button::new("Turn on").primary().min_width(110.0).name("Turn my microphone on").show(ui).clicked() {
            match draft.build(now.channel, &now.host.endpoints) {
                Ok(channel) => {
                    self.problem.clear();
                    save(app, channels, channel);
                    channels.start();
                }
                Err(problem) => self.problem = problem.to_string(),
            }
        }
        if !self.problem.is_empty() {
            ui.add_space(8.0);
            notice(ui, Tone::Warn, &self.problem, |_| {});
        }
    }

    fn ready(&mut self, ui: &mut Ui, app: &Arc<App>, channels: &Channels, audio: &Audio, now: &Now<'_>) {
        let p = Palette::of(ui);
        let destination = now.endpoints.iter().find(|e| !e.is_input && Some(&e.id) == now.channel.render_endpoint_id.as_ref());
        let receiving = destination.and_then(|output| setup::receiving_input(output, &now.endpoints));
        let way = path::describe(now.host, receiving.map(|input| input.name.as_str()));

        let is_on = now.channel.enabled && now.host.start_requested;
        let live = matches!(way.state, PathState::Running | PathState::Muted);
        let (color, words) = match way.state {
            PathState::Running => (p.good, "Your cleaned-up voice is being sent now.".to_owned()),
            PathState::Muted => (p.warn, "Muted. Apps hear silence.".to_owned()),
            PathState::Problem => (p.warn, way.explanation.clone()),
            _ if !is_on => (p.muted, "Off. Apps that use it hear silence.".to_owned()),
            _ => (p.muted, way.explanation.clone()),
        };
        let muted = now.channel.mute;
        let glyph = if live && muted { icon::MICROPHONE_OFF } else { icon::MICROPHONE };
        Row::new(SEND).hint(&words).icon(glyph).tint(color).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let mut on = is_on;
            if soltex_ui::switch(ui, &mut on, SEND).changed() {
                turn(app, channels, now, on);
            }
            let name = if muted { "Unmute my microphone" } else { "Mute my microphone" };
            if live && toggle_button(ui, glyph, name, muted).clicked() {
                shared::edit(app, channels, move |profile| profile.channels[AudioBus::Microphone].mute = !muted);
            }
        });

        let peak = way.input_peak.filter(|_| live).or_else(|| self.tested_peak(now));
        if live || self.test.is_some() {
            Row::new("Your microphone").child().show(ui, |ui| self.into.show(ui, peak, METER));
        }
        if live {
            Row::new("What apps hear").child().show(ui, |ui| self.out.show(ui, way.output_peak, METER));
        }
        if let Some(input) = receiving {
            self.receiving(ui, app, audio, input);
        }

        section(ui, "Setup", "");
        let saved = Setup {
            microphone: now.channel.capture_endpoint_id.clone(),
            input: now.channel.dsp.input_channel,
            destination: now.channel.render_endpoint_id.clone(),
            sound: Sound::of(&now.channel.dsp),
        };
        let mut next = saved.clone();
        devices(ui, now, &mut next);
        if next.microphone != saved.microphone {
            next.input = setup::suggest_input(name_of(now, next.microphone.as_deref()));
        }
        self.testing(ui, app, channels, now, &mut next);
        sounds(ui, &mut next.sound, true);
        if next != saved {
            let was = now.channel.clone();
            let built =
                Setup { sound: next.sound, ..next.clone() }.build(&ChannelProfile { enabled: true, ..was.clone() }, &now.host.endpoints);
            match built {
                Ok(channel) => {
                    save(app, channels, ChannelProfile { enabled: was.enabled, ..channel });
                    if next.sound != saved.sound {
                        self.editor.close();
                    }
                    if saved.sound == Sound::Custom && next.sound != Sound::Custom {
                        offer_custom_back(app, next.sound, was);
                    }
                }
                Err(problem) => app.show(Tone::Warn, "Audio", problem.to_string()),
            }
        }
        self.adjusting(ui, app, channels, now);
    }

    fn receiving(&mut self, ui: &mut Ui, app: &Arc<App>, audio: &Audio, input: &Endpoint) {
        if let Some(result) = self.making_default.as_mut().and_then(Pending::try_take) {
            self.making_default = None;
            match result {
                Ok(()) => app.show(Tone::Good, "Audio", "Apps that follow Windows now hear your cleaned-up voice."),
                Err(error) => app.show(Tone::Warn, "Audio", error.to_string()),
            }
        }
        let devices = audio.windows().devices();
        let is_default = devices.default_device(Direction::Input).is_some_and(|device| same_id(&device.id, &input.id));
        let words = if is_default {
            "Apps that follow Windows use it already. In the others, choose it as the microphone."
        } else {
            "In Discord, OBS or a game, choose it as the microphone."
        };
        let title = format!("Shows up as \u{201C}{}\u{201D}", input.name);
        Row::new(&title).anchor("shows up as").hint(words).child().show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let copied = self.copied.is_some_and(|at| at.elapsed() < Duration::from_secs(2));
            if Button::new(if copied { "Copied" } else { "Copy name" }).min_width(92.0).show(ui).clicked() {
                ui.ctx().copy_text(input.name.clone());
                self.copied = Some(Instant::now());
                ui.ctx().request_repaint_after(Duration::from_secs(2));
            }
            if !is_default {
                let button = Button::new("Use everywhere").tip("Makes it the Windows default microphone.");
                if button.enabled(self.making_default.is_none()).show(ui).clicked() {
                    self.making_default = Some(audio.windows().set_default(&input.id, DefaultFor::Everything));
                }
            }
        });
    }

    fn adjusting(&mut self, ui: &mut Ui, app: &Arc<App>, channels: &Channels, now: &Now<'_>) {
        ui.add_space(2.0);
        let steps = editor::summary(&now.channel.dsp);
        let mut open = self.adjusting;
        let editor = &mut self.editor;
        let edited =
            expander(ui, ADJUST, &steps, &mut open, |_| {}, |ui| editor.ui(ui, true, &now.view.profile.channels[AudioBus::Microphone].dsp));
        if self.adjusting && !open {
            self.editor.close();
        }
        self.adjusting = open;
        if let Some(Some(dsp)) = edited {
            shared::edit(app, channels, move |profile| profile.channels[AudioBus::Microphone].dsp = dsp);
        }
    }

    // ---- the test ----

    fn testing(&mut self, ui: &mut Ui, app: &Arc<App>, channels: &Channels, now: &Now<'_>, next: &mut Setup) {
        let connected = name_of(now, now.channel.capture_endpoint_id.as_deref()).is_some();
        let left = self.test.as_ref().map(|test| test.ends.saturating_duration_since(Instant::now()).as_secs_f32().ceil());
        let words = match left {
            Some(left) => format!("Talk as you would on a call. {left:.0} seconds left."),
            None => "Listens for ten seconds and says what it heard. Nothing is recorded, played or sent.".to_owned(),
        };
        let pressed = Row::new(TEST).hint(&words).show(ui, |ui| {
            let label = if left.is_some() { "Stop" } else { "Test" };
            Button::new(label)
                .min_width(78.0)
                .enabled(connected)
                .name(if left.is_some() { "Stop the test" } else { TEST })
                .show(ui)
                .clicked()
        });
        if pressed && self.test.is_some() {
            self.stop_test(channels);
        } else if pressed {
            self.start_test(app, channels, now);
        }
        let Some(result) = self.result.clone() else { return };
        ui.add_space(8.0);
        let tone = match result.verdict {
            Verdict::Good => Tone::Good,
            Verdict::Silent | Verdict::NoSignal => Tone::Bad,
            _ => Tone::Warn,
        };
        let better = result.loudest_input.filter(|_| matches!(result.verdict, Verdict::WrongInput | Verdict::OneSideOnly));
        notice(ui, tone, &format!("{}. {}", result.title, advice(&result)), |ui| {
            if let Some(input) = better {
                if Button::new(&format!("Use input {}", input + 1)).show(ui).clicked() {
                    next.input = u8::try_from(input).ok();
                    self.result = None;
                }
            } else if Button::new("OK").quiet().name("Close the test result").show(ui).clicked() {
                self.result = None;
            }
        });
        ui.add_space(8.0);
    }

    fn start_test(&mut self, app: &Arc<App>, channels: &Channels, now: &Now<'_>) {
        let running = now.host.channel(AudioBus::Microphone).is_some_and(|status| status.path.as_ref().is_some_and(|path| path.running));
        let Some(id) = now.channel.capture_endpoint_id.clone() else { return };
        if !running {
            channels.test_microphone(Some(id.clone()));
        }
        self.result = None;
        self.test = Some(Test { heard: MicrophoneTest::default(), ends: Instant::now() + TEST_LENGTH, opened: (!running).then_some(id) });
        app.hub.send(crate::hub::Event::Refresh);
    }

    fn stop_test(&mut self, channels: &Channels) {
        if self.test.take().is_some_and(|test| test.opened.is_some()) {
            channels.test_microphone(None);
        }
    }

    /// What the test hears now, at the chosen input.
    fn tested_peak(&self, now: &Now<'_>) -> Option<f32> {
        let opened = self.test.as_ref()?.opened.as_ref()?;
        let probe = now.host.microphone_test.as_ref().filter(|probe| probe.endpoint_id == *opened)?;
        let chosen = now.channel.dsp.input_channel.and_then(|input| probe.peaks.get(usize::from(input)));
        chosen.copied().or_else(|| probe.peaks.iter().copied().reduce(f32::max))
    }

    fn follow_test(&mut self, ui: &Ui, app: &Arc<App>, channels: &Channels, now: &Now<'_>) {
        let Some(test) = &mut self.test else { return };
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        let mut failed = None;
        match &test.opened {
            Some(opened) => {
                if let Some(probe) = now.host.microphone_test.as_ref().filter(|probe| probe.endpoint_id == *opened) {
                    failed = probe.error.clone();
                    test.heard.observe(&probe.peaks, probe.frames);
                }
            }
            None => test.heard.observe_level(now.host.channel(AudioBus::Microphone).and_then(|status| status.peak)),
        }
        // The engine refused: its notice says why.
        let refused = now.view.notice.as_ref().filter(|notice| notice.is_problem && test.opened.is_some());
        if let Some(why) = failed.or_else(|| refused.map(|notice| notice.text.clone())) {
            app.show(Tone::Warn, "Audio", format!("The test could not run: {why}"));
            self.stop_test(channels);
        } else if Instant::now() >= test.ends {
            let configured = now.channel.dsp.input_channel.map(usize::from).filter(|_| test.opened.is_some());
            self.result = Some(test.heard.result(configured));
            self.stop_test(channels);
        }
    }
}

/// The verdict's advice, with this page's own button in mind.
fn advice(result: &TestResult) -> &str {
    match result.verdict {
        Verdict::WrongInput => "Soltex listens to another one, which stayed quiet.",
        Verdict::OneSideOnly => "People would hear you in one ear.",
        _ => &result.advice,
    }
}

fn name_of<'a>(now: &'a Now<'_>, id: Option<&str>) -> Option<&'a str> {
    let id = id?;
    now.endpoints.iter().find(|e| e.is_input && e.is_active && same_id(&e.id, id)).map(|e| e.name.as_str())
}

fn suggested(now: &Now<'_>) -> Setup {
    let microphones = setup::microphones(&now.endpoints, now.channel.capture_endpoint_id.as_deref());
    let destinations = setup::destinations(&now.endpoints, now.channel.render_endpoint_id.as_deref());
    let microphone = setup::suggest_microphone(&microphones, now.channel.capture_endpoint_id.as_deref()).map(str::to_owned);
    Setup {
        input: setup::suggest_input(name_of(now, microphone.as_deref())),
        destination: setup::suggest_destination(&destinations, now.channel.render_endpoint_id.as_deref()).map(str::to_owned),
        microphone,
        sound: Sound::Natural,
    }
}

/// The microphone, its input where there is a choice, and where the voice goes.
fn devices(ui: &mut Ui, now: &Now<'_>, setup: &mut Setup) {
    let list = |choices: Vec<setup::Choice>| -> Vec<(Option<String>, String)> {
        choices.into_iter().map(|choice| (Some(choice.id), choice.label)).collect()
    };
    let microphones = list(setup::microphones(&now.endpoints, setup.microphone.as_deref()));
    Row::new("Microphone").anchor("my microphone").show(ui, |ui| select(ui, "Microphone", &mut setup.microphone, &microphones, WIDE));

    let pair = setup::suggest_input(name_of(now, setup.microphone.as_deref())).is_some();
    if pair || setup.input.is_some() {
        let mut inputs: Vec<(Option<u8>, String)> =
            vec![(Some(0), "Input 1".to_owned()), (Some(1), "Input 2".to_owned()), (None, "All inputs".to_owned())];
        if let Some(other) = setup.input.filter(|input| *input > 1) {
            inputs.insert(2, (Some(other), format!("Input {}", other + 1)));
        }
        let row = Row::new("Plugged into").hint("Which input of your interface.").child();
        row.show(ui, |ui| select(ui, "Input of the interface", &mut setup.input, &inputs, WIDE));
    }

    let destinations = setup::destinations(&now.endpoints, setup.destination.as_deref());
    // One cable, already chosen: nothing to decide.
    if destinations.len() > 1 || setup.destination.is_none() {
        let destinations = list(destinations);
        let row = Row::new("Send it through").hint("A virtual cable. Other apps pick up your voice at its other end.");
        row.show(ui, |ui| select(ui, "Send it through", &mut setup.destination, &destinations, WIDE));
    }
}

fn sounds(ui: &mut Ui, sound: &mut Sound, last: bool) {
    let mut choices: Vec<(Sound, String)> = SOUNDS.into_iter().map(|sound| (sound, sound.title().to_owned())).collect();
    if *sound == Sound::Custom {
        choices.push((Sound::Custom, "Custom".to_owned()));
    }
    let hint = if *sound == Sound::Custom { "Your own adjustments." } else { sound.description() };
    let row = Row::new("Sound").anchor("microphone sound").hint(hint);
    let row = if last { row } else { row.last() };
    row.show(ui, |ui| select(ui, "Microphone sound", sound, &choices, WIDE));
}

fn save(app: &Arc<App>, channels: &Channels, channel: ChannelProfile) {
    shared::edit(app, channels, move |profile| profile.channels[AudioBus::Microphone] = channel.clone());
}

/// One switch for the channel and the engine behind it.
fn turn(app: &Arc<App>, channels: &Channels, now: &Now<'_>, on: bool) {
    if now.channel.enabled != on {
        shared::edit(app, channels, move |profile| profile.channels[AudioBus::Microphone].enabled = on);
    }
    let others = now.view.profile.channels.iter().any(|channel| channel.enabled && channel.bus.is_playback());
    if on && !now.host.start_requested {
        channels.start();
    } else if !on && !others {
        channels.stop();
    }
}

fn offer_custom_back(app: &Arc<App>, sound: Sound, was: ChannelProfile) {
    let back: Action = Arc::new(move |app: &Arc<App>| {
        if let Some(channels) = app.channels() {
            let dsp = was.dsp;
            shared::edit(app, &channels, move |profile| profile.channels[AudioBus::Microphone].dsp = dsp);
        }
    });
    let text = format!("{} replaced your own adjustments.", sound.title());
    app.offer(Tone::Info, "Audio", text, Some(("Undo", back)));
}
