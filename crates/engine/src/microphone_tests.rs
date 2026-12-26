use super::*;
use crate::dsp::Processor;
use crate::host::{ChannelStatus, PathStatus, StreamMixStatus};

const RECEIVING: Option<&str> = Some("CABLE Output (VB-Audio Virtual Cable)");

fn endpoints() -> Vec<Endpoint> {
    let endpoint = |id: &str, name: &str, is_capture, cable: Option<&str>| Endpoint {
        id: id.into(),
        name: name.into(),
        is_capture,
        is_active: true,
        transport_id: cable.map(str::to_owned),
    };
    vec![
        endpoint("interface", "Analog 1 + 2 (USB Audio Interface)", true, None),
        endpoint("webcam", "Microphone (USB2.0 Device)", true, None),
        endpoint("cable-in", "CABLE Input (VB-Audio Virtual Cable)", false, Some("cable")),
        endpoint("cable-out", "CABLE Output (VB-Audio Virtual Cable)", true, Some("cable")),
        endpoint("speakers", "Speakers (USB Audio Interface)", false, None),
    ]
}

fn setup(sound: Sound) -> Setup {
    Setup { microphone: Some("interface".into()), input: None, destination: Some("cable-in".into()), sound }
}

fn saved(dsp: DspSettings) -> ChannelProfile {
    ChannelProfile {
        bus: AudioBus::Microphone,
        enabled: true,
        capture_endpoint_id: Some("webcam".into()),
        render_endpoint_id: Some("cable-in".into()),
        dsp,
        ..ChannelProfile::default()
    }
}

#[test]
fn sounds_are_recognised_and_keep_what_is_not_theirs() {
    let mine = DspSettings { gain_db: 4.5, input_channel: Some(0), mute: true, ..DspSettings::default() };
    for sound in SOUNDS {
        let applied = sound.apply(&mine);
        assert!(applied.gain_db == 4.5 && applied.input_channel == Some(0) && applied.mute);
        assert_eq!(Sound::of(&applied), sound);
        assert!(Processor::new(48000, 2, &applied).is_ok());
        assert_eq!(applied.limiter.enabled, sound != Sound::Clean, "make-up gain needs a limiter, a clean sound doesn't");
        assert!(!sound.title().is_empty() && !sound.description().is_empty());
    }
    assert_eq!(Sound::of(&DspSettings::default()), Sound::Custom, "an unprocessed channel has headroom, so it is not Clean");
    assert_eq!(Sound::Custom.apply(&mine), mine);
    let clean = Sound::Clean.apply(&mine);
    assert!(clean.headroom_db == 0.0 && *clean.bands == flat_bands() && !clean.compressor.enabled && !clean.gate.enabled);
}

#[test]
fn noisy_room_uses_the_network_alone_and_older_ones_still_count() {
    let noisy = Sound::NoisyRoom.apply(&DspSettings::default());
    assert!(noisy.neural_noise_removal.enabled && noisy.neural_noise_removal.maximum_reduction_db == 100.0);
    assert!(!noisy.noise_suppression.enabled && !noisy.noise_attenuation.enabled);
    let lighter = NeuralSettings { enabled: true, maximum_reduction_db: 24.0 };
    assert_eq!(Sound::of(&DspSettings { neural_noise_removal: lighter, ..noisy }), Sound::Custom);
    let old = older_noisy_room(&DspSettings { gain_db: 2.0, ..DspSettings::default() });
    assert!(old.noise_suppression.enabled && old.noise_attenuation.enabled && !old.neural_noise_removal.enabled);
    assert_eq!(Sound::of(&old), Sound::NoisyRoom);
    let kept = setup(Sound::NoisyRoom).build(&saved(old), &endpoints()).unwrap();
    assert!(same_sound(&kept.dsp, &old));
}

#[test]
fn setup_builds_the_channel_and_rewrites_only_a_newly_chosen_sound() {
    let blank = ChannelProfile { bus: AudioBus::Microphone, ..ChannelProfile::default() };
    let built = Setup { input: Some(1), ..setup(Sound::Broadcast) }.build(&blank, &endpoints()).unwrap();
    assert!(built.enabled && built.manual_pin && built.dsp.input_channel == Some(1) && built.dsp.gate.enabled);
    assert_eq!((built.capture_endpoint_id.as_deref(), built.render_endpoint_id.as_deref()), (Some("interface"), Some("cable-in")));
    assert_eq!(Sound::of(&built.dsp), Sound::Broadcast);

    // Natural from before there was a limiter.
    let natural = DspSettings { limiter: LimiterSettings::default(), ..Sound::Natural.apply(&DspSettings::default()) };
    assert_eq!(Sound::of(&natural), Sound::Natural);
    let kept = setup(Sound::Natural).build(&saved(natural), &endpoints()).unwrap();
    assert_eq!((kept.capture_endpoint_id.as_deref(), kept.dsp), (Some("interface"), natural));
    let changed = setup(Sound::Broadcast).build(&saved(natural), &endpoints()).unwrap();
    assert!(changed.dsp.limiter.enabled && Sound::of(&changed.dsp) == Sound::Broadcast);
    let own = DspSettings { compressor: CompressorSettings { enabled: true, ratio: 7.0, ..Default::default() }, ..DspSettings::default() };
    assert_eq!(setup(Sound::Custom).build(&saved(own), &endpoints()).unwrap().dsp, own);
}

