use super::super::models::{AudioBus, ChannelStatus, Endpoint, StreamMixStatus};
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Default)]
struct Script {
    host: HostSnapshot,
    log: Vec<String>,
    /// Errors for the next requests whose name matches.
    failures: Vec<(&'static str, Error)>,
    closed: bool,
}

/// An engine that does as it is told, in memory.
#[derive(Clone, Default)]
struct Pretend(Arc<Mutex<Script>>);

impl Pretend {
    fn script(&self) -> MutexGuard<'_, Script> {
        self.0.lock().unwrap()
    }

    fn fail(&self, name: &'static str, kind: ErrorKind) {
        self.script().failures.push((name, Error::new(kind, "Fixture failed.")));
    }

    fn count(&self, name: &str) -> usize {
        self.script().log.iter().filter(|entry| entry.starts_with(name)).count()
    }
}

impl Engine for Pretend {
    fn request(&mut self, action: Action) -> Result<HostSnapshot> {
        let mut script = self.script();
        let name = match &action {
            Action::Apply(profile) => format!("Apply {}", profile.master_gain_db),
            other => format!("{other:?}"),
        };
        script.log.push(name.clone());
        if let Some(at) = script.failures.iter().position(|(failing, _)| name.starts_with(failing)) {
            return Err(script.failures.remove(at).1);
        }
        match action {
            Action::Apply(profile) => script.host.profile = *profile,
            Action::Start => (script.host.running, script.host.start_requested) = (true, true),
            Action::Stop => (script.host.running, script.host.start_requested, script.host.stream_mix) = (false, false, None),
            Action::StartStream => {
                (script.host.running, script.host.start_requested) = (true, true);
                script.host.stream_mix = Some(StreamMixStatus { running: true, ..StreamMixStatus::default() });
            }
            Action::Read | Action::StartTest(_) | Action::StopTest => {}
        }
        Ok(script.host.clone())
    }

    fn close(&mut self) -> Result<()> {
        self.script().closed = true;
        Ok(())
    }
}

fn service(engine: &Pretend) -> AudioService {
    AudioService::with(Box::new(engine.clone()), Arc::new(|| ()))
}

fn eventually(what: &str, check: impl Fn() -> bool) {
    let clock = Instant::now();
    while !check() {
        assert!(clock.elapsed() < Duration::from_secs(20), "never happened: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn connected(engine: &Pretend) -> AudioService {
    let service = service(engine);
    service.refresh();
    eventually("it connects", || service.view().connection == Connection::Connected);
    service
}

fn gain(gain: f64) -> impl Fn(&mut AudioProfile) + Send + 'static {
    move |profile| profile.master_gain_db = gain
}

#[test]
fn nothing_starts_before_somebody_needs_it() {
    let engine = Pretend::default();
    let service = service(&engine);
    std::thread::sleep(Duration::from_millis(60));
    let view = service.view();
    assert!(engine.script().log.is_empty() && view.connection == Connection::Waiting);
    assert_eq!(view.status(), "Audio isn't connected yet.");
    assert!(!view.can_start() && !view.can_stop());
    drop(service);
    assert!(engine.script().closed);
}

#[test]
fn a_dragged_slider_shows_at_once_and_sends_little() {
    let engine = Pretend::default();
    let service = connected(&engine);
    let clock = Instant::now();
    for step in 0..=60 {
        service.edit(gain(f64::from(-step) / 2.0)).unwrap();
        assert_eq!(service.view().profile.master_gain_db, f64::from(-step) / 2.0, "the control follows the hand");
        std::thread::sleep(Duration::from_millis(2));
    }
    eventually("the last value arrives", || engine.script().host.profile.master_gain_db == -30.0);
    let most = clock.elapsed().as_millis() as usize / EDIT_INTERVAL.as_millis() as usize + 2;
    assert!(engine.count("Apply") <= most, "{} of {most}", engine.count("Apply"));
    eventually("it is said", || service.view().status() == "Changes applied and saved.");
}

#[test]
fn changes_come_before_the_start_that_follows_them() {
    let engine = Pretend::default();
    let service = service(&engine);
    service.edit(gain(-3.0)).unwrap();
    service.start();
    service.start();
    assert!(service.view().is_switching);
    eventually("it runs", || service.view().can_stop());
    assert_eq!(engine.script().log, ["Read", "Apply -3", "Start"]);
    assert_eq!(service.view().status(), "Audio is starting.");
    service.stop();
    eventually("it stops", || service.view().can_start());
    assert_eq!(service.view().status(), "Audio stopped. Your channel settings are kept.");
}

#[test]
fn a_refused_change_goes_back_and_the_others_stay() {
    let engine = Pretend::default();
    let service = connected(&engine);
    engine.fail("Apply", ErrorKind::Busy);
    service.edit(gain(-6.0)).unwrap();
    eventually("it is refused", || service.view().notice.is_some());
    let view = service.view();
    assert_eq!((view.profile.master_gain_db, view.status().as_str()), (0.0, "Audio change was not confirmed: Fixture failed."));
    assert!(view.notice.as_ref().unwrap().is_problem && view.connection == Connection::Connected);
    service.edit(|profile| profile.chat_mix = 0.5).unwrap();
    eventually("the next one works", || engine.script().host.profile.chat_mix == 0.5);
    assert_eq!(engine.script().host.profile.master_gain_db, 0.0);

    let refused = service.edit(gain(400.0)).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Invalid);
    assert_eq!(service.view().profile.master_gain_db, 0.0, "what can't be used is refused on the spot");
}

