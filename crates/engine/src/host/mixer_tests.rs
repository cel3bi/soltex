use super::super::models::{ForBus, StreamSend, StreamSourceStatus};
use super::*;
use crate::devices::fake::{World, endpoint};
use std::sync::atomic::{AtomicU32, Ordering};

fn mixer(world: &World) -> Mixer {
    Mixer::new(world.devices(), None, Arc::new(|| ()))
}

fn text(id: &str) -> Option<String> {
    Some(id.to_owned())
}

/// Game on, from its input to speaker A, with speaker B as the second choice.
fn game() -> AudioProfile {
    let mut profile = AudioProfile::default();
    let channel = &mut profile.channels[AudioBus::Game];
    channel.enabled = true;
    channel.capture_endpoint_id = text("capture-game");
    channel.render_endpoint_id = text("speaker-a");
    channel.output_priority_ids = vec!["speaker-a".into(), "speaker-b".into()];
    profile
}

fn with(profile: &AudioProfile, bus: AudioBus, change: impl FnOnce(&mut ChannelProfile)) -> AudioProfile {
    let mut profile = profile.clone();
    change(&mut profile.channels[bus]);
    profile
}

/// Game and chat, both on speaker A.
fn game_and_chat() -> AudioProfile {
    with(&game(), AudioBus::Chat, |channel| {
        channel.enabled = true;
        channel.capture_endpoint_id = text("capture-chat");
        channel.render_endpoint_id = text("speaker-a");
    })
}

fn streaming() -> AudioProfile {
    let mut profile = game();
    profile.stream_mix.personal_render_endpoint_id = text("speaker-a");
    profile.stream_mix.stream_render_endpoint_id = text("speaker-b");
    profile
}

fn status(snapshot: &HostSnapshot, bus: AudioBus) -> &ChannelStatus {
    snapshot.channel(bus).unwrap()
}

fn output_of(snapshot: &HostSnapshot) -> Option<&str> {
    status(snapshot, AudioBus::Game).active_render_id.as_deref()
}

/// Feeds a constant level through the running paths and returns what the output plays at the end.
fn play(world: &World, inputs: &[(&str, f32)], output: &str) -> f32 {
    use crate::resample::Clock;
    let start = world.clock.now() as f64 / 1e9;
    let mut played = Vec::new();
    for step in 0..100 {
        world.clock.set(start + f64::from(step) * 0.01);
        for (id, level) in inputs {
            world.record(id, &mut [*level; 960]);
        }
        played = world.play(output, 480);
    }
    *played.last().unwrap()
}

#[test]
fn nothing_opens_until_it_is_started() {
    let world = World::new();
    let mut mixer = mixer(&world);
    let snapshot = mixer.read();
    assert!(!snapshot.running && !snapshot.start_requested && snapshot.endpoints.len() == 5);
    let snapshot = mixer.apply(game()).unwrap();
    assert!(world.state().events.is_empty(), "saving a profile opened a device");
    assert_eq!(status(&snapshot, AudioBus::Game).state, ChannelState::Stopped);
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Stopped. Start explicitly to open configured audio paths.");

    let snapshot = mixer.start().unwrap();
    assert!(snapshot.running && snapshot.start_requested);
    let game = status(&snapshot, AudioBus::Game);
    assert_eq!((game.state, game.reason.as_str()), (ChannelState::Running, "Selected destination."));
    assert_eq!((game.active_capture_id.as_deref(), game.active_render_id.as_deref()), (Some("capture-game"), Some("speaker-a")));
    assert_eq!(status(&snapshot, AudioBus::Media).reason, "Channel is disabled.");
    let loudness = play(&world, &[("capture-game", 0.125)], "speaker-a");
    // The default headroom is 6 dB.
    assert!((f64::from(loudness) / 0.125 - 10f64.powf(-0.3)).abs() < 0.001, "{loudness}");
    let snapshot = mixer.read();
    let game = status(&snapshot, AudioBus::Game);
    assert_eq!(game.peak, Some(0.125));
    assert!((game.path.as_ref().unwrap().output_peak - loudness).abs() < 1e-4);

    let snapshot = mixer.stop();
    assert!(!snapshot.running && !snapshot.start_requested && !world.anything_open());
    assert!(snapshot.channels.iter().all(|channel| channel.active_render_id.is_none() && channel.state == ChannelState::Stopped));
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Stopped. Start explicitly to open configured audio paths.");
}

