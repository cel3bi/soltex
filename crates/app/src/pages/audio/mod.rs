//! Audio: where sound plays and which microphone is used first, the rest behind tabs.

mod apps;
mod held;
mod sound;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use egui::Ui;
use soltex_ui::{hint, is_revealing, page, revealed, tabs};

use super::Page;
use crate::app::App;
use crate::search::Entry;
use crate::settings::Destination;
use crate::system;

const APPS: &str = "App volume and output";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Sound,
    Apps,
}

#[derive(Default)]
pub struct AudioPage {
    tab: Tab,
    sound: sound::SoundTab,
    apps: apps::AppsTab,
}

impl Page for AudioPage {
    fn handles(&self, page: Destination) -> bool {
        page == Destination::Audio
    }

    fn ui(&mut self, ui: &mut Ui, app: &Arc<App>, _: Destination) {
        if [sound::OUTPUT, sound::INPUT].iter().any(|anchor| is_revealing(ui.ctx(), anchor)) {
            self.tab = Tab::Sound;
        }
        if revealed(ui.ctx(), APPS) {
            self.tab = Tab::Apps;
        }
        page(
            ui,
            "Audio",
            false,
            |_| {},
            |ui| {
                tabs(ui, &mut self.tab, &[(Tab::Sound, "Sound"), (Tab::Apps, "Apps")]);
                let Some(audio) = app.audio() else {
                    ui.add_space(18.0);
                    hint(ui, "Audio isn't available right now.");
                    return;
                };
                match self.tab {
                    Tab::Sound => {
                        if let Some((tone, text)) = self.sound.ui(ui, &audio) {
                            app.show(tone, "Audio", text);
                        }
                        if sound::windows_settings(ui) {
                            system::open("ms-settings:sound");
                        }
                    }
                    Tab::Apps => self.apps.ui(ui, app, &audio),
                }
            },
        );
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
        ]
    }
}
