use super::super::models::{ChannelStatus, PathStatus, StreamMixStatus, StreamSourceStatus};
use super::*;

fn view() -> AudioView {
    let endpoint = |id: &str, name: &str, is_capture, is_active| Endpoint {
        id: id.into(),
        name: name.into(),
        is_capture,
        is_active,
        transport_id: name.starts_with("CABLE").then(|| "cable".to_owned()),
    };
    let endpoints = vec![
        endpoint("mic", "Analog 1 + 2 (USB Audio Interface)", true, true),
        endpoint("cable-out", "CABLE Output (VB-Audio Virtual Cable)", true, true),
        endpoint("one", "Speakers (USB Audio)", false, true),
        endpoint("two", "Speakers (USB Audio)", false, true),
        endpoint("three", "Headphones (Interface)", false, true),
        endpoint("four", "Headphones (Headset)", false, true),
        endpoint("gone", "Monitor (HDMI)", false, false),
        endpoint("cable-in", "CABLE Input (VB-Audio Virtual Cable)", false, true),
        endpoint("sonar", "SteelSeries Sonar - Gaming", false, true),
    ];
    AudioView {
        connection: Connection::Connected,
        host: Some(HostSnapshot { endpoints, ..HostSnapshot::default() }),
        profile: AudioProfile::default(),
        is_switching: false,
        notice: None,
    }
}

fn host(view: &mut AudioView) -> &mut HostSnapshot {
    view.host.as_mut().unwrap()
}

fn mixing(bus: AudioBus) -> Option<StreamMixStatus> {
    let sources = vec![StreamSourceStatus { bus, ..StreamSourceStatus::default() }];
    Some(StreamMixStatus { running: true, sources, ..StreamMixStatus::default() })
}

#[test]
fn the_badge_and_the_status_agree() {
    let mut view = view();
    let mut shows = |change: &dyn Fn(&mut AudioView)| {
        change(&mut view);
        (view.badge().text(), view.status())
    };
    assert_eq!(shows(&|_| ()), ("Stopped", "Audio is stopped. Choose Start audio when you're ready.".into()));
    let waiting = "Waiting for your devices; no channel is running yet.";
    assert_eq!(shows(&|view| host(view).start_requested = true), ("Starting", waiting.into()));
    assert_eq!(shows(&|view| host(view).running = true), ("Running", "Audio is running.".into()));
    assert_eq!(shows(&|view| host(view).last_error = Some("Broken.".into())), ("Running", "Broken.".into()));
    host(&mut view).last_error = None;
    let mut shows = |change: &dyn Fn(&mut AudioView)| {
        change(&mut view);
        (view.badge().text(), view.status())
    };
    assert_eq!(shows(&|view| host(view).stream_mix = mixing(AudioBus::Game)), ("Stream mix on", "Stream mix is on.".into()));
    let fail = |view: &mut AudioView| {
        let host = host(view);
        (host.running, host.start_requested) = (false, false);
        let mix = host.stream_mix.as_mut().unwrap();
        (mix.running, mix.failure) = (false, Some("Unplugged.".into()));
    };
    assert_eq!(shows(&fail), ("Stopped", "Stream mix failed: Unplugged.".into()));
    assert_eq!(shows(&|view| view.connection = Connection::Lost).0, "Not connected");
    let first = |view: &mut AudioView| (view.connection, view.host) = (Connection::Waiting, None);
    assert_eq!(shows(&first), ("Connecting…", "Audio isn't connected yet.".into()));
    let missing = |view: &mut AudioView| view.connection = Connection::Lost;
    assert_eq!(shows(&missing), ("Not connected", "Audio isn't connected yet.".into()));
    let problem = |view: &mut AudioView| view.notice = Some(Notice { text: "Missing.".into(), is_problem: true });
    assert_eq!(shows(&problem), ("Not connected", "Missing.".into()));
}

#[test]
fn a_channel_never_shows_a_state_or_level_nobody_knows() {
    let mut view = view();
    assert_eq!((view.channel(AudioBus::Game).state, view.channel(AudioBus::Game).peak), ("Unavailable", None));
    host(&mut view).channels = vec![ChannelStatus {
        bus: AudioBus::Game,
        state: ChannelState::Running,
        active_render_id: Some("three".into()),
        reason: "Selected destination.".into(),
        path: Some(PathStatus { output_peak: 0.5, ..PathStatus::default() }),
        ..ChannelStatus::default()
    }];
    let row = view.channel(AudioBus::Game);
    assert_eq!((row.state, row.reason.as_str(), row.peak), ("Running", "Selected destination.", Some(0.5)));
    assert_eq!(row.destination, "Active: Headphones (Interface)");
    host(&mut view).stream_mix = mixing(AudioBus::Game);
    let row = view.channel(AudioBus::Game);
    assert_eq!((row.state, row.destination.as_str()), ("Mixing", "Personal + stream outputs"));
    assert_eq!(view.channel(AudioBus::Media).state, "Unavailable");
    view.connection = Connection::Lost;
    let row = view.channel(AudioBus::Game);
    assert_eq!((row.state, row.peak), ("Not connected", None));
    assert!(row.reason.contains("state is unknown"));
}

