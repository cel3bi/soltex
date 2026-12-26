use super::*;
use crate::devices::fake::World;
use crate::error::ErrorKind;
use crate::testing::{RATE, channel, db, largest_step, memory_use, rms, sharpest_bend, spread, tone, unity};
use std::sync::atomic::AtomicUsize;

const PACKET: usize = 480;

fn source(capture: &str, dsp: DspSettings, levels: &[Level]) -> SourceSpec {
    SourceSpec { capture: capture.to_owned(), dsp, levels: levels.to_vec() }
}

fn output(render: &str, ceiling: f64) -> OutputSpec {
    OutputSpec { render: render.to_owned(), ceiling }
}

fn gain(gain_db: f64) -> Level {
    Level { gain_db, mute: false }
}

const MUTED: Level = Level { gain_db: 0.0, mute: true };

fn open(world: &World, sources: &[SourceSpec], outputs: &[OutputSpec]) -> Graph {
    Graph::open(&*world.devices(), sources, outputs, Arc::new(|| ())).unwrap()
}

/// A tone's level in dB against the same tone at `amplitude`. Adjusting to the other device's clock bends its frequency by
/// some millionths, so it is not looked for at one exact frequency.
fn loudness(samples: &[f32], amplitude: f64) -> f64 {
    db(rms(samples) * std::f64::consts::SQRT_2 / amplitude)
}

/// Runs the devices on a virtual clock, in 10 ms steps.
struct Rig {
    world: World,
    step: usize,
}

impl Rig {
    fn new(world: World) -> Self {
        Self { world, step: 0 }
    }

    /// Records these signals (one channel each, played on every channel) and returns what each output played.
    fn run(&mut self, steps: usize, inputs: &[(&str, &[f32])], outputs: &[&str]) -> Vec<Vec<f32>> {
        let mut played = vec![Vec::new(); outputs.len()];
        for _ in 0..steps {
            self.step += 1;
            self.world.clock.set(1.0 + self.step as f64 * 0.01);
            for (id, signal) in inputs {
                let from = (self.step - 1) * PACKET % signal.len();
                self.world.record(id, &mut spread(&signal[from..from + PACKET], self.world.format(id).channels));
            }
            for (id, played) in outputs.iter().zip(&mut played) {
                let frames = self.world.format(id).rate as usize / 100;
                played.extend(self.world.play(id, frames));
            }
        }
        played
    }
}

#[test]
fn each_output_has_its_own_level() {
    let world = World::new();
    let mut graph =
        open(&world, &[source("capture-game", unity(), &[gain(-6.0), MUTED])], &[output("speaker-a", 0.98), output("speaker-b", 0.98)]);
    graph.start().unwrap();
    let signal = tone(1000.0, 0.2, RATE as usize, RATE);
    let mut rig = Rig::new(world);
    let level = |played: &[f32]| loudness(&channel(&played[played.len() - 48000..], 2, 1), 0.2);
    let played = rig.run(200, &[("capture-game", &signal)], &["speaker-a", "speaker-b"]);
    assert!((level(&played[0]) + 6.0).abs() < 0.01, "{}", level(&played[0]));
    assert!(played[1].iter().all(|sample| *sample == 0.0), "a muted output must stay silent");
    assert_eq!(graph.status().sources[0].frames, 200 * 480, "each packet is processed once, whatever the number of outputs");

    graph.update_source(0, &unity(), &[MUTED, gain(-12.0)]).unwrap();
    let played = rig.run(200, &[("capture-game", &signal)], &["speaker-a", "speaker-b"]);
    assert!(rms(&played[0][96000..]) < 1e-9 && (level(&played[1]) + 12.0).abs() < 0.01);
    let click = db(sharpest_bend(&channel(&played[0], 2, 0), 1) / sharpest_bend(&tone(1000.0, 0.1, 4800, RATE), 1));
    assert!(click < 1.0, "muting made a click: {click}");

    // A refused change leaves everything as it was.
    let louder = DspSettings { gain_db: 6.0, ..unity() };
    assert!(graph.update_source(0, &louder, &[Level::FULL, gain(f64::NAN)]).is_err());
    assert!(graph.update_source(0, &louder, &[gain(12.5), Level::FULL]).is_err());
    let played = rig.run(100, &[("capture-game", &signal)], &["speaker-a", "speaker-b"]);
    assert!(played[0].iter().all(|sample| sample.abs() < 1e-9) && (level(&played[1]) + 12.0).abs() < 0.01);
}

