//! Looks at the real audio of the PC the tests run on. Reads only: no default, volume, mute or output is changed.
//! Without a sound card, as on a build server, only the empty state is checked.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use soltex_audio::devices::{Direction, Reading};
use soltex_audio::sonar::{Sonar, SonarState};
use soltex_audio::{AudioService, Sound};

fn wait(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "never happened: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn real_devices_can_be_read_without_changing_anything() {
    let folder = std::env::temp_dir().join(format!("soltex-audio-smoke-{}", std::process::id()));
    let service = AudioService::new(&folder, Arc::new(|| {}));
    wait("a first answer", || service.devices().reading != Reading::Starting);
    let devices = service.devices();

    // A device can't be changed by an impossible value or an unknown id; both are refused before Windows is asked.
    assert!(service.set_volume("no such device", 2.0).wait().is_err());
    assert!(service.set_volume("no such device", 0.5).wait().is_err());

    let sound = Sound::of(&devices, &Sonar::default());
    if devices.list.iter().all(|device| !device.is_active()) {
        assert!(sound.output.choices.is_empty() && sound.input.choices.is_empty());
        eprintln!("no connected audio device here; the rest is skipped");
        return;
    }
    let ids: HashSet<String> = devices.list.iter().map(|device| device.id.to_lowercase()).collect();
    assert_eq!(ids.len(), devices.list.len(), "every device has an id of its own");
    for device in &devices.list {
        assert!(!device.name.trim().is_empty() && !device.name.starts_with('{'), "a name a person can read");
        assert!(device.volume.is_none_or(|volume| (0.0..=1.0).contains(&volume)));
    }
    for direction in Direction::ALL {
        if let Some(id) = devices.defaults(direction).main() {
            assert!(devices.find(id).is_some_and(|device| device.is_active() && device.is_default && device.direction == direction));
        }
        let side = sound.side(direction);
        let names: HashSet<&str> = side.choices.iter().map(|choice| choice.name.as_str()).collect();
        assert_eq!(names.len(), side.choices.len(), "no name twice in a list");
        assert!(side.choices.iter().all(|choice| !devices.find(&choice.id).unwrap().is_virtual()));
    }
    if let Some(output) = devices.default_device(Direction::Output) {
        wait("a level", || service.peak(&output.id).is_some());
        assert!(service.peak(&output.id).is_some_and(|peak| (0.0..=1.0).contains(&peak)));
    }
    wait("the apps", || service.sessions().reading != Reading::Starting);
    let sessions = service.sessions();
    let keys: HashSet<_> = sessions.all().map(|session| &session.key).collect();
    assert_eq!(keys.len(), sessions.all().count(), "every session is told apart");
    assert!(!folder.exists(), "looking writes no files");

    // The same devices a moment later, with the same ids.
    service.refresh();
    std::thread::sleep(Duration::from_millis(300));
    assert!(service.devices().list.iter().filter(|device| ids.contains(&device.id.to_lowercase())).count() > 0);
}

#[test]
fn sonar_is_named_correctly_when_it_is_not_installed() {
    let folder = std::env::temp_dir().join(format!("soltex-sonar-smoke-{}", std::process::id()));
    let service = soltex_audio::SonarService::new(&folder, Arc::new(|| {}));
    let expected = if soltex_audio::sonar::is_installed() { SonarState::Connecting } else { SonarState::NotInstalled };
    assert_eq!(service.snapshot().state, expected);
    assert!(!folder.exists());
}