#[test]
fn after_a_lost_answer_the_state_is_read_and_nothing_is_repeated() {
    let engine = Pretend::default();
    let service = connected(&engine);
    engine.fail("Start", ErrorKind::Timeout);
    service.start();
    eventually("it asks", || engine.count("Read") == 2);
    eventually("it settles", || !service.view().is_switching);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(engine.script().log, ["Read", "Start", "Read"]);
    let view = service.view();
    assert!(view.connection == Connection::Connected && view.can_start());
    assert_eq!(view.status(), "Audio change was not confirmed: Fixture failed.");
}

#[test]
fn an_engine_that_is_gone_is_said_and_not_started_over_and_over() {
    let engine = Pretend::default();
    let service = connected(&engine);
    {
        let host = &mut engine.script().host;
        host.running = true;
        host.channels = vec![ChannelStatus { peak: Some(0.5), ..ChannelStatus::default() }];
        host.endpoints = vec![Endpoint::default()];
    }
    let watch = service.watch();
    eventually("levels are read", || service.view().can_stop());
    for _ in 0..50 {
        engine.fail("Read", ErrorKind::Connection);
    }
    eventually("it is noticed", || service.view().connection == Connection::Lost);
    let view = service.view();
    assert_eq!(view.status(), "Audio connection lost: Fixture failed.");
    assert!(!view.can_stop() && !view.can_start());
    let host = view.host.as_ref().unwrap();
    assert!(!host.running && host.channels.is_empty() && host.endpoints.len() == 1, "no level or state that may be wrong now");
    let reads = engine.count("Read");
    std::thread::sleep(Duration::from_millis(600));
    assert!(engine.count("Read") <= reads + 1);
    service.edit(gain(-9.0)).unwrap();
    engine.script().failures.clear();
    eventually("it comes back", || service.view().connection == Connection::Connected);
    assert!(service.view().notice.as_ref().is_none_or(|notice| !notice.is_problem), "its loss is no news any more");
    drop(watch);

    let missing = Pretend::default();
    missing.fail("Read", ErrorKind::Connection);
    let service = self::service(&missing);
    service.edit(gain(-9.0)).unwrap();
    eventually("it is said", || service.view().notice.is_some());
    assert_eq!(service.view().status(), "Audio isn't available: Fixture failed.");
    assert_eq!(service.view().connection, Connection::Lost, "it doesn't look as if it were still connecting");
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(missing.script().log, ["Read"], "a change for an engine that never was is dropped");
}

