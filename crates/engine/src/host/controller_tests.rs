use super::*;
use crate::devices::fake::World;
use crate::error::ErrorKind;
use crate::host::models::AudioBus;
use std::sync::Barrier;
use std::time::Instant;

fn controller(world: &World, polls: bool) -> Controller {
    let world = world.clone();
    Controller::new(None, Box::new(move || Ok(world.devices())), polls).unwrap()
}

fn game() -> AudioProfile {
    let mut profile = AudioProfile::default();
    let channel = &mut profile.channels[AudioBus::Game];
    channel.enabled = true;
    channel.capture_endpoint_id = Some("capture-game".into());
    channel.render_endpoint_id = Some("speaker-a".into());
    profile
}

fn eventually(what: &str, check: impl Fn() -> bool) {
    let clock = Instant::now();
    while !check() {
        assert!(clock.elapsed() < Duration::from_secs(20), "never happened: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn every_device_is_used_from_one_thread() {
    let world = World::new();
    let controller = controller(&world, false);
    controller.apply(game()).unwrap();
    assert!(controller.start().unwrap().running);
    std::thread::scope(|scope| (0..4).for_each(|_| _ = scope.spawn(|| controller.read().unwrap())));
    controller.start_test("capture-mic".into()).unwrap();
    controller.close().unwrap();
    let state = world.state();
    assert!(state.closed && state.threads.len() == 1 && !state.threads.contains(&std::thread::current().id()));
    drop(state);
    assert!(!world.anything_open());
}

#[test]
fn waiting_requests_are_answered_before_it_closes_and_too_many_are_refused() {
    let world = World::new();
    let controller = controller(&world, false);
    let (busy, go_on) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    let (first, last) = (busy.clone(), go_on.clone());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            controller.request(move |_| {
                first.wait();
                last.wait();
                Ok(())
            })
        });
        busy.wait();
        let (reply, answers) = sync_channel(QUEUE);
        for _ in 0..QUEUE {
            let reply = reply.clone();
            controller.messages.try_send(Message::Request(Box::new(move |_| _ = reply.send(())))).ok().unwrap();
        }
        assert_eq!(controller.read().unwrap_err().kind(), ErrorKind::Busy);
        drop(reply);
        go_on.wait();
        assert_eq!(answers.iter().count(), QUEUE);
    });
    controller.close().unwrap();
    assert!(world.state().closed);
}

#[test]
fn a_lost_device_is_noticed_without_being_asked() {
    let world = World::new();
    // Without the regular polls, so only the device's own message can wake it.
    let controller = controller(&world, false);
    let mut profile = game();
    profile.channels[AudioBus::Game].output_priority_ids = vec!["speaker-b".into()];
    controller.apply(profile).unwrap();
    controller.start().unwrap();
    world.set_active("speaker-a", false);
    world.lose("speaker-a", ErrorKind::DeviceChanged, "Unplugged.");
    eventually("the other speaker plays", || world.running("speaker-b") && world.open("speaker-a") == 0);
}

#[test]
fn an_idle_engine_stops_looking_at_devices() {
    let world = World::new();
    let controller = controller(&world, true);
    controller.read().unwrap();
    world.clock.set(40.0);
    eventually("watching pauses", || world.state().observing == [false]);
    let lists = world.state().lists;
    std::thread::sleep(IDLE_POLL + Duration::from_millis(300));
    assert_eq!(world.state().lists, lists, "a paused engine doesn't wake up");
    controller.read().unwrap();
    assert_eq!(world.state().observing, [false, true]);
    controller.apply(game()).unwrap();
    controller.start().unwrap();
    let lists = world.state().lists;
    eventually("running audio is looked after", || world.state().lists >= lists + 2);
    assert_eq!(world.state().observing.len(), 2);
}

#[test]
fn a_pc_without_windows_audio_says_so() {
    let failed = Controller::new(None, Box::new(|| Err(Error::device("Windows audio is unavailable."))), true);
    assert_eq!(failed.err().unwrap().message(), "Windows audio is unavailable.");
}