#[test]
fn a_new_output_starts_before_the_old_one_ends() {
    let world = World::new();
    let mut mixer = mixer(&world);
    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    let to_b = with(&game(), AudioBus::Game, |channel| channel.render_endpoint_id = text("speaker-b"));
    world.state().refuse_to_open.insert("speaker-b".into(), Error::device("Fixture cannot open endpoint."));
    let snapshot = mixer.apply(to_b.clone()).unwrap();
    assert_eq!(output_of(&snapshot), Some("speaker-a"), "a failed switch must keep what plays");
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Switch failed; previous destination retained: Fixture cannot open endpoint.");
    assert_eq!(world.open("speaker-a"), 1);

    world.state().refuse_to_open.clear();
    world.state().events.clear();
    let snapshot = mixer.apply(to_b.clone()).unwrap();
    assert_eq!(output_of(&snapshot), Some("speaker-b"));
    assert_eq!((world.open("speaker-a"), world.open("speaker-b"), world.open("capture-game")), (0, 1, 1));
    let events = world.state().events.clone();
    let at = |event: &str| events.iter().position(|other| other == event).unwrap();
    assert!(at("start speaker-b") < at("stop speaker-a"), "{events:?}");
    assert!(play(&world, &[("capture-game", 0.5)], "speaker-b") > 0.2, "the new output opened muted and has to become audible");

    // The source can change too, here to a device at another rate.
    world.state().formats.insert("capture-chat".into(), crate::devices::Format { rate: 16000, channels: 1 });
    let snapshot = mixer.apply(with(&to_b, AudioBus::Game, |channel| channel.capture_endpoint_id = text("capture-chat"))).unwrap();
    assert_eq!(status(&snapshot, AudioBus::Game).active_capture_id.as_deref(), Some("capture-chat"));
    assert_eq!(world.open("capture-game"), 0);
}

#[test]
fn falls_back_and_returns_as_the_person_chose() {
    let world = World::new();
    let mut mixer = mixer(&world);
    let to_b = with(&game(), AudioBus::Game, |channel| channel.render_endpoint_id = text("speaker-b"));
    mixer.apply(to_b.clone()).unwrap();
    mixer.start().unwrap();
    world.set_active("speaker-b", false);
    let snapshot = mixer.read();
    assert_eq!(output_of(&snapshot), Some("speaker-a"));
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Using an eligible fallback destination.");
    mixer.apply(with(&to_b, AudioBus::Game, |channel| channel.auto_return = false)).unwrap();
    world.set_active("speaker-b", true);
    assert_eq!(output_of(&mixer.read()), Some("speaker-a"), "without auto-return it stays on the fallback");
    assert_eq!(output_of(&mixer.apply(to_b.clone()).unwrap()), Some("speaker-b"));

    let excluded = with(&to_b, AudioBus::Game, |channel| channel.excluded_output_ids = vec!["speaker-a".into(), "speaker-b".into()]);
    let snapshot = mixer.apply(excluded).unwrap();
    assert_eq!((status(&snapshot, AudioBus::Game).state, output_of(&snapshot)), (ChannelState::Unavailable, None));
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "No eligible output is available. Device preferences were retained.");
    assert!(snapshot.start_requested && !snapshot.running, "armed, but nothing plays");

    world.state().refuse_to_open.insert("speaker-b".into(), Error::device("Fixture cannot open endpoint."));
    let snapshot = mixer.apply(to_b).unwrap();
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Destination unavailable: Fixture cannot open endpoint.");
    assert_eq!(output_of(&mixer.read()), Some("speaker-a"), "an output that doesn't open is skipped for the next one");
    // It is tried again after five seconds, on the mixer's clock.
    world.state().refuse_to_open.clear();
    assert_eq!(output_of(&mixer.read()), Some("speaker-a"));
    world.clock.set(7.0);
    assert_eq!(output_of(&mixer.read()), Some("speaker-b"));
}