#[test]
fn sources_go_only_where_they_are_sent_and_the_sum_never_clips_hard() {
    let world = World::new();
    let both = [output("speaker-a", 0.98), output("speaker-b", 0.98)];
    let sources = [
        source("capture-game", unity(), &[Level::FULL, MUTED]),
        source("capture-mic", unity(), &[MUTED, Level::FULL]),
        source("capture-chat", unity(), &[gain(-80.0), MUTED]),
    ];
    let mut graph = open(&world, &sources, &both);
    graph.start().unwrap();
    let mut rig = Rig::new(world);
    let inputs: [(&str, &[f32]); 3] = [("capture-game", &[0.3; 480]), ("capture-mic", &[-0.2; 480]), ("capture-chat", &[0.0; 480])];
    let played = rig.run(100, &inputs, &["speaker-a", "speaker-b"]);
    assert!(played[0][48000..].iter().all(|sample| (sample - 0.3).abs() < 1e-6), "the microphone leaked into the personal mix");
    assert!(played[1][48000..].iter().all(|sample| (sample + 0.2).abs() < 1e-6), "the game leaked into the stream mix");
    drop(graph);

    let sources = ["capture-game", "capture-chat"].map(|id| source(id, unity(), &[Level::FULL]));
    let mut graph = open(&rig.world, &sources, &[output("speaker-a", 0.9)]);
    graph.start().unwrap();
    let played = rig.run(100, &[("capture-game", &[0.8; 480]), ("capture-chat", &[0.8; 480])], &["speaker-a"]);
    assert!(played[0].iter().all(|sample| *sample <= 0.9) && played[0][48000..].iter().all(|sample| *sample == 0.9));
    let status = graph.status().outputs[0];
    assert!(status.limited >= 48000 && status.peak == 0.9, "{status:?}");

    // The ceiling can move while it plays, and broken samples become silence.
    graph.set_ceiling(0, 0.5).unwrap();
    assert!(graph.set_ceiling(0, 1.5).is_err());
    let played = rig.run(1, &[("capture-game", &[f32::NAN; 480]), ("capture-chat", &[f32::INFINITY; 480])], &["speaker-a"]);
    assert!(played[0].iter().all(|sample| sample.is_finite() && *sample <= 0.5));
    assert_eq!(graph.status().sources[0].peak, 0.0);
}

#[test]
fn an_output_that_hangs_costs_only_its_own_sound() {
    let world = World::new();
    let sources = [source("capture-game", unity(), &[Level::FULL, Level::FULL])];
    let mut graph = open(&world, &sources, &[output("speaker-a", 0.98), output("speaker-b", 0.98)]);
    graph.start().unwrap();
    let signal = tone(500.0, 0.25, RATE as usize, RATE);
    let mut rig = Rig::new(world);
    let played = rig.run(300, &[("capture-game", &signal)], &["speaker-a"]);
    assert!(sharpest_bend(&channel(&played[0][48000..], 2, 0), 1) < 1.05 * sharpest_bend(&signal, 1), "the other output was disturbed");
    let queues = graph.status().sources[0].queues.clone();
    assert!(queues[0].dropped == 0 && queues[0].buffered < 2000, "{queues:?}");
    // 200 ms are kept, the older sound is dropped and counted.
    assert_eq!((queues[1].buffered, queues[1].dropped), (9600, 300 * 480 - 9600));
    let played = rig.run(100, &[("capture-game", &signal)], &["speaker-a", "speaker-b"]);
    assert!((rms(&played[1][96000 / 2..]) / rms(&signal) - 1.0).abs() < 0.01, "the output comes back with sound");
}

#[test]
fn starts_and_stops_without_a_click() {
    let world = World::new();
    let sources = [source("capture-game", unity(), &[Level::FULL, Level::FULL])];
    let mut graph = open(&world, &sources, &[output("speaker-a", 1.0), output("speaker-b", 1.0)]);
    graph.start().unwrap();
    let constant = [0.5; 480];
    let mut rig = Rig::new(world.clone());
    let played = rig.run(50, &[("capture-game", &constant)], &["speaker-a", "speaker-b"]);
    for played in &played {
        assert!(largest_step(&channel(played, 2, 0)) < 0.01, "the start stepped by {}", largest_step(&channel(played, 2, 0)));
    }
    graph.begin_stop();
    let mut stopping = rig.run(6, &[("capture-game", &constant)], &["speaker-a", "speaker-b"]);
    for (played, stopping) in played.iter().zip(&mut stopping) {
        let last = *played.last().unwrap();
        assert_eq!(last, 0.5);
        assert!(largest_step(&[&[last, last][..], stopping].concat().iter().step_by(2).copied().collect::<Vec<_>>()) < 0.01);
        // 5 ms of fade, then nothing.
        assert!(stopping[2 * 236] > 0.0 && stopping[2 * 240..].iter().all(|sample| *sample == 0.0));
    }
    // Only silence is left in the devices, so closing doesn't wait.
    let clock = Instant::now();
    graph.close().unwrap();
    assert!(clock.elapsed() < Duration::from_millis(50) && !world.anything_open());
}

