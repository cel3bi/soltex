use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::backend::{FoundDevice, Level};
use crate::devices::{Defaults, DeviceState, Role};
use crate::names::{DeviceKind, Hardware};
use crate::service::tests as windows;
use crate::sonar::pretend as engine;
use crate::worker::lock;

const SONAR_OUT: &str = "SteelSeries Sonar - Gaming (SteelSeries Sonar Virtual Audio Device)";
const SONAR_IN: &str = "SteelSeries Sonar - Microphone (SteelSeries Sonar Virtual Audio Device)";

/// Real devices as [`engine::Engine`] knows them, among everything else a PC has.
fn devices(output: &str, input: &str) -> Devices {
    let list = [
        ("{phones}", "Headphones (Studio 5)", Direction::Output, DeviceState::Active),
        ("{speakers}", "Speakers (USB Speaker)", Direction::Output, DeviceState::Active),
        ("{monitor}", "WIDE 27 (NVIDIA High Definition Audio)", Direction::Output, DeviceState::Active),
        ("{game}", SONAR_OUT, Direction::Output, DeviceState::Active),
        ("{cable}", "CABLE Input (VB-Audio Virtual Cable)", Direction::Output, DeviceState::Active),
        ("{side}", "Side (Realtek High Definition Audio)", Direction::Output, DeviceState::Unplugged),
        ("{mic}", "Microphone (Desk Mic)", Direction::Input, DeviceState::Active),
        ("{sonarmic}", SONAR_IN, Direction::Input, DeviceState::Active),
        ("{cableout}", "CABLE Output (VB-Audio Virtual Cable)", Direction::Input, DeviceState::Active),
    ];
    let device = |(id, name, direction, state): (&str, &str, Direction, DeviceState)| {
        let mut device = Device::new(id, name, direction, state, Hardware::default());
        device.volume = Some(if id == "{phones}" { 0.62 } else { 0.5 });
        device.muted = Some(id == "{mic}");
        device
    };
    let defaults = |id: &str| Defaults { multimedia: Some(id.to_owned()), ..Defaults::default() };
    Devices {
        reading: Reading::Current,
        list: list.into_iter().map(device).collect(),
        output_defaults: defaults(output),
        input_defaults: defaults(input),
        problems: Vec::new(),
    }
}

fn answering(change: impl FnOnce(&mut engine::Engine)) -> Sonar {
    let mut engine = engine::Engine::default();
    change(&mut engine);
    Sonar { state: SonarState::Connected, now: Some(engine.snapshot().unwrap()), ..Sonar::default() }
}

fn stopped() -> Sonar {
    Sonar { state: SonarState::NotRunning, ..Sonar::default() }
}

#[test]
fn only_connected_devices_a_person_would_recognise_are_listed() {
    let sound = Sound::of(&devices("{speakers}", "{mic}"), &stopped());
    let shown = |side: &Side| side.choices.iter().map(|choice| (choice.name.clone(), choice.kind)).collect::<Vec<_>>();
    assert_eq!(
        shown(&sound.output),
        [
            ("Studio 5".to_owned(), DeviceKind::Headphones),
            ("USB Speaker".to_owned(), DeviceKind::Speakers),
            ("WIDE 27".to_owned(), DeviceKind::Monitor),
        ]
    );
    assert_eq!(shown(&sound.input), [("Desk Mic".to_owned(), DeviceKind::Microphone)]);
    assert_eq!((sound.output.route, sound.output.chosen().unwrap().id.as_str()), (Route::Direct, "{speakers}"));
    assert_eq!((sound.output.note.as_deref(), sound.output.volume, sound.output.muted), (None, Some(0.5), false));
    assert!(sound.input.muted);
}

#[test]
fn through_sonar_the_lists_show_what_sonar_uses() {
    let sound = Sound::of(&devices("{game}", "{sonarmic}"), &answering(|_| {}));
    assert_eq!((sound.output.route, sound.output.chosen.as_deref()), (Route::ThroughSonar, Some("{phones}")));
    assert_eq!(sound.output.volume, Some(0.62), "the volume is the one of the device that is heard");
    assert_eq!(
        sound.output.note.as_deref(),
        Some("Through SteelSeries Sonar: Windows plays through Sonar, and Sonar uses the device above.")
    );
    assert_eq!(sound.input.chosen.as_deref(), Some("{mic}"));
    assert_eq!(sound.input.note.as_deref(), Some("Through SteelSeries Sonar: Windows hears Sonar, and Sonar uses the device above."));

    let split = Sound::of(&devices("{game}", "{mic}"), &answering(|engine| engine.play_on(Some("chat"), "{speakers}")));
    assert!(split.output.note.unwrap().contains("different devices"));
    assert_eq!((split.input.route, split.input.note), (Route::Direct, None), "each list goes its own way");
    let away = Sound::of(&devices("{game}", "{mic}"), &answering(|engine| engine.play_on(None, "{gone}")));
    assert_eq!(away.output.chosen, None);
    assert!(away.output.note.unwrap().ends_with("isn't connected. Pick one for it."));
}

