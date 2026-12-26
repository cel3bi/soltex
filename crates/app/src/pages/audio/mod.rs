//! Audio: where sound plays and which microphone is used first, the rest behind tabs.

mod apps;
mod channels;
mod editor;
#[cfg(test)]
mod engine_tests;
mod held;
mod microphone;
mod order;
mod shared;
mod sonar;
mod sound;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use egui::Ui;
use soltex_audio::sonar::SonarState;
use soltex_engine::host::Watch;
use soltex_ui::{hint, is_revealing, page, revealed, tabs};

use super::Page;
use crate::app::{App, Channels};
use crate::search::Entry;
use crate::settings::Destination;
use crate::system;

const APPS: &str = "App volume and output";
/// The first row of a microphone that isn't set up.
const SET_UP: &str = "my microphone";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Sound,
    Microphone,
    Apps,
    Channels,
    Sonar,
}

#[derive(Default)]
pub struct AudioPage {
    tab: Tab,
    sound: sound::SoundTab,
    microphone: microphone::MicrophoneTab,
    apps: apps::AppsTab,
    channels: channels::ChannelsTab,
    sonar: sonar::SonarTab,
    /// Sonar was asked whether it is there.
    asked_sonar: bool,
    /// Keeps levels and states coming while they are shown.
    watch: Option<Watch>,
}

impl AudioPage {
    /// Another tab or page was opened.
    fn leave(&mut self, engine: Option<&Channels>) {
        self.microphone.hidden(engine);
        self.channels.hidden();
        self.watch = None;
    }
}

impl Page for AudioPage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::Audio
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        if [sound::OUTPUT, sound::INPUT].iter().any(|anchor| is_revealing(ui.ctx(), anchor)) {
            self.tab = Tab::Sound;
        }
        let before = self.tab;
        let audio = app.audio();
        if revealed(ui.ctx(), APPS) {
            self.tab = Tab::Apps;
        }
        if [microphone::SEND, microphone::TEST, SET_UP].iter().any(|anchor| is_revealing(ui.ctx(), anchor)) {
            self.tab = Tab::Microphone;
        }
        if is_revealing(ui.ctx(), microphone::ADJUST) {
            self.tab = Tab::Microphone;
            self.microphone.adjust();
        }
        if is_revealing(ui.ctx(), channels::ALL) {
            self.tab = Tab::Channels;
        }
        if is_revealing(ui.ctx(), sonar::LINKED) {
            self.tab = Tab::Sonar;
        }
        if is_revealing(ui.ctx(), sonar::FAVORITES) {
            self.tab = Tab::Sonar;
            self.sonar.favorites();
        }
        if is_revealing(ui.ctx(), sonar::AUTOMATIC) {
            self.tab = Tab::Sonar;
            self.sonar.automatic();
        }
        if is_revealing(ui.ctx(), channels::STREAM) {
            self.tab = Tab::Channels;
            self.channels.stream();
        }
        page(
            ui,
            "Audio",
            false,
            |_| {},
            |ui| {
                let mut names =
                    vec![(Tab::Sound, "Sound"), (Tab::Microphone, "Microphone"), (Tab::Apps, "Apps"), (Tab::Channels, "Channels")];
                if let Some(audio) = audio.as_ref().filter(|_| !self.asked_sonar) {
                    self.asked_sonar = true;
                    audio.sonar().watch();
                }
                let sonar = audio.as_ref().map(|audio| audio.sonar().snapshot().state);
                // It shows up once Sonar's place on this PC is known.
                let has_sonar = matches!(sonar, Some(SonarState::NotRunning | SonarState::Off | SonarState::Connected));
                if has_sonar || self.tab == Tab::Sonar {
                    names.push((Tab::Sonar, "Sonar"));
                }
                tabs(ui, &mut self.tab, &names);
                let engine = app.channels();
                if before != self.tab {
                    self.leave(engine.as_deref());
                }
                let Some(audio) = audio else {
                    ui.add_space(18.0);
                    hint(ui, "Audio isn't available right now.");
                    return;
                };
                match self.tab {
                    Tab::Sound => {
                        if let Some((tone, text)) = self.sound.ui(ui, app, &audio) {
                            app.show(tone, "Audio", text);
                        }
                        if sound::windows_settings(ui) {
                            system::open("ms-settings:sound");
                        }
                    }
                    Tab::Apps => self.apps.ui(ui, app, &audio),
                    Tab::Sonar => self.sonar.ui(ui, app, &audio),
                    Tab::Microphone | Tab::Channels => {
                        let Some(engine) = engine else {
                            ui.add_space(18.0);
                            hint(ui, "Audio isn't available right now.");
                            return;
                        };
                        self.watch.get_or_insert_with(|| engine.watch());
                        if self.tab == Tab::Microphone {
                            self.microphone.ui(ui, app, &engine, &audio);
                        } else {
                            self.channels.ui(ui, app, &engine, &audio);
                        }
                    }
                }
            },
        );
    }

    fn hidden(&mut self, app: &Arc<App>) {
        self.leave(app.channels().as_deref());
    }

    fn entries(&self) -> Vec<Entry> {
        let page = Destination::Audio;
        vec![
            Entry::new(
                page,
                "Play sound on headphones, speakers or a monitor",
                "Audio, Sound",
                "output device headset earbuds default playback switch change volume mute loud quiet",
            )
            .at(sound::OUTPUT),
            Entry::new(
                page,
                "Choose the microphone apps hear",
                "Audio, Sound",
                "input device recording default mic level volume mute switch change",
            )
            .at(sound::INPUT),
            Entry::new(page, "Volume and output of one app", "Audio, Apps", "mixer per app route send spotify discord game browser mute")
                .at(APPS),
            Entry::new(
                page,
                "Clean up my microphone",
                "Audio, Microphone",
                "noise removal suppression ai voice processed keyboard fan background broadcast setup sound quality",
            )
            .at(microphone::SEND),
            Entry::new(page, microphone::TEST, "Audio, Microphone", "check level quiet too loud input gain hear").at(microphone::TEST),
            Entry::new(
                page,
                "Microphone equalizer, gate and compressor",
                "Audio, Microphone",
                "eq parametric curve bass treble tone noise gate limiter dsp",
            )
            .at(microphone::ADJUST),
            Entry::new(
                page,
                "Separate volumes for games, chat and music",
                "Audio, Channels",
                "mixer channels game chat media aux start stop audio sonar equalizer balance chatmix",
            )
            .at(channels::ALL),
            Entry::new(
                page,
                "Sonar: one output for every channel",
                "Audio, Sonar",
                "steelseries gg linked headphones speakers switch game chat media aux chatmix",
            )
            .at(sonar::LINKED),
            Entry::new(
                page,
                "Sonar: favorite outputs",
                "Audio, Sonar",
                "steelseries shortcut hotkey ctrl alt 1 2 switch headphones speakers",
            )
            .at(sonar::FAVORITES),
            Entry::new(
                page,
                "Sonar: switch outputs by itself",
                "Audio, Sonar",
                "steelseries automatic priority order device fallback return",
            )
            .at(sonar::AUTOMATIC),
            Entry::new(page, channels::STREAM, "Audio, Channels", "obs streaming personal mix second output twitch").at(channels::STREAM),
        ]
    }
}