#[test]
fn a_device_that_never_played_closes_at_once_and_one_that_hangs_soon() {
    let world = World::new();
    let sources = [source("capture-game", unity(), &[Level::FULL])];
    let mut graph = open(&world, &sources, &[output("speaker-a", 1.0)]);
    graph.start().unwrap();
    let clock = Instant::now();
    graph.close().unwrap();
    assert!(clock.elapsed() < Duration::from_millis(50));
    let mut graph = open(&world, &sources, &[output("speaker-a", 1.0)]);
    graph.start().unwrap();
    world.play("speaker-a", 480);
    let clock = Instant::now();
    graph.close().unwrap();
    assert!(clock.elapsed() >= FADE_PATIENCE && clock.elapsed() < Duration::from_secs(1));
    world.state().refuse_to_close.insert("speaker-a".into());
    let mut graph = open(&world, &sources, &[output("speaker-a", 1.0)]);
    graph.start().unwrap();
    assert!(graph.close().is_err() && world.open("capture-game") == 0, "the other device is still closed");
}

#[test]
fn channels_are_matched_between_devices() {
    let world = World::new();
    let format = |rate, channels| Format { rate, channels };
    world.state().formats = [("capture-mic", format(48000, 1)), ("speaker-b", format(44100, 1)), ("capture-chat", format(48000, 4))]
        .map(|(id, f)| (id.to_owned(), f))
        .into();
    let mut rig = Rig::new(world.clone());
    // Mono plays on both sides.
    let mut graph = open(&world, &[source("capture-mic", unity(), &[Level::FULL])], &[output("speaker-a", 1.0)]);
    graph.start().unwrap();
    let signal = tone(1000.0, 0.4, RATE as usize, RATE);
    let played = rig.run(150, &[("capture-mic", &signal)], &["speaker-a"]);
    let (left, right) = (channel(&played[0], 2, 0), channel(&played[0], 2, 1));
    assert!(left == right && loudness(&left[24000..], 0.4).abs() < 0.01);
    drop(graph);
    // Stereo becomes the middle of both sides, here on a device with another rate.
    let mut graph = open(&world, &[source("capture-game", unity(), &[Level::FULL])], &[output("speaker-b", 1.0)]);
    graph.start().unwrap();
    let mut played = Vec::new();
    for step in 0..150usize {
        world.clock.set(10.0 + step as f64 * 0.01);
        let packet = &signal[step * 480 % 48000..][..480];
        world.record("capture-game", &mut packet.iter().flat_map(|sample| [*sample, 0.0]).collect::<Vec<_>>());
        played.extend(world.play("speaker-b", 441));
    }
    assert!(loudness(&played[22050..], 0.2).abs() < 0.01);
    drop(graph);
    // An interface with four inputs: the chosen one is heard on both sides.
    let settings = DspSettings { input_channel: Some(2), ..unity() };
    let mut graph = open(&world, &[source("capture-chat", settings, &[Level::FULL])], &[output("speaker-a", 1.0)]);
    graph.start().unwrap();
    let record = |graph: &Graph, start: f64| {
        let mut played = Vec::new();
        for step in 0..100 {
            world.clock.set(start + f64::from(step) * 0.01);
            world.record("capture-chat", &mut [0.1, 0.2, 0.3, 0.4].repeat(480));
            played = world.play("speaker-a", 480);
        }
        assert_eq!(graph.status().sources[0].frames % 480, 0);
        [played[958], played[959]]
    };
    let near = |[left, right]: [f32; 2], wanted: [f32; 2]| (left - wanted[0]).abs() < 1e-6 && (right - wanted[1]).abs() < 1e-6;
    assert!(near(record(&graph, 20.0), [0.3, 0.3]));
    graph.update_source(0, &unity(), &[Level::FULL]).unwrap();
    assert!(near(record(&graph, 30.0), [0.1, 0.2]));
    let missing = DspSettings { input_channel: Some(4), ..unity() };
    assert!(graph.update_source(0, &missing, &[Level::FULL]).is_err() && near(record(&graph, 40.0), [0.1, 0.2]));
}

