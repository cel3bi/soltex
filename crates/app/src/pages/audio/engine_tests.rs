//! The Microphone and Channels tabs with a pretend engine: no device is opened and nothing is heard.

use std::sync::{Arc, Mutex};

use egui::accesskit::Role;
use egui::{Key, Vec2, vec2};
use egui_kittest::kittest::{NodeT, Queryable};
use soltex_audio::devices::Direction;
use soltex_engine::host::{AudioBus, AudioProfile, Endpoint, HostSnapshot, PretendEngine};
use soltex_engine::microphone::Sound;

use super::tests::{Pc, connect, plugged_in};
use crate::app::App;
use crate::hub::lock;
use crate::settings::{CONFIRM_QUIT, Destination};
use crate::shell_tests::{Window, still, window};
use crate::tray::Item;

const TALL: Vec2 = vec2(1120.0, 1500.0);

fn device(id: &str, name: &str, is_capture: bool) -> Endpoint {
    Endpoint { id: id.into(), name: name.into(), is_capture, is_active: true, transport_id: None }
}

fn end_of_cable(id: &str, name: &str, is_capture: bool, cable: &str) -> Endpoint {
    Endpoint { transport_id: Some(cable.into()), ..device(id, name, is_capture) }
}

fn devices() -> Vec<Endpoint> {
    vec![
        device("speakers", "Speakers (Desk Audio)", false),
        device("headphones", "Headphones (Wireless Headset)", false),
        end_of_cable("cable-in", "CABLE Input (VB-Audio Virtual Cable)", false, "one"),
        end_of_cable("cable-out", "CABLE Output (VB-Audio Virtual Cable)", true, "one"),
        end_of_cable("game-in", "CABLE-A Input (VB-Audio Cable A)", false, "two"),
        end_of_cable("game-out", "CABLE-A Output (VB-Audio Cable A)", true, "two"),
        device("interface", "Analogue 1 + 2 (Studio Interface)", true),
        device("camera", "Microphone (Webcam)", true),
    ]
}

fn host() -> HostSnapshot {
    HostSnapshot { endpoints: devices(), ..HostSnapshot::default() }
}

/// A microphone and a Game channel that are set up, and off.
fn set_up() -> HostSnapshot {
    let mut profile = AudioProfile::default();
    let microphone = &mut profile.channels[AudioBus::Microphone];
    microphone.capture_endpoint_id = Some("interface".into());
    microphone.render_endpoint_id = Some("cable-in".into());
    microphone.dsp.input_channel = Some(1);
    let game = &mut profile.channels[AudioBus::Game];
    game.enabled = true;
    game.capture_endpoint_id = Some("game-out".into());
    game.render_endpoint_id = Some("speakers".into());
    HostSnapshot { profile, ..host() }
}

fn open(size: Vec2, host: HostSnapshot, tab: &str) -> (Window, PretendEngine, Arc<Mutex<Pc>>) {
    let engine = PretendEngine::new(host);
    let mut pc = plugged_in();
    pc.inputs.extend([("cable-out", "CABLE Output (VB-Audio Virtual Cable)"), ("game-out", "CABLE-A Output (VB-Audio Cable A)")]);
    let pc = Arc::new(Mutex::new(pc));
    let (service, shared) = (engine.clone(), Arc::clone(&pc));
    let mut window = window(size, still(), Some(Destination::Audio), move |app: &App| {
        connect(app, &shared, &app.data.join("Audio"));
        app.use_channels(service.service(app.refresher()));
    });
    window.click(Role::Tab, tab);
    window.until("the engine", |w| w.view.query_by_label("Connecting to audio\u{2026}").is_none());
    (window, engine, pc)
}

fn microphone<T>(engine: &PretendEngine, read: impl FnOnce(&soltex_engine::host::ChannelProfile) -> T) -> T {
    engine.change(|host| read(&host.profile.channels[AudioBus::Microphone]))
}

fn game<T>(engine: &PretendEngine, read: impl FnOnce(&soltex_engine::host::ChannelProfile) -> T) -> T {
    engine.change(|host| read(&host.profile.channels[AudioBus::Game]))
}

fn is_on(window: &Window, name: &str) -> bool {
    window.view.get_by_role_and_label(Role::Switch, name).accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
}

#[test]
fn a_new_microphone_works_after_one_click() {
    let (mut window, engine, pc) = open(vec2(1120.0, 780.0), host(), "Microphone");
    window.shot("page-audio-microphone-new");
    window.click(Role::Button, "Turn my microphone on");
    window.until("the voice", |_| engine.host().running);
    microphone(&engine, |channel| {
        assert!(channel.enabled);
        assert_eq!(channel.capture_endpoint_id.as_deref(), Some("interface"));
        assert!(channel.render_endpoint_id.as_deref().is_some_and(|id| id.ends_with("-in")));
        assert_eq!(Sound::of(&channel.dsp), Sound::Natural);
    });
    window.until("the switch", |w| w.has(Role::Switch, super::microphone::SEND));
    assert!(is_on(&window, super::microphone::SEND));

    window.click(Role::Button, "Use everywhere");
    window.until("the default", |_| lock(&pc).defaults[&Direction::Input].ends_with("-out"));
}