#[test]
fn reads_only_while_somebody_looks() {
    let engine = Pretend::default();
    let told = Arc::new(AtomicU32::new(0));
    let count = told.clone();
    let service = AudioService::with(Box::new(engine.clone()), Arc::new(move || _ = count.fetch_add(1, Ordering::Relaxed)));
    let (one, other) = (service.watch(), service.watch());
    eventually("it reads", || engine.count("Read") >= 2);
    let before = told.load(Ordering::Relaxed);
    eventually("it reads on", || engine.count("Read") >= 4);
    assert_eq!(told.load(Ordering::Relaxed), before, "nothing new, nothing drawn");
    engine.script().host.last_error = Some("New.".into());
    eventually("news are told", || told.load(Ordering::Relaxed) == before + 1);
    drop(one);
    let reads = engine.count("Read");
    eventually("the other one still looks", || engine.count("Read") > reads);
    drop(other);
    std::thread::sleep(Duration::from_millis(30));
    let reads = engine.count("Read");
    std::thread::sleep(WATCH_INTERVAL * 2);
    assert_eq!(engine.count("Read"), reads);
}

#[test]
fn the_last_change_is_sent_before_it_ends() {
    let engine = Pretend::default();
    let service = connected(&engine);
    service.edit(gain(-1.0)).unwrap();
    service.edit(gain(-2.0)).unwrap();
    drop(service);
    let script = engine.script();
    assert!(script.closed && script.host.profile.master_gain_db == -2.0);
}

#[test]
fn an_editor_can_be_heard_and_cancelled() {
    let engine = Pretend::default();
    let service = connected(&engine);
    let before = service.view().profile.channels[AudioBus::Chat].dsp;
    let mut tried = before;
    tried.compressor.enabled = true;
    service.edit(move |profile| profile.channels[AudioBus::Chat].dsp = tried).unwrap();
    eventually("it is heard", || engine.script().host.profile.channels[AudioBus::Chat].dsp == tried);
    service.edit(gain(-4.0)).unwrap();
    service.edit(move |profile| profile.channels[AudioBus::Chat].dsp = before).unwrap();
    eventually("it is back", || engine.script().host.profile.channels[AudioBus::Chat].dsp == before);
    assert_eq!(engine.script().host.profile.master_gain_db, -4.0, "only the sound goes back");
}

#[test]
fn one_output_for_everything() {
    let engine = Pretend::default();
    let speaker = |id: &str, is_active| Endpoint { id: id.into(), name: id.into(), is_active, ..Endpoint::default() };
    engine.script().host.endpoints = vec![speaker("a", true), speaker("b", false)];
    let service = connected(&engine);
    let refused = |id: &str| service.switch_output(id).unwrap_err().message().to_owned();
    assert_eq!(refused("b"), "That output isn't available right now.");
    assert_eq!(refused("a"), "Turn on at least one playback channel first.");
    let turn_on = |bus: AudioBus, source: &str, excluded: Vec<String>| {
        let source = source.to_owned();
        service.edit(move |profile| {
            let channel = &mut profile.channels[bus];
            (channel.enabled, channel.manual_pin) = (true, false);
            channel.capture_endpoint_id = Some(source.clone());
            channel.excluded_output_ids.clone_from(&excluded);
        })
    };
    turn_on(AudioBus::Game, "in-1", vec!["a".into()]).unwrap();
    turn_on(AudioBus::Microphone, "in-2", Vec::new()).unwrap();
    assert!(refused("a").starts_with("This output is excluded by a channel that is on."));
    turn_on(AudioBus::Game, "in-1", Vec::new()).unwrap();
    service.switch_output("a").unwrap();
    eventually("it is switched", || service.view().status() == "Output switched.");
    let profile = engine.script().host.profile.clone();
    let game = &profile.channels[AudioBus::Game];
    assert!(game.render_endpoint_id.as_deref() == Some("a") && game.manual_pin);
    assert_eq!(profile.channels[AudioBus::Microphone].render_endpoint_id, None, "the voice goes where it went");
    assert_eq!(profile.channels[AudioBus::Chat].render_endpoint_id, None, "channels that are off are left alone");
}