#[test]
fn the_output_follows_the_pin_the_list_and_the_choice() {
    let endpoints = ["a", "b", "c"].map(|id| endpoint(id, id, false));
    let mut channel = ChannelProfile {
        render_endpoint_id: text("a"),
        output_priority_ids: vec!["missing".into(), "b".into(), "c".into()],
        ..ChannelProfile::default()
    };
    let select = |channel: &ChannelProfile, current: Option<&str>, chosen| {
        select_output(channel, &endpoints, |_| true, current, chosen).map(str::to_owned)
    };
    assert_eq!(select(&channel, None, false), text("a"));
    channel.manual_pin = false;
    assert_eq!(select(&channel, None, false), text("b"), "without the pin the list decides");
    assert_eq!(select(&channel, Some("c"), true), text("a"), "a fresh choice always wins");
    channel.auto_return = false;
    assert_eq!(select(&channel, Some("c"), false), text("c"));
    channel.excluded_output_ids = vec!["c".into(), "b".into()];
    assert_eq!(select(&channel, Some("c"), false), text("a"));
    channel.render_endpoint_id = None;
    assert_eq!(select(&channel, None, false), None, "nothing is ever picked silently");
}

#[test]
fn trouble_with_the_device_list_does_not_stop_what_plays() {
    let world = World::new();
    let mut mixer = mixer(&world);
    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    world.state().list_fails = true;
    let snapshot = mixer.read();
    assert_eq!(snapshot.last_error.as_deref(), Some("Device observation failed: Fixture unplug event."));
    assert_eq!(output_of(&snapshot), Some("speaker-a"));
    world.state().list_fails = false;
    assert_eq!(mixer.read().last_error, None, "the message goes when the trouble does");
}

#[test]
fn a_lost_device_is_replaced_and_a_changed_one_opened_again() {
    let world = World::new();
    let told = Arc::new(AtomicU32::new(0));
    let count = told.clone();
    let mut mixer = Mixer::new(world.devices(), None, Arc::new(move || _ = count.fetch_add(1, Ordering::Relaxed)));
    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    // The person changes the speaker's sound format: the device is still there and is opened again at once.
    world.state().formats.insert("speaker-a".into(), crate::devices::Format { rate: 44100, channels: 2 });
    world.lose("speaker-a", ErrorKind::DeviceChanged, "The device was unplugged or its sound format changed.");
    assert_eq!(told.load(Ordering::Relaxed), 1);
    let before = world.state().fresh_lists;
    let snapshot = mixer.read();
    assert_eq!((output_of(&snapshot), snapshot.running), (Some("speaker-a"), true));
    assert_eq!(world.state().fresh_lists, before + 1, "after a loss the device list is read again");
    assert_eq!(world.open("speaker-a"), 1);

    // Unplugged: Windows no longer lists it as active, so the next output takes over.
    world.set_active("speaker-a", false);
    world.lose("speaker-a", ErrorKind::DeviceChanged, "Gone.");
    assert_eq!(output_of(&mixer.read()), Some("speaker-b"));
    world.set_active("speaker-a", true);
    assert_eq!(output_of(&mixer.read()), Some("speaker-a"));

    // A source that breaks says nothing about the output, which must not be blamed for it.
    world.lose("capture-game", ErrorKind::Device, "Fixture broke.");
    let snapshot = mixer.read();
    assert_eq!((output_of(&snapshot), status(&snapshot, AudioBus::Game).state), (None, ChannelState::Unavailable));
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Source unavailable: Fixture broke.");
    world.clock.set(7.0);
    assert_eq!(output_of(&mixer.read()), Some("speaker-a"));

    // One that changes again and again is left alone after a few tries.
    let mut tries = 0;
    while output_of(&mixer.read()).is_some() {
        world.lose("speaker-a", ErrorKind::DeviceChanged, "Again.");
        world.lose("capture-game", ErrorKind::DeviceChanged, "Again.");
        world.state().refuse_to_open.insert("capture-game".into(), Error::new(ErrorKind::DeviceChanged, "Again."));
        tries += 1;
        assert!(tries < 2);
    }
    let events = |world: &World| world.state().events.iter().filter(|event| event.starts_with("open speaker")).count();
    for _ in 0..5 {
        mixer.read();
    }
    let settled = events(&world);
    mixer.read();
    mixer.read();
    assert_eq!(events(&world), settled, "a broken device is not opened in a loop");
}

