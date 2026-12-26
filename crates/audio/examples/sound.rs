//! Prints what the Sound, Apps and Sonar pages would show on this PC. Reads only; nothing is changed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use soltex_audio::devices::Reading;
use soltex_audio::levels;
use soltex_audio::mixer::{self, MixerView};
use soltex_audio::sonar::{ChannelId, SonarState};
use soltex_audio::sound::{Audio, Route, Side};

fn main() {
    let folder = std::env::temp_dir().join(format!("soltex-sound-example-{}", std::process::id()));
    let audio = Audio::new(&folder, Arc::new(|| {}));
    let start = Instant::now();
    while audio.windows().devices().reading == Reading::Starting && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("Devices after {} ms", start.elapsed().as_millis());
    loop {
        let sound = audio.sound();
        let asking = [&sound.output, &sound.input].iter().any(|side| side.route == Route::AskingSonar);
        let apps = audio.windows().sessions().reading != Reading::Starting;
        if (sound.reading != Reading::Starting && !asking && apps) || start.elapsed() > Duration::from_secs(10) {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let sound = audio.sound();
    println!("Everything after {} ms ({:?})", start.elapsed().as_millis(), sound.reading);
    print_side("OUTPUT", &sound.output, &audio);
    print_side("INPUT", &sound.input, &audio);

    let devices = audio.windows().devices();
    println!("\nEvery device Windows lists as connected:");
    for device in devices.list.iter().filter(|device| device.is_active()) {
        let marks = [(device.is_default, " [default]"), (device.is_default_for_calls, " [calls]")];
        let marks: String = marks.iter().filter(|(on, _)| *on).map(|(_, mark)| *mark).collect();
        println!("  {:?} {:?} {}{marks}", device.direction, device.kind, device.full_name);
    }

    let mixer = MixerView::default().show(&devices, &audio.windows().sessions());
    println!("\nApps on the shown device: {}", mixer.status);
    for app in &mixer.apps {
        let volume = app.session.volume.map_or("—".to_owned(), levels::percent);
        println!("  {} · {volume} · {} · {:?}", app.session.name, app.status, app.session.output);
    }

    println!("\nEvery app with sound open:");
    for app in mixer::apps(&audio.windows().sessions()) {
        println!("  {} ({}) · {}", app.name, app.sessions.len(), app.status);
    }

    let give_up = Instant::now() + Duration::from_secs(6);
    let answered = || {
        let sonar = audio.sonar().watch_apps();
        sonar.apps.is_some() || sonar.apps_problem.is_some() || sonar.problem.is_some() || sonar.state == SonarState::NotInstalled
    };
    while !answered() && Instant::now() < give_up {
        std::thread::sleep(Duration::from_millis(30));
    }
    let sonar = audio.sonar().snapshot();
    println!("\nSonar: {} {}", sonar.state.text(), sonar.problem.as_ref().map_or("", |problem| problem.message()));
    if let (SonarState::Connected | SonarState::Off, Some(now)) = (sonar.state, &sonar.now) {
        for id in ChannelId::ALL {
            let volume = now.channel(id).map_or(0.0, |channel| channel.volume);
            println!("  {}: {} on {} · {}", id.name(), levels::percent(volume), now.device_name(id), now.channel_status(id));
        }
    }
    for app in sonar.apps.iter().flatten() {
        println!("  {} · {}", app.name, app.status);
    }
    if let Some(problem) = &sonar.apps_problem {
        println!("  {problem}");
    }
    let start = Instant::now();
    audio.windows().refresh();
    // Answered after the refresh, because both wait in one line.
    let _ = audio.windows().route_history().wait();
    println!("\nReading every device again took {} ms", start.elapsed().as_millis());
    drop(audio);
    let _ = std::fs::remove_dir_all(folder);
}

fn print_side(title: &str, side: &Side, audio: &Audio) {
    println!("\n{title}");
    for choice in &side.choices {
        let mark = if side.chosen.as_ref() == Some(&choice.id) { "(•)" } else { "( )" };
        println!("  {mark} {} [{:?}]", choice.name, choice.kind);
    }
    let level = side.chosen.as_deref().and_then(|id| {
        audio.windows().peak(id);
        std::thread::sleep(Duration::from_millis(200));
        audio.windows().peak(id)
    });
    let volume = side.volume.map_or("—".to_owned(), levels::percent);
    println!("  volume {volume}, muted {}, level {:.2}", side.muted, levels::meter_position(level));
    if let Some(note) = &side.note {
        println!("  {note}");
    }
}
