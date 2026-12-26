//! What the notification-area menu holds.

use std::sync::Arc;

use soltex_engine::host::AudioBus;
use soltex_ui::Tone;

use crate::app::App;
use crate::hub::Event;
use crate::settings::{Destination, HIDE_VIGIL};
use crate::tray::Item;

pub fn items(app: &Arc<App>) -> Vec<Item> {
    let send = |event: fn() -> Event| {
        let hub = Arc::clone(&app.hub);
        move || hub.send(event())
    };
    let mut items =
        vec![Item::action("Open Soltex", send(|| Event::Show)), Item::action("Audio", send(|| Event::Go(Destination::Audio, None)))];
    if !app.settings.get(&HIDE_VIGIL) && app.can_lock() {
        let locks = Arc::clone(app);
        items.push(Item::action("Lock with Vigil", move || locks.lock_pc()));
    }
    let audio = audio(app);
    if !audio.is_empty() {
        items.push(Item::Separator);
        items.extend(audio);
    }
    items.extend([Item::Separator, Item::action("Quit Soltex", send(|| Event::Quit(None)))]);
    items
}

fn audio(app: &Arc<App>) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(audio) = app.audio() {
        let output = audio.sound().output;
        let outputs: Vec<_> = output
            .choices
            .into_iter()
            .map(|choice| {
                let checked = output.chosen.as_ref() == Some(&choice.id);
                let app = Arc::clone(app);
                Item::Action { text: choice.name, checked, run: Box::new(move || app.play_through(&choice.id)) }
            })
            .collect();
        if !outputs.is_empty() {
            items.push(Item::Menu("Play sound on".to_owned(), outputs));
        }
    }
    // Only for people who set channels or the microphone up.
    let (Some(channels), Some(profile)) = (app.channels(), app.audio_profile()) else { return items };
    if !profile.channels.iter().any(|channel| channel.enabled) {
        return items;
    }
    let on = app.audio_runs();
    let microphone = profile.channels[AudioBus::Microphone].clone();
    let switch = Arc::clone(&channels);
    let run = move || if on { switch.stop() } else { switch.start() };
    items.push(Item::Action { text: "Channels and microphone on".to_owned(), checked: on, run: Box::new(run) });
    if on && microphone.enabled {
        let app = Arc::clone(app);
        let run = move || {
            if let Err(error) = channels.edit(move |profile| profile.channels[AudioBus::Microphone].mute = !microphone.mute) {
                app.show(Tone::Warn, "Audio", error.to_string());
            }
        };
        items.push(Item::Action { text: "Mute my microphone".to_owned(), checked: microphone.mute, run: Box::new(run) });
    }
    items
}