#[test]
fn says_how_audio_is_doing() {
    let engine = Pretend::default();
    let service = connected(&engine);
    let mut view = AudioView::clone(&service.view());
    let mut status = |change: &dyn Fn(&mut HostSnapshot)| {
        change(view.host.as_mut().unwrap());
        view.status().to_owned()
    };
    assert_eq!(status(&|_| ()), "Audio is stopped. Choose Start audio when you're ready.");
    assert_eq!(status(&|host| host.start_requested = true), "Waiting for your devices; no channel is running yet.");
    assert_eq!(status(&|host| host.running = true), "Audio is running.");
    let mix = Some(StreamMixStatus { running: true, ..StreamMixStatus::default() });
    assert_eq!(status(&|host| host.stream_mix = mix.clone()), "Stream mix is on.");
    service.start_stream_mix();
    eventually("the mix runs", || service.view().host.as_ref().unwrap().stream_mix.is_some() && !service.view().is_switching);
    engine.fail("Stop", ErrorKind::Device);
    service.stop();
    eventually("the problem shows", || service.view().notice.as_ref().is_some_and(|notice| notice.is_problem));
    service.stop();
    eventually("it is off", || service.view().status() == "Stream mix is off.");
    engine.fail("StartStream", ErrorKind::Invalid);
    service.start_stream_mix();
    eventually("the failure shows", || service.view().status() == "Stream mix failed: Fixture failed.");
}

#[test]
fn the_channels_follow_a_new_windows_output() {
    let engine = Pretend::default();
    let service = connected(&engine);
    service.follow_output("b").unwrap();
    let set_up = |excluded: &[&str]| {
        let excluded: Vec<String> = excluded.iter().map(|&id| id.to_owned()).collect();
        service.edit(move |profile| {
            let channel = &mut profile.channels[AudioBus::Media];
            (channel.enabled, channel.manual_pin) = (true, false);
            channel.render_endpoint_id = Some("a".into());
            channel.excluded_output_ids.clone_from(&excluded);
        })
    };
    set_up(&[]).unwrap();
    eventually("it is saved", || engine.count("Apply") == 1);
    service.follow_output("b").unwrap();
    let media = |engine: &Pretend| engine.script().host.profile.channels[AudioBus::Media].clone();
    eventually("it moved", || media(&engine).render_endpoint_id.as_deref() == Some("b") && media(&engine).manual_pin);

    engine.fail("Apply", ErrorKind::Device);
    service.follow_output("c").unwrap();
    let text = "Windows switched, but Soltex's channels did not move: Fixture failed.";
    eventually("the failure is said", || service.view().status() == text);
    assert_eq!(service.view().profile.channels[AudioBus::Media].render_endpoint_id.as_deref(), Some("b"));
    set_up(&["c"]).unwrap();
    let refused = service.follow_output("c").unwrap_err();
    assert!(refused.message().starts_with("Windows switched, but Soltex's channels did not move: This output is excluded"));

    // The engine goes away while the move waits for its turn.
    eventually("everything before it is saved", || engine.count("Apply") == 4);
    let mut answering = engine.script();
    service.refresh();
    eventually("it is asked", || service.shared.lock().actions.is_empty());
    service.follow_output("d").unwrap();
    answering.failures.push(("Read", Error::new(ErrorKind::Connection, "Fixture failed.")));
    drop(answering);
    let text = "Windows switched, but Soltex's channels did not move: Audio connection lost: Fixture failed.";
    eventually("the loss is said", || service.view().status() == text);
    service.refresh();
    eventually("it is back", || service.view().connection == Connection::Connected);
    assert_eq!(service.view().status(), text, "still worth knowing");
    assert_ne!(media(&engine).render_endpoint_id.as_deref(), Some("d"));
}