#[test]
fn devices_are_listed_by_names_a_person_can_tell_apart() {
    let mut view = view();
    let list = |choices: Vec<DeviceChoice>| choices.into_iter().map(|choice| (choice.label, choice.short)).collect::<Vec<_>>();
    let pair = |label: &str, short: &str| (label.to_owned(), short.to_owned());
    let outputs = list(view.destinations(AudioBus::Game));
    assert_eq!(
        outputs,
        [
            pair("Speakers (USB Audio)", "Speakers"),
            pair("Speakers (USB Audio) (2)", "Speakers (2)"),
            // Both would be "Headphones".
            pair("Headphones (Interface)", "Headphones (Interface)"),
            pair("Headphones (Headset)", "Headphones (Headset)"),
            pair("CABLE Input (VB-Audio Virtual Cable) (virtual cable)", "CABLE Input"),
        ]
    );
    assert!(view.outputs().iter().all(|choice| choice.is_connected && choice.id != "gone"));
    view.profile.channels[AudioBus::Game].render_endpoint_id = Some("gone".into());
    let monitor = view.destinations(AudioBus::Game).into_iter().find(|choice| choice.id == "gone").unwrap();
    assert_eq!((monitor.label.as_str(), monitor.is_connected), ("Monitor (HDMI) (not connected)", false));
    view.profile.channels[AudioBus::Game].capture_endpoint_id = Some("never-seen".into());
    let sources = view.sources(AudioBus::Game);
    assert_eq!(sources.len(), 3);
    assert_eq!((sources[2].id.as_str(), sources[2].label.as_str()), ("never-seen", "Saved device (not connected)"));
}

#[test]
fn one_output_is_shared_or_it_is_not() {
    let mut view = view();
    assert_eq!(view.shared_output(), None);
    for (bus, output, enabled) in [(AudioBus::Game, "one", true), (AudioBus::Media, "one", true), (AudioBus::Aux, "two", false)] {
        (view.profile.channels[bus].enabled, view.profile.channels[bus].render_endpoint_id) = (enabled, Some(output.into()));
    }
    (view.profile.channels[AudioBus::Microphone].enabled, view.profile.channels[AudioBus::Microphone].render_endpoint_id) =
        (true, Some("cable-in".into()));
    assert_eq!(view.shared_output(), Some("one"), "channels that are off and the microphone don't count");
    view.profile.channels[AudioBus::Aux].enabled = true;
    assert_eq!(view.shared_output(), None);
}

#[test]
fn the_balance_says_what_it_needs() {
    let mut view = view();
    assert!(view.balance_problem().is_some(), "no outputs chosen yet");
    for bus in [AudioBus::Game, AudioBus::Chat] {
        view.profile.channels[bus].render_endpoint_id = Some("one".into());
    }
    assert!(view.balance_problem().is_some(), "a channel that is off has nothing to balance");
    for bus in [AudioBus::Game, AudioBus::Chat] {
        view.profile.channels[bus].enabled = true;
    }
    assert_eq!(view.balance_problem(), None);
    host(&mut view).start_requested = true;
    assert!(view.balance_problem().is_some(), "chosen the same, but not playing there");
    let playing = |bus, output: &str| ChannelStatus { bus, active_render_id: Some(output.into()), ..ChannelStatus::default() };
    host(&mut view).channels = vec![playing(AudioBus::Game, "one"), playing(AudioBus::Chat, "two")];
    assert!(view.balance_problem().is_some());
    host(&mut view).stream_mix = mixing(AudioBus::Game);
    assert_eq!(view.balance_problem(), None, "a stream mix has one personal output for all");
    host(&mut view).stream_mix = None;
    host(&mut view).channels = vec![playing(AudioBus::Game, "two"), playing(AudioBus::Chat, "two")];
    assert_eq!(view.balance_problem(), None);
}

#[test]
fn the_microphone_strip_is_short_and_honest() {
    let mut view = view();
    let empty = view.microphone(None);
    assert_eq!((empty.state, empty.source.as_str(), empty.receiving.as_str()), (Some(PathState::NotSetUp), "Not chosen", "Not set up"));
    let channel = &mut host(&mut view).profile.channels[AudioBus::Microphone];
    channel.enabled = true;
    channel.capture_endpoint_id = Some("mic".into());
    channel.render_endpoint_id = Some("cable-in".into());
    let receiving = Some("CABLE Output (VB-Audio Virtual Cable)");
    let strip = view.microphone(receiving);
    assert_eq!((strip.state_text, strip.source.as_str(), strip.receiving.as_str()), ("Stopped", "Analog 1 + 2", "CABLE Output"));
    assert_eq!(strip.source_detail, "Analog 1 + 2 (USB Audio Interface) · All inputs of this device");
    assert_eq!(strip.receiving_detail, "CABLE Output (VB-Audio Virtual Cable)");
    host(&mut view).endpoints.retain(|endpoint| endpoint.id != "mic");
    assert_eq!(view.microphone(receiving).source, "Not connected");
    view.connection = Connection::Lost;
    let lost = view.microphone(receiving);
    assert_eq!((lost.state, lost.state_text), (None, "Not connected"));
    assert_eq!(lost.explanation, view.status());
}