#[test]
fn the_microphone_can_be_muted_and_turned_off() {
    let (mut window, engine, _) = open(TALL, set_up(), "Microphone");
    engine.change(|host| host.profile.channels[AudioBus::Game].enabled = false);
    window.app.channels().unwrap().refresh();
    window.until("off", |w| w.has(Role::Switch, super::microphone::SEND) && !is_on(w, super::microphone::SEND));
    window.click(Role::Switch, super::microphone::SEND);
    window.until("the voice", |w| engine.host().running && w.has(Role::Button, "Mute my microphone"));
    window.shot("page-audio-microphone");
    window.click(Role::Button, "Mute my microphone");
    window.until("the mute", |_| microphone(&engine, |channel| channel.mute));
    window.until("the word", |w| w.view.query_by_label_contains("Muted. Apps hear silence.").is_some());
    window.click(Role::Button, "Unmute my microphone");
    window.until("the voice again", |_| !microphone(&engine, |channel| channel.mute));
    window.click(Role::Switch, super::microphone::SEND);
    // Nothing else is on, so the devices are let go too.
    window.until("the end", |_| !engine.host().start_requested && !microphone(&engine, |channel| channel.enabled));
}

#[test]
fn a_test_finds_the_input_the_microphone_is_plugged_into() {
    let (mut window, _engine, _) = open(TALL, set_up(), "Microphone");
    window.click(Role::Button, super::microphone::TEST);
    window.until("the test", |w| w.has(Role::Button, "Stop the test"));
    window.shot("page-audio-microphone-test");
    // The pretend microphone speaks into the first input; the second is chosen.
    std::thread::sleep(std::time::Duration::from_millis(10_200));
    window.until("the result", |w| w.has(Role::Button, "Use input 1"));
    window.shot("page-audio-microphone-result");
    window.click(Role::Button, "Use input 1");
    window.until("the input", |_| microphone(&_engine, |channel| channel.dsp.input_channel == Some(0)));
}

#[test]
#[ignore = "takes a picture for the README"]
fn the_microphone_picture() {
    let mut host = set_up();
    host.profile.channels[AudioBus::Game].enabled = false;
    let (mut window, engine, _) = open(TALL, host, "Microphone");
    engine.change(|host| {
        let sound = &mut host.profile.channels[AudioBus::Microphone].dsp;
        *sound = Sound::Broadcast.apply(sound);
    });
    window.app.channels().unwrap().refresh();
    window.click(Role::Switch, super::microphone::SEND);
    window.until("the voice", |w| engine.host().running && w.has(Role::Button, "Mute my microphone"));
    window.click(Role::Button, &format!("Open {}", super::microphone::ADJUST));
    window.until("the controls", |w| w.has(Role::Switch, "Noise gate"));
    window.picture("audio", vec2(1120.0, 1180.0));
}

#[test]
fn the_sound_is_adjusted_live_and_can_go_back() {
    let (mut window, engine, _) = open(TALL, set_up(), "Microphone");
    let before = microphone(&engine, |channel| channel.dsp);
    window.click(Role::Button, &format!("Open {}", super::microphone::ADJUST));
    window.until("the controls", |w| w.has(Role::Switch, "Noise gate"));
    window.shot("page-audio-microphone-sound");
    window.click(Role::Switch, "Noise gate");
    window.until("the gate", |_| microphone(&engine, |channel| channel.dsp.gate.enabled) != before.gate.enabled);
    window.view.get_by_role_and_label(Role::Slider, "Level").focus();
    window.view.run_steps(2);
    window.view.key_press(Key::ArrowRight);
    window.until("the level", |_| microphone(&engine, |channel| channel.dsp.gain_db) == before.gain_db + 0.5);
    window.until("the name", |w| w.view.query_by_label_contains("Your own adjustments.").is_some());
    window.click(Role::Button, "Undo my changes");
    window.until("the old sound", |_| microphone(&engine, |channel| channel.dsp) == before);
}

#[test]
fn channels_have_their_own_volume_and_follow_the_output() {
    let (mut window, engine, _) = open(TALL, set_up(), "Channels");
    window.shot("page-audio-channels-off");
    window.click(Role::Switch, super::channels::ALL);
    window.until("sound", |_| engine.host().running);
    window.view.get_by_role_and_label(Role::Slider, "Game volume").focus();
    window.view.run_steps(2);
    window.view.key_press(Key::ArrowLeft);
    window.until("the volume", |_| game(&engine, |channel| (-0.3..0.0).contains(&channel.gain_db)));
    window.click(Role::Button, "Mute Game");
    window.until("the mute", |_| game(&engine, |channel| channel.mute));

    window.click(Role::Button, "Open Game details");
    window.until("the details", |w| w.has(Role::ComboBox, "Game plays on"));
    window.click(Role::Button, "Open the other outputs of Game");
    window.shot("page-audio-channels");
    window.click(Role::ComboBox, "Game plays on");
    window.click(Role::ListBoxOption, "Headphones (Wireless Headset)");
    window.until("the output", |_| game(&engine, |channel| channel.render_endpoint_id.as_deref() == Some("headphones")));

    // Another Windows output takes the channels along.
    window.click(Role::Tab, "Sound");
    window.until("the devices", |w| w.has(Role::RadioButton, "Wireless Headset"));
    window.app.follow_output("speakers");
    window.until("the channel", |_| game(&engine, |channel| channel.render_endpoint_id.as_deref() == Some("speakers")));
}