#[test]
fn a_change_that_does_not_fit_the_device_is_reported_and_changes_nothing() {
    let world = World::new();
    let mut mixer = mixer(&world);
    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    let snapshot = mixer.apply(with(&game(), AudioBus::Game, |channel| channel.dsp.input_channel = Some(5))).unwrap();
    let game = status(&snapshot, AudioBus::Game);
    assert_eq!((game.state, game.active_render_id.as_deref()), (ChannelState::Running, Some("speaker-a")));
    assert!(game.reason.starts_with("Channel update failed: "), "{}", game.reason);
}

#[test]
fn unchanged_settings_are_not_sent_again() {
    let world = World::new();
    let mut mixer = mixer(&world);
    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    let settings = mixer.channels[0].path.as_ref().unwrap().settings;
    mixer.read();
    assert_eq!(mixer.channels[0].path.as_ref().unwrap().settings, settings);
    assert_eq!(world.state().events, ["open speaker-a", "open capture-game", "start speaker-a", "start capture-game"]);
}

#[test]
fn a_device_that_never_closes_blocks_a_new_start() {
    let world = World::new();
    let mut mixer = mixer(&world);
    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    world.state().refuse_to_close.insert("speaker-a".into());
    let snapshot = mixer.stop();
    assert_eq!(snapshot.last_error.as_deref(), Some("Closing Game: Fixture did not close."));
    assert!(!world.anything_open());
    assert!(mixer.start().unwrap_err().message().starts_with("Restart the audio host before opening audio"));
    assert!(mixer.start_stream().unwrap_err().message().contains("did not confirm shutdown"));
    assert!(mixer.close().is_err());
}

#[test]
fn the_balance_needs_both_sides_on_the_same_output() {
    let mut profile = game_and_chat();
    (profile.chat_mix, profile.master_gain_db) = (1.0, -3.0);
    let effective = |profile: &AudioProfile, bus, output| effective_settings(profile, bus, output, true);
    assert!(effective(&profile, AudioBus::Game, "speaker-a").mute, "all the way to chat mutes the game");
    let chat = effective(&profile, AudioBus::Chat, "speaker-a");
    assert_eq!((chat.mute, chat.gain_db), (false, -3.0));
    assert!(!effective(&profile, AudioBus::Game, "speaker-b").mute, "another output has nothing to balance");
    assert!(!effective_settings(&profile, AudioBus::Game, "speaker-a", false).mute, "nor has a game without chat");
    profile.master_mute = true;
    assert!(effective(&profile, AudioBus::Media, "speaker-a").mute);
    let microphone = effective(&profile, AudioBus::Microphone, "speaker-a");
    assert_eq!((microphone.mute, microphone.gain_db), (false, 0.0), "the master level is not for the microphone");
    profile.channels[AudioBus::Media].gain_db = 12.0;
    profile.channels[AudioBus::Media].dsp.gain_db = 24.0;
    assert_eq!(effective(&profile, AudioBus::Media, "speaker-a").gain_db, 24.0);

    let world = World::new();
    let mut mixer = mixer(&world);
    (profile.master_mute, profile.master_gain_db) = (false, 0.0);
    world.state().refuse_to_open.insert("capture-chat".into(), Error::device("Fixture cannot open endpoint."));
    mixer.apply(profile.clone()).unwrap();
    mixer.start().unwrap();
    assert!(!mixer.channels[0].path.as_ref().unwrap().settings.mute, "chat didn't start, so the game stays audible");
    world.state().refuse_to_open.clear();
    mixer.apply(profile).unwrap();
    assert!(mixer.channels[0].path.as_ref().unwrap().settings.mute);
    assert!(!mixer.channels[1].path.as_ref().unwrap().settings.mute);
}