#[test]
fn a_device_that_does_not_open_releases_the_others() {
    let world = World::new();
    world.state().refuse_to_open.insert("capture-chat".into(), Error::device("In use."));
    let sources = ["capture-game", "capture-chat"].map(|id| source(id, unity(), &[Level::FULL]));
    let failure = Graph::open(&*world.devices(), &sources, &[output("speaker-a", 1.0)], Arc::new(|| ())).err().unwrap();
    assert_eq!((failure.endpoint.as_deref(), failure.error.message()), (Some("capture-chat"), "In use."));
    assert!(!world.anything_open() && !world.state().events.iter().any(|event| event.starts_with("start")));

    let world = World::new();
    world.state().refuse_to_start.insert("capture-chat".into());
    let mut graph = open(&world, &sources, &[output("speaker-a", 1.0)]);
    assert_eq!(graph.start().unwrap_err().endpoint.as_deref(), Some("capture-chat"));
    drop(graph);
    assert!(!world.anything_open());
    let events = world.state().events.clone();
    assert!(events.iter().position(|event| event == "start speaker-a") < events.iter().position(|event| event == "start capture-game"));
}

#[test]
fn says_which_device_was_lost() {
    let world = World::new();
    let told = Arc::new(AtomicUsize::new(0));
    let count = told.clone();
    let sources = [source("capture-game", unity(), &[Level::FULL])];
    let failed = Arc::new(move || _ = count.fetch_add(1, Relaxed));
    let mut graph = Graph::open(&*world.devices(), &sources, &[output("speaker-a", 1.0)], failed).unwrap();
    graph.start().unwrap();
    let mut rig = Rig::new(world.clone());
    rig.run(20, &[("capture-game", &[0.25; 480])], &["speaker-a"]);
    assert!(graph.failure().is_none() && graph.status().sources[0].peak == 0.25);
    world.clock.set(5.0);
    assert_eq!(graph.status().sources[0].peak, 0.0, "without packets there is no level");
    world.lose("capture-game", ErrorKind::DeviceChanged, "Unplugged.");
    world.lose("speaker-a", ErrorKind::Device, "Also gone.");
    let failure = graph.failure().unwrap();
    assert_eq!((failure.endpoint.as_deref(), failure.error.kind()), (Some("capture-game"), ErrorKind::DeviceChanged));
    assert_eq!(told.load(Relaxed), 2);
    let clock = Instant::now();
    graph.close().unwrap();
    assert!(clock.elapsed() < Duration::from_millis(50) && !world.anything_open());
}

#[test]
fn the_devices_threads_never_touch_the_memory_manager() {
    let world = World::new();
    let format = |rate, channels| Format { rate, channels };
    world.state().formats = [("speaker-b", format(44100, 1)), ("capture-chat", format(96000, 6))].map(|(id, f)| (id.to_owned(), f)).into();
    let sources = ["capture-game", "capture-chat"].map(|id| source(id, crate::testing::colourful(), &[Level::FULL, gain(-3.0)]));
    let mut graph = open(&world, &sources, &[output("speaker-a", 0.9), output("speaker-b", 0.9)]);
    graph.start().unwrap();
    // The pretend devices look up a list, so what they use themselves is measured first and taken off.
    let mut packets = (vec![0.6f32; 960], vec![0.6f32; 5760], vec![0.0f32; 960], vec![0.0f32; 441]);
    let mut step = 0;
    let mut run = |steps: usize, record: [&str; 2], play: [&str; 2]| {
        memory_use(|| {
            for _ in 0..steps {
                step += 1;
                world.clock.set(1.0 + f64::from(step) * 0.01);
                world.record(record[0], &mut packets.0);
                world.record(record[1], &mut packets.1);
                world.play_into(play[0], &mut packets.2);
                world.play_into(play[1], &mut packets.3);
            }
        })
    };
    let (captures, renders) = (["capture-game", "capture-chat"], ["speaker-a", "speaker-b"]);
    run(100, captures, renders);
    let own = run(100, ["nothing"; 2], ["nothing"; 2]);
    let settings = DspSettings { gain_db: -4.0, ..crate::testing::colourful() };
    graph.update_source(0, &settings, &[gain(-9.0), Level::FULL]).unwrap();
    assert_eq!(run(100, captures, renders), own);
    graph.begin_stop();
    assert_eq!(run(100, captures, renders), own);
}