#[test]
fn a_channels_sound_has_its_own_page() {
    let (mut window, engine, _) = open(TALL, set_up(), "Channels");
    window.click(Role::Button, "Open Game details");
    window.until("the details", |w| w.has(Role::Button, "Adjust Game sound"));
    window.click(Role::Button, "Adjust Game sound");
    window.until("the controls", |w| w.has(Role::Switch, "Stereo"));
    window.click(Role::Switch, "Stereo");
    window.until("the stereo row", |w| w.has(Role::Slider, "Stereo width"));
    window.shot("page-audio-channel-sound");
    assert!(game(&engine, |channel| channel.dsp.stereo.enabled));
    window.keys(&[Key::Escape]);
    window.until("the list", |w| w.has(Role::Switch, super::channels::ALL));
}

#[test]
fn the_stream_mix_starts_once_both_outputs_are_chosen() {
    let mut host = set_up();
    host.profile.stream_mix.personal_render_endpoint_id = Some("headphones".into());
    let (mut window, engine, _) = open(TALL, host, "Channels");
    window.click(Role::Button, &format!("Open {}", super::channels::STREAM));
    window.until("the mix", |w| w.has(Role::Button, "Start the stream mix"));
    window.click(Role::ComboBox, "The stream gets it on");
    window.click(Role::ListBoxOption, "CABLE Input (VB-Audio Virtual Cable)");
    window.until("the output", |_| engine.host().profile.stream_mix.stream_render_endpoint_id.is_some());
    window.click(Role::Button, "Start the stream mix");
    window.until("the stream", |w| w.has(Role::Button, "Stop the stream mix"));
    window.shot("page-audio-stream");
}

#[test]
fn quitting_asks_while_sound_runs() {
    let (mut window, engine, _) = open(vec2(1120.0, 780.0), set_up(), "Channels");
    assert!(window.app.may_quit(false), "nothing runs");
    window.app.start_channels();
    window.until("sound", |w| engine.host().running && w.app.audio_runs());
    assert!(window.app.may_quit(true), "setup said it closes the app");
    assert!(!window.app.may_quit(false));
    window.until("the question", |w| w.has(Role::Button, "Quit"));
    window.shot("app-quit");
    window.keys(&[Key::Escape]);
    window.until("no question", |w| !w.app.asks_to_quit());
    window.app.set(&CONFIRM_QUIT, false);
    assert!(window.app.may_quit(false));
}

#[test]
fn the_tray_menu_offers_outputs_and_only_what_is_set_up() {
    let texts = |items: &[Item]| -> Vec<String> {
        let text = |item: &Item| match item {
            Item::Action { text, checked, .. } => Some(format!("{text}{}", if *checked { " (on)" } else { "" })),
            Item::Menu(text, items) => Some(format!("{text}: {}", items.len())),
            _ => None,
        };
        items.iter().filter_map(text).collect()
    };
    let (mut window, engine, _) = open(vec2(1120.0, 780.0), host(), "Channels");
    assert_eq!(texts(&crate::menu::items(&window.app)), ["Open Soltex", "Audio", "Play sound on: 3", "Quit Soltex"]);
    engine.change(|host| {
        host.profile = set_up().profile;
        host.profile.channels[AudioBus::Microphone].enabled = true;
    });
    window.app.channels().unwrap().refresh();
    window.until("the settings", |w| w.app.audio_profile().is_some_and(|profile| profile.channels[AudioBus::Game].enabled));
    window.app.start_channels();
    window.until("sound", |w| w.app.audio_runs());
    let menu = crate::menu::items(&window.app);
    let names = texts(&menu);
    assert!(names.contains(&"Channels and microphone on (on)".to_owned()) && names.contains(&"Mute my microphone".to_owned()), "{names:?}");
}

#[test]
fn narrow_windows_keep_every_control() {
    let mut set_up = set_up();
    set_up.profile.channels[AudioBus::Chat].enabled = true;
    let (mut window, ..) = open(vec2(460.0, 900.0), set_up.clone(), "Channels");
    window.click(Role::Button, "Open Game details");
    window.until("the volume", |w| w.has(Role::Slider, "Game volume"));
    window.shot("page-audio-channels-narrow");
    let (mut window, ..) = open(vec2(460.0, 900.0), set_up, "Microphone");
    window.until("the switch", |w| w.has(Role::Switch, super::microphone::SEND));
    window.shot("page-audio-microphone-narrow");
    let (mut window, engine, _) = open(vec2(1120.0, 780.0), HostSnapshot::default(), "Microphone");
    window.click(Role::Button, "Turn my microphone on");
    window.view.run_steps(2);
    assert!(!engine.host().start_requested, "there is nothing to open");
    window.shot("page-audio-microphone-nothing");
}