#[test]
fn loops_through_a_cable_are_refused() {
    let world = World::new();
    let cable = |id: &str, name: &str, is_capture| Endpoint { transport_id: text("same-cable"), ..endpoint(id, name, is_capture) };
    world.state().endpoints.extend([cable("cable-in", "CABLE Input", false), cable("cable-out", "CABLE Output", true)]);
    let mut mixer = mixer(&world);
    let itself = with(&game(), AudioBus::Game, |channel| {
        channel.capture_endpoint_id = text("cable-out");
        channel.render_endpoint_id = text("cable-in");
        channel.output_priority_ids.clear();
    });
    mixer.apply(itself).unwrap();
    let snapshot = mixer.start().unwrap();
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Capture and output share one cable transport; feedback route rejected.");
    assert!(world.state().events.is_empty());
    let through_microphone =
        with(&with(&game(), AudioBus::Game, |channel| channel.capture_endpoint_id = text("cable-out")), AudioBus::Microphone, |channel| {
            channel.enabled = true;
            channel.capture_endpoint_id = text("capture-mic");
            channel.render_endpoint_id = text("missing");
            channel.output_priority_ids = vec!["cable-in".into()];
        });
    let snapshot = mixer.apply(through_microphone).unwrap();
    for bus in [AudioBus::Game, AudioBus::Microphone] {
        assert_eq!(status(&snapshot, bus).reason, "Cross-channel cable feedback or monitoring route rejected.");
    }
    world.state().endpoints.push(Endpoint { transport_id: text("same-cable"), ..endpoint("cable-out-2", "CABLE Output 16ch", true) });
    let twice = with(&game(), AudioBus::Game, |channel| channel.capture_endpoint_id = text("cable-out"));
    let twice = with(&twice, AudioBus::Chat, |channel| {
        channel.enabled = true;
        channel.capture_endpoint_id = text("cable-out-2");
        channel.render_endpoint_id = text("speaker-a");
    });
    let snapshot = mixer.apply(twice).unwrap();
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Two channels cannot claim the same cable transport.");
    world.state().endpoints.iter_mut().find(|endpoint| endpoint.id == "speaker-a").unwrap().name = "SteelSeries SONAR - Game".into();
    let snapshot = mixer.apply(with(&game(), AudioBus::Game, |channel| channel.manual_pin = true)).unwrap();
    assert_eq!(status(&snapshot, AudioBus::Game).reason, "Sonar endpoints are excluded from the independent graph.");
}