#[test]
fn a_virtual_default_nobody_answers_for_is_not_a_choice() {
    let sound = Sound::of(&devices("{game}", "{cableout}"), &stopped());
    assert_eq!((sound.output.route, &sound.output.chosen, sound.output.volume), (Route::Unknown, &None, None));
    assert_eq!(
        sound.output.note.as_deref(),
        Some("Windows plays through SteelSeries Sonar - Gaming. Pick a device to play on it directly.")
    );
    assert_eq!(sound.input.note.as_deref(), Some("Windows hears CABLE Output. Pick a microphone to use it directly."));
    let asking = Sound::of(&devices("{game}", "{mic}"), &Sonar::default());
    assert_eq!((asking.output.route, asking.output.note), (Route::AskingSonar, None), "no wrong hint before Sonar had a chance");
    let nothing = Sound::of(&Devices::default(), &Sonar::default());
    assert!(nothing.output.choices.is_empty() && nothing.output.chosen.is_none() && nothing.output.note.is_none());
}

struct Bench {
    audio: Option<Audio>,
    pc: windows::SharedPc,
    engine: Arc<Mutex<engine::Engine>>,
    folder: std::path::PathBuf,
}

impl Bench {
    /// The made-up PC with Sonar's devices added and chosen in Windows.
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let folder = std::env::temp_dir().join(format!("soltex-sound-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let pc = windows::pc();
        {
            let mut pc = lock(&pc);
            pc.devices.clear();
            for device in devices("", "").list {
                pc.levels.insert(device.id.clone(), Level { volume: 0.5, muted: false });
                let found = FoundDevice { id: device.id, name: device.full_name, state: device.state, ..FoundDevice::default() };
                pc.devices.push((device.direction, found));
            }
            for role in Role::ALL {
                pc.defaults.insert((Direction::Output, role), "{game}".to_owned());
                pc.defaults.insert((Direction::Input, role), "{sonarmic}".to_owned());
            }
        }
        let engine = Arc::new(Mutex::new(engine::Engine::default()));
        let service = windows::service(&pc, &folder.join("AppRouting"), Arc::new(|| {}));
        let sonar = SonarService::with_backend(Box::new(engine::Pc(engine.clone())), &folder.join("Channels"), Arc::new(|| {}));
        Self { audio: Some(Audio::from_parts(service, sonar)), pc, engine, folder }
    }

    fn audio(&self) -> &Audio {
        self.audio.as_ref().unwrap()
    }

    fn until(&self, route: Route) -> Sound {
        let start = Instant::now();
        loop {
            let sound = self.audio().sound();
            if sound.output.route == route {
                return sound;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "still {:?}", sound.output.route);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn default_output(&self) -> String {
        lock(&self.pc).defaults[&(Direction::Output, Role::Multimedia)].clone()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.audio = None;
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn choosing_through_sonar_moves_sonar_and_leaves_windows_alone() {
    let bench = Bench::new();
    bench.until(Route::ThroughSonar);
    let chosen = bench.audio().choose(Direction::Output, "{speakers}").wait().unwrap();
    assert!(chosen.through_sonar);
    assert_eq!(chosen.message(), "Sound now plays on USB Speaker.");
    assert_eq!(bench.audio().sound().output.chosen.as_deref(), Some("{speakers}"));
    assert_eq!(lock(&bench.engine).output(2), "{speakers}");
    assert_eq!(bench.default_output(), "{game}");
    let microphone = bench.audio().choose(Direction::Input, "{mic}").wait().unwrap();
    assert_eq!(microphone.message(), "Apps now hear Desk Mic.");
    let failure = |bench: &Bench| bench.audio().choose(Direction::Output, "{phones}").wait().unwrap_err().message().to_owned();
    lock(&bench.engine).ignores = true;
    assert_eq!(failure(&bench), "Sonar did not switch to that device. Check SteelSeries GG.");
    for wrong in ["{side}", "{cable}", "{game}", "{mic}", ""] {
        let error = bench.audio().choose(Direction::Output, wrong).wait().unwrap_err();
        assert_eq!(error.message(), "That device isn't connected right now.");
    }
}

#[test]
fn when_sonar_is_gone_one_more_click_plays_directly() {
    let bench = Bench::new();
    // Nobody looked yet, so it isn't known that Sonar is gone.
    lock(&bench.engine).running = false;
    let error = bench.audio().choose(Direction::Output, "{phones}").wait().unwrap_err();
    assert!(error.message().starts_with("SteelSeries Sonar isn't answering right now."));
    bench.until(Route::Unknown);
    assert!(!bench.audio().choose(Direction::Output, "{phones}").wait().unwrap().through_sonar);
    let sound = bench.audio().sound();
    assert_eq!((sound.output.route, sound.output.chosen.as_deref()), (Route::Direct, Some("{phones}")));
    assert!(Role::ALL.iter().all(|role| lock(&bench.pc).defaults[&(Direction::Output, *role)] == "{phones}"));
}

#[test]
fn sonar_is_left_alone_while_windows_does_not_use_it() {
    let bench = Bench::new();
    for role in Role::ALL {
        lock(&bench.pc).defaults.insert((Direction::Output, role), "{phones}".to_owned());
        lock(&bench.pc).defaults.insert((Direction::Input, role), "{mic}".to_owned());
    }
    // Looking at the page is what asks Sonar, so first wait until the old defaults, which were Sonar's, are forgotten.
    let windows = bench.audio().windows();
    windows.refresh();
    let start = Instant::now();
    let chosen = |direction| windows.devices().default_device(direction).map(|device| device.id.clone());
    while chosen(Direction::Output).as_deref() != Some("{phones}") || chosen(Direction::Input).as_deref() != Some("{mic}") {
        assert!(start.elapsed() < Duration::from_secs(5), "the new defaults were never read");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(bench.audio().sound().output.route, Route::Direct);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(bench.audio().sonar().snapshot().state, SonarState::Connecting, "never asked");
}