#[test]
fn setup_says_what_is_missing() {
    let refused = |setup: Setup| setup.build(&saved(DspSettings::default()), &endpoints()).unwrap_err().message().to_owned();
    assert_eq!(refused(Setup { microphone: None, ..setup(Sound::Natural) }), "Choose your microphone.");
    assert_eq!(refused(Setup { destination: Some(String::new()), ..setup(Sound::Natural) }), "Choose where to send your voice.");
    assert_eq!(refused(Setup { input: Some(8), ..setup(Sound::Natural) }), "Choose input 1 or input 2, or all inputs.");
    let itself = refused(Setup { microphone: Some("cable-out".into()), ..setup(Sound::Natural) });
    assert!(itself.contains("feed your voice back"));
}

#[test]
fn processing_is_named_for_what_it_does() {
    let steps = |sound: Sound| processing(&saved(sound.apply(&DspSettings::default())));
    assert_eq!(steps(Sound::Natural), ["Low cut at 80 Hz", "Compressor", "Safety limiter at −1 dB"]);
    assert_eq!(steps(Sound::NoisyRoom), ["AI noise removal", "Low cut at 80 Hz", "Compressor", "Safety limiter at −1 dB"]);
    assert_eq!(steps(Sound::Broadcast), ["Noise gate", "Low cut at 80 Hz", "Equalizer", "Compressor", "Safety limiter at −1 dB"]);
    let louder = ChannelProfile { gain_db: 1.5, ..saved(Sound::Clean.apply(&DspSettings::default())) };
    assert_eq!(processing(&louder), ["Gain +1.5 dB", "Clipping guard at −0.2 dB"]);
}

#[test]
fn the_path_is_told_from_what_the_engine_reports() {
    let mut snapshot = HostSnapshot { endpoints: endpoints(), ..HostSnapshot::default() };
    let unset = describe(&snapshot, None);
    assert_eq!((unset.state, unset.source_id, unset.source_name.as_str()), (PathState::NotSetUp, None, "No microphone chosen"));

    let channel = &mut snapshot.profile.channels[AudioBus::Microphone];
    *channel = saved(DspSettings { input_channel: Some(1), ..DspSettings::default() });
    channel.capture_endpoint_id = Some("interface".into());
    assert_eq!(destination(&snapshot).unwrap().id, "cable-in");
    let stopped = describe(&snapshot, RECEIVING);
    assert_eq!((stopped.state, stopped.source_detail.as_str()), (PathState::Stopped, "Input 2 only, sent to both sides"));
    assert!(stopped.source_id.as_deref() == Some("interface") && stopped.input == Some(1) && stopped.explanation.contains("Start audio"));

    snapshot.start_requested = true;
    assert_eq!(describe(&snapshot, RECEIVING).state, PathState::Starting);
    let path = PathStatus { running: true, output_peak: 0.2, ..PathStatus::default() };
    snapshot.channels = vec![ChannelStatus {
        bus: AudioBus::Microphone,
        state: ChannelState::Running,
        active_capture_id: Some("interface".into()),
        active_render_id: Some("cable-in".into()),
        reason: "Selected destination.".into(),
        peak: Some(0.25),
        path: Some(path),
    }];
    let running = describe(&snapshot, RECEIVING);
    assert_eq!((running.state, running.input_peak, running.output_peak), (PathState::Running, Some(0.25), Some(0.2)));
    assert!(running.explanation.ends_with("Apps hear you on “CABLE Output (VB-Audio Virtual Cable)”."));
    snapshot.profile.channels[AudioBus::Microphone].mute = true;
    assert_eq!(describe(&snapshot, RECEIVING).state, PathState::Muted);
    snapshot.channels[0].state = ChannelState::Failed;
    snapshot.channels[0].path.as_mut().unwrap().failure = Some("Device invalidated".into());
    let failed = describe(&snapshot, RECEIVING);
    assert_eq!((failed.state, failed.explanation.as_str()), (PathState::Problem, "Device invalidated"));
    snapshot.stream_mix = Some(StreamMixStatus { running: true, ..StreamMixStatus::default() });
    assert_eq!(describe(&snapshot, RECEIVING).state_text, "Stream mix is on");

    snapshot.endpoints[0].is_active = false;
    let unplugged = describe(&snapshot, RECEIVING);
    assert_eq!((unplugged.state, unplugged.source_name.as_str()), (PathState::Problem, "Microphone not connected"));
    assert_eq!(unplugged.source_id, None);

    snapshot.channels.clear();
    snapshot.profile.channels[AudioBus::Microphone].render_endpoint_id = Some("speakers".into());
    assert!(describe(&snapshot, None).receiving_detail.contains("speaker or headset"));
}