#[test]
fn a_microphone_test_measures_and_opens_nothing_else() {
    let world = World::new();
    let mut mixer = mixer(&world);
    assert!(mixer.read().microphone_test.is_none() && world.state().events.is_empty());
    assert_eq!(mixer.start_test("speaker-a").unwrap_err().message(), "The selected capture input is unavailable.");
    assert!(world.state().events.is_empty());
    world.state().formats.insert("capture-mic".into(), crate::devices::Format { rate: 96000, channels: 2 });
    let snapshot = mixer.start_test("capture-mic").unwrap();
    assert!(!snapshot.running && !snapshot.start_requested);
    assert!(snapshot.microphone_test.is_some_and(|test| test.running && test.frames == 0 && test.peaks.is_empty()));
    world.record("capture-mic", &mut [0.001, -0.25, f32::NAN, 0.15].repeat(480));
    let test = mixer.read().microphone_test.unwrap();
    assert_eq!((test.sample_rate, test.channels, test.frames, test.peaks.as_slice()), (96000, 2, 960, &[0.001, 0.25][..]));
    assert!((f64::from(test.rms[1]) - ((0.0625f64 + 0.0225) / 2.0).sqrt()).abs() < 1e-6 && test.rms[0] < 0.001);
    assert_eq!(crate::testing::memory_use(|| world.record("nothing", &mut [])), 2, "only the pretend devices use memory");
    assert!(world.state().events.iter().all(|event| event.ends_with("capture-mic")));

    mixer.start_test("capture-chat").unwrap();
    assert_eq!((world.open("capture-mic"), world.open("capture-chat")), (0, 1));
    world.clock.set(17.0);
    let test = mixer.read().microphone_test.unwrap();
    assert!(!test.running && test.endpoint_id == "capture-chat" && !world.anything_open(), "a test ends after 15 seconds");
    mixer.start_test("capture-mic").unwrap();
    mixer.stop();
    assert!(!world.anything_open());
    mixer.start_test("capture-mic").unwrap();
    world.lose("capture-mic", ErrorKind::DeviceChanged, "Unplugged.");
    let test = mixer.read().microphone_test.unwrap();
    assert!(!test.running && test.error.as_deref() == Some("Unplugged.") && !world.anything_open());

    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    assert!(mixer.start_test("capture-game").unwrap_err().message().starts_with("Stop audio before testing"));
    mixer.start_test("capture-mic").unwrap();
    world.state().endpoints.push(endpoint("sonar", "SteelSeries Sonar - Microphone", true));
    assert_eq!(mixer.start_test("sonar").unwrap_err().message(), "Choose the physical microphone input, not Sonar.");
    mixer.close().unwrap();
    assert!(!world.anything_open() && world.state().closed);
}

#[test]
fn the_stream_mix_and_the_channels_take_turns() {
    let world = World::new();
    let mut mixer = mixer(&world);
    mixer.apply(streaming()).unwrap();
    assert!(world.state().events.is_empty());
    mixer.start().unwrap();
    assert!(mixer.start_stream().unwrap_err().message().starts_with("Stop the current audio mode"));
    mixer.stop();
    let snapshot = mixer.start_stream().unwrap();
    let mix = snapshot.stream_mix.unwrap();
    assert!(snapshot.running && snapshot.start_requested && mix.running);
    assert_eq!((mix.personal_render_endpoint_id.as_str(), mix.stream_render_endpoint_id.as_str()), ("speaker-a", "speaker-b"));
    assert!(matches!(&mix.sources[..], [StreamSourceStatus { bus: AudioBus::Game, .. }]));
    assert_eq!(world.open("capture-game"), 1, "each source is recorded once");
    assert_eq!(mixer.start().unwrap_err().message(), "Stop stream mix before starting normal channels.");
    assert!(mixer.start_test("capture-mic").is_err());

    let mut changed = streaming();
    changed.master_mute = true;
    changed.stream_mix.sends[AudioBus::Game].stream_gain_db = -12.0;
    mixer.apply(changed.clone()).unwrap();
    // The master belongs to the personal mix.
    assert!(play(&world, &[("capture-game", 0.5)], "speaker-a").abs() < 1e-6);
    let expected = 0.5 * 10f64.powf(-18.0 / 20.0);
    assert!((f64::from(play(&world, &[("capture-game", 0.5)], "speaker-b")) - expected).abs() < 1e-3);

    let mut rerouted = changed.clone();
    rerouted.stream_mix.personal_render_endpoint_id = text("speaker-b");
    assert!(mixer.apply(rerouted).unwrap_err().message().starts_with("Stop stream mix before changing"));
    let more = with(&changed, AudioBus::Chat, |channel| {
        channel.enabled = true;
        channel.capture_endpoint_id = text("capture-chat");
    });
    assert!(mixer.apply(more).is_err());
    assert_eq!(mixer.read().profile, changed, "a refused change is not kept");

    world.state().list_fails = true;
    world.lose("speaker-b", ErrorKind::Device, "Fixture render unplugged.");
    let snapshot = mixer.read();
    let mix = snapshot.stream_mix.unwrap();
    assert!(!snapshot.running && !snapshot.start_requested && !mix.running);
    assert_eq!(mix.failure.as_deref(), Some("Fixture render unplugged."));
    assert!(!world.anything_open());
    world.state().list_fails = false;
    assert!(mixer.start().is_err(), "the person sees the failure and stops first");
    assert!(mixer.stop().stream_mix.is_none());
}

#[test]
fn the_stream_mix_comes_back_after_a_format_change() {
    let world = World::new();
    let mut mixer = mixer(&world);
    mixer.apply(streaming()).unwrap();
    mixer.start_stream().unwrap();
    world.state().formats.insert("speaker-b".into(), crate::devices::Format { rate: 96000, channels: 2 });
    world.lose("speaker-b", ErrorKind::DeviceChanged, "Changed.");
    let snapshot = mixer.read();
    assert!(snapshot.running && snapshot.stream_mix.unwrap().running && world.open("speaker-b") == 1);
    world.set_active("speaker-b", false);
    world.lose("speaker-b", ErrorKind::DeviceChanged, "Unplugged.");
    let mix = mixer.read().stream_mix.unwrap();
    assert!(!mix.running && mix.failure.as_deref() == Some("Unplugged.") && !world.anything_open());
}

#[test]
fn a_stream_mix_that_cannot_work_opens_nothing() {
    let world = World::new();
    let mut mixer = mixer(&world);
    let mut refused = |profile: AudioProfile| {
        mixer.apply(profile).unwrap();
        mixer.start_stream().unwrap_err().message().to_owned()
    };
    let change = |change: &dyn Fn(&mut AudioProfile)| {
        let mut profile = streaming();
        change(&mut profile);
        profile
    };
    let same = refused(change(&|profile| profile.stream_mix.stream_render_endpoint_id = text("speaker-a")));
    assert!(same.contains("must be independent destinations"));
    assert!(refused(change(&|profile| profile.stream_mix.stream_render_endpoint_id = None)).contains("Choose two available"));
    assert!(refused(change(&|profile| profile.channels[AudioBus::Game].enabled = false)).contains("Enable at least one"));
    let missing = refused(change(&|profile| profile.channels[AudioBus::Game].capture_endpoint_id = text("missing")));
    assert_eq!(missing, "Game: choose an available capture input.");
    let excluded = refused(change(&|profile| profile.channels[AudioBus::Game].excluded_output_ids = vec!["speaker-b".into()]));
    assert_eq!(excluded, "Game: a selected mix output is excluded in device preferences.");
    for endpoint in world.state().endpoints.iter_mut().filter(|endpoint| ["speaker-b", "capture-game"].contains(&endpoint.id.as_str())) {
        endpoint.transport_id = text("same-cable");
    }
    assert!(refused(streaming()).contains("Feedback route rejected"));
    assert!(world.state().events.is_empty());
    world.state().endpoints.iter_mut().for_each(|endpoint| endpoint.transport_id = None);
    world.state().refuse_to_open.insert("speaker-b".into(), Error::device("Fixture cannot open endpoint."));
    assert_eq!(refused(streaming()), "Fixture cannot open endpoint.");
    assert!(!world.anything_open());
}

#[test]
fn stream_levels_keep_the_two_mixes_apart() {
    let mut profile = game_and_chat();
    (profile.master_gain_db, profile.chat_mix) = (-6.0, -1.0);
    profile.stream_mix.sends[AudioBus::Chat] =
        StreamSend { personal_gain_db: -2.0, stream_gain_db: 3.0, ..StreamSend::default_for(AudioBus::Chat) };
    let [personal, stream] = super::super::stream::levels(&profile, AudioBus::Chat);
    assert!(personal.mute && !stream.mute && stream.gain_db == 3.0, "the balance only touches the personal mix");
    let [personal, _] = super::super::stream::levels(&profile, AudioBus::Game);
    assert_eq!((personal.mute, personal.gain_db), (false, -6.0));
    let [personal, stream] = super::super::stream::levels(&profile, AudioBus::Microphone);
    assert!(personal.mute && !stream.mute && personal.gain_db == 0.0, "people don't hear their own voice unless they ask");
}

#[test]
fn the_saved_profile_is_loaded_and_a_broken_one_is_kept() {
    let folder = std::env::temp_dir().join(format!("soltex-engine-mixer-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("profile.json");
    save_profile(&path, &game()).unwrap();
    let world = World::new();
    let mut mixer = Mixer::new(world.devices(), Some(path.clone()), Arc::new(|| ()));
    let snapshot = mixer.read();
    assert!(snapshot.profile == game() && !snapshot.running && snapshot.last_error.is_none() && world.state().events.is_empty());
    let louder = with(&game(), AudioBus::Game, |channel| channel.gain_db = -3.0);
    mixer.apply(louder.clone()).unwrap();
    assert_eq!(load_profile(&path).unwrap(), Some(louder));
    drop(mixer);

    std::fs::write(&path, "{\"Version\":999}").unwrap();
    let mut mixer = Mixer::new(world.devices(), Some(path.clone()), Arc::new(|| ()));
    let error = "Saved profile was not loaded: Unsupported audio profile version.";
    assert_eq!(mixer.read().last_error.as_deref(), Some(error));
    assert_eq!(mixer.start().unwrap().last_error.as_deref(), Some(error), "starting doesn't make it load");
    assert!(std::fs::read_to_string(&path).unwrap().contains("999"), "the broken file stays until it is replaced on purpose");
    assert!(mixer.apply(game()).unwrap().last_error.is_none());
    drop(mixer);

    // A folder in the file's place makes every save fail.
    let blocked = folder.join("folder");
    std::fs::create_dir_all(&blocked).unwrap();
    let mut mixer = Mixer::new(world.devices(), Some(blocked), Arc::new(|| ()));
    assert_eq!(mixer.apply(game()).unwrap_err().kind(), ErrorKind::File);
    assert!(!mixer.read().profile.channels[AudioBus::Game].enabled, "what wasn't saved isn't used");
    drop(mixer);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn device_changes_are_only_watched_while_somebody_needs_them() {
    let world = World::new();
    let mut mixer = mixer(&world);
    world.clock.set(20.0);
    mixer.poll();
    assert!(mixer.is_observing() && world.state().observing.is_empty());
    world.clock.set(32.0);
    mixer.poll();
    assert!(!mixer.is_observing() && world.state().observing == [false]);
    world.state().endpoints.push(endpoint("late", "Plugged in while paused", true));
    mixer.resume().unwrap();
    assert!(mixer.read().endpoints.iter().any(|endpoint| endpoint.id == "late"));
    assert_eq!(world.state().observing, [false, true]);
    mixer.apply(game()).unwrap();
    mixer.start().unwrap();
    world.clock.set(500.0);
    mixer.poll();
    assert!(mixer.is_observing() && world.state().observing.len() == 2, "running audio needs to know about devices");
}
