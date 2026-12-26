use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::automatic::Automatic;
use super::protocol::{parse_app_device, parse_flag, parse_sessions};
use super::*;
use crate::devices::{Direction, OutputReason};
use crate::error::{Error, Result};
use crate::names::DeviceKind;
use crate::worker::lock;

const BUSES: [&str; 5] = ["game", "chat", "media", "aux", "mic"];
const ROLES: [&str; 5] = ["game", "chatRender", "media", "aux", "chatCapture"];

/// A Sonar that behaves like the real one, made of its own answers.
pub(crate) struct Engine {
    pub(crate) installed: bool,
    pub(crate) running: bool,
    pub(crate) devices: Vec<Value>,
    routes: Vec<Value>,
    volumes: Value,
    apps: Value,
    chat_mix: Value,
    fallback: bool,
    /// Accepts changes but doesn't carry them out.
    pub(crate) ignores: bool,
    /// Fails to list apps, with this message.
    apps_fail: Option<&'static str>,
    /// Doesn't move apps that already play.
    apps_stay: bool,
    asked: Vec<String>,
    changes: Vec<String>,
}

pub(crate) fn device(id: &str, name: &str, flow: &str, role: &str, own: bool) -> Value {
    json!({ "id": id, "friendlyName": name, "dataFlow": flow, "role": role, "state": "active", "isVad": own })
}

impl Engine {
    pub(crate) fn new() -> Self {
        let own = "SteelSeries Sonar (SteelSeries Sonar Virtual Audio Device)";
        // The microphone has a playback device with the same role as its recording device.
        let mut devices = vec![device("mic-monitor", own, "render", "chatCapture", true)];
        for (index, role) in ROLES.iter().enumerate() {
            devices.push(device(&format!("virtual-{index}"), own, if index == 4 { "capture" } else { "render" }, role, true));
        }
        devices.push(device("{phones}", "Headphones (Studio 5)", "render", "none", false));
        devices.push(device("{speakers}", "Speakers (USB Speaker)", "render", "none", false));
        devices.push(device("{mic}", "Microphone (Desk Mic)", "capture", "none", false));
        devices.push(device("{webcam}", "Microphone (Webcam)", "capture", "none", false));
        let route = |bus: &&str| json!({ "id": bus, "deviceId": if *bus == "mic" { "{mic}" } else { "{phones}" }, "isRunning": true });
        let level = |volume: f64, muted: bool| json!({ "classic": { "volume": volume, "muted": muted } });
        Self {
            installed: true,
            running: true,
            devices,
            routes: BUSES.iter().map(route).collect(),
            volumes: json!({
                "masters": level(0.73, true),
                "devices": ROLES.iter().map(|role| ((*role).to_owned(), level(0.41, false))).collect::<serde_json::Map<_, _>>(),
            }),
            apps: json!([{ "deviceId": "virtual-0", "dataFlow": "render", "audioSessions": [
                { "id": "session-a", "processId": 42, "displayName": "Example", "processName": "example.exe", "state": "active", "isSystemSound": false },
                { "id": "session-b", "processId": 43, "displayName": "", "processName": "other.exe", "state": "inactive", "isSystemSound": false,
                  "routingErrorDetected": true },
                { "id": "sounds", "processId": 0, "displayName": "System", "processName": "", "state": "active", "isSystemSound": true },
            ] }]),
            chat_mix: json!({ "balance": 0.0, "state": "enabled" }),
            fallback: false,
            ignores: false,
            apps_fail: None,
            apps_stay: false,
            asked: Vec::new(),
            changes: Vec::new(),
        }
    }

    pub(crate) fn snapshot(&self) -> Result<SonarSnapshot> {
        let text = |list: &[Value]| Value::Array(list.to_vec()).to_string();
        SonarSnapshot::parse(&text(&self.devices), &text(&self.routes), &self.volumes.to_string())
    }

    fn listed(&self) -> Vec<SonarApp> {
        self.snapshot().unwrap().apps(&parse_sessions(&self.apps.to_string()).unwrap())
    }

    pub(crate) fn set_active(&mut self, id: &str, active: bool) {
        for device in self.devices.iter_mut().filter(|device| device["id"] == id) {
            device["state"] = if active { "active" } else { "notPresent" }.into();
        }
    }

    /// As if someone turned Sonar off in SteelSeries GG.
    fn turn_off(&mut self) {
        for index in 0..5 {
            self.set_active(&format!("virtual-{index}"), false);
        }
    }

    /// As if someone chose it in SteelSeries GG.
    pub(crate) fn play_on(&mut self, bus: Option<&str>, id: &str) {
        for route in &mut self.routes {
            if bus.map_or(route["id"] != "mic", |bus| route["id"] == bus) {
                route["deviceId"] = id.into();
            }
        }
    }

    pub(crate) fn output(&self, bus: usize) -> &str {
        self.routes[bus]["deviceId"].as_str().unwrap()
    }

    fn put(&mut self, path: &str) {
        self.changes.push(path.to_owned());
        if self.ignores {
            return;
        }
        let path = path.replace("%7B", "{").replace("%7D", "}");
        if let Some(balance) = path.strip_prefix("v1/ChatMix?balance=") {
            self.chat_mix["balance"] = balance.parse::<f64>().unwrap().into();
            return;
        }
        match path.split('/').collect::<Vec<_>>()[..] {
            ["VolumeSettings", "classic", role, what, value] => {
                let level = if role == "Master" { &mut self.volumes["masters"] } else { &mut self.volumes["devices"][role] };
                let value: Value = serde_json::from_str(value).unwrap();
                level["classic"][if what == "Volume" { "volume" } else { "muted" }] = value;
            }
            ["ClassicRedirections", "render", "deviceId", id] => self.play_on(None, id),
            ["ClassicRedirections", bus, "deviceId", id] => self.play_on(Some(bus), id),
            ["AudioDeviceRouting", _, id, _] if !self.apps_stay => self.apps[0]["deviceId"] = id.into(),
            ["AudioDeviceRouting", ..] => {}
            _ => panic!("unknown request {path}"),
        }
    }

    fn get(&mut self, path: &str) -> String {
        self.asked.push(path.to_owned());
        match path {
            "AudioDevices" => Value::Array(self.devices.clone()).to_string(),
            "ClassicRedirections" => Value::Array(self.routes.clone()).to_string(),
            "VolumeSettings/classic" => self.volumes.to_string(),
            "AudioDeviceRouting" => self.apps.to_string(),
            "FallbackSettings/isEnabled" => self.fallback.to_string(),
            "v1/ChatMix" => self.chat_mix.to_string(),
            // The device the last change asked for.
            _ if path.starts_with("AudioDeviceRouting/") => {
                let last = self.changes.last().map_or("", |change| change.split('/').nth(2).unwrap());
                if self.ignores { String::new() } else { last.to_owned() }
            }
            _ => panic!("unknown request {path}"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Pc(pub(crate) Arc<Mutex<Engine>>);

impl SonarPc for Pc {
    fn is_installed(&self) -> bool {
        lock(&self.0).installed
    }

    fn candidates(&mut self, _: &Arc<AtomicBool>) -> Result<Vec<Box<dyn SonarApi>>> {
        // The first service belongs to Sonar too, but isn't the one with the channels.
        struct Other;
        impl SonarApi for Other {
            fn get(&mut self, _: &str) -> Result<String> {
                Ok("{}".to_owned())
            }
            fn put(&mut self, path: &str) -> Result<()> {
                panic!("{path} went to the wrong service")
            }
        }
        if !lock(&self.0).running {
            return Ok(Vec::new());
        }
        Ok(vec![Box::new(Other), Box::new(self.clone())])
    }
}

impl SonarApi for Pc {
    fn get(&mut self, path: &str) -> Result<String> {
        let mut engine = lock(&self.0);
        match engine.apps_fail {
            _ if !engine.running => Err(Error::new("Sonar didn't answer.")),
            Some(why) if path == "AudioDeviceRouting" => Err(Error::new(why)),
            _ => Ok(engine.get(path)),
        }
    }

    fn put(&mut self, path: &str) -> Result<()> {
        let mut engine = lock(&self.0);
        if !engine.running {
            return Err(Error::new("Sonar didn't answer."));
        }
        engine.put(path);
        Ok(())
    }
}

struct Bench {
    engine: Arc<Mutex<Engine>>,
    service: Option<SonarService>,
    folder: PathBuf,
}

impl Bench {
    fn new() -> Self {
        Self::with(|_| {}, |_| {})
    }

    fn with(engine: impl FnOnce(&mut Engine), files: impl FnOnce(&PathBuf)) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("soltex-sonar-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        files(&folder);
        let mut made = Engine::new();
        engine(&mut made);
        let engine = Arc::new(Mutex::new(made));
        let service = SonarService::with_backend(Box::new(Pc(engine.clone())), &folder, Arc::new(|| {}));
        Self { engine, service: Some(service), folder }
    }

    fn service(&self) -> &SonarService {
        self.service.as_ref().unwrap()
    }

    fn engine<T>(&self, work: impl FnOnce(&mut Engine) -> T) -> T {
        work(&mut lock(&self.engine))
    }

    /// Watches like a page would until it shows what is expected.
    fn until(&self, what: &str, done: impl Fn(&Sonar) -> bool) -> Arc<Sonar> {
        let give_up = Instant::now() + Duration::from_secs(20);
        loop {
            let shown = self.service().watch();
            if done(&shown) {
                return shown;
            }
            assert!(Instant::now() < give_up, "never happened: {what}; {:?} {}", shown.state, shown.automatic_status);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn connected(&self) -> Arc<Sonar> {
        self.until("connected", |sonar| sonar.state == SonarState::Connected)
    }

    fn with_apps(&self) -> Arc<Sonar> {
        self.until("apps", |_| self.service().watch_apps().apps.is_some());
        self.service().snapshot()
    }

    fn saved_policy(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.folder.join("device-policy.json")).unwrap()).unwrap()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.service = None;
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn a_running_sonar_has_six_channels_with_their_own_roles() {
    let now = Engine::new().snapshot().unwrap();
    assert!(now.is_ready());
    assert_eq!(now.channels.iter().map(|channel| channel.id).collect::<Vec<_>>(), ChannelId::ALL);
    assert_eq!(now.channel(ChannelId::Mic).unwrap().virtual_device_id.as_deref(), Some("virtual-4"), "not the playback one");
    assert_eq!(now.channel(ChannelId::Chat).unwrap().virtual_device_id.as_deref(), Some("virtual-1"));
    let master = now.channel(ChannelId::Master).unwrap();
    assert!(master.muted && !now.channel(ChannelId::Game).unwrap().muted);
    assert!((master.volume - 0.73).abs() < 0.0001);
    assert_eq!(now.linked_output(), Some("{phones}"));
    assert_eq!(now.meter_device(ChannelId::Master), Some("{phones}"));
    assert_eq!(now.meter_device(ChannelId::Media), Some("virtual-2"));
    assert_eq!(now.channel_status(ChannelId::Master), "Muted");
    assert_eq!(now.channel_status(ChannelId::Aux), "Route active");
    assert_eq!(now.device_name(ChannelId::Game), "Studio 5");
}

#[test]
fn sonar_counts_as_off_when_its_devices_or_channels_stop() {
    let mut engine = Engine::new();
    engine.turn_off();
    let now = engine.snapshot().unwrap();
    assert!(!now.is_ready() && !now.in_use(ChannelId::Master));
    assert!(ChannelId::ALL.into_iter().all(|id| !now.channel_ready(id) && !now.can_choose_device(id)));
    let mut engine = Engine::new();
    for route in &mut engine.routes {
        route["isRunning"] = false.into();
    }
    let now = engine.snapshot().unwrap();
    assert!(!now.is_ready() && !now.channel(ChannelId::Master).unwrap().is_running);
    assert_eq!(now.channel_status(ChannelId::Game), "Route unavailable");
    assert!(now.can_choose_device(ChannelId::Game), "a device can still be chosen");
}

/// Media and Aux can be turned off in GG. Their virtual devices disappear, everything else goes on.
#[test]
fn single_channels_can_be_turned_off_without_sonar_being_off() {
    let off = |engine: &mut Engine| {
        engine.devices.retain(|device| device["id"] != "virtual-2" && device["id"] != "virtual-3");
        engine.play_on(Some("aux"), "{gone}");
    };
    let mut engine = Engine::new();
    off(&mut engine);
    let now = engine.snapshot().unwrap();
    assert!(now.is_ready() && now.channel_ready(ChannelId::Master) && now.in_use(ChannelId::Mic));
    assert_eq!(now.channel_status(ChannelId::Media), "This channel is turned off");
    assert!(!now.in_use(ChannelId::Media) && !now.can_choose_device(ChannelId::Media));
    assert_eq!(now.linked_output(), Some("{phones}"), "a channel that is off doesn't count");
    assert_eq!(engine.listed()[0].channels, [ChannelId::Game, ChannelId::Chat]);

    let bench = Bench::with(off, |_| {});
    bench.connected();
    bench.service().set_linked_output("{speakers}").wait().unwrap();
    automatic(&bench, &["{phones}"]).unwrap();
    let mut wanted = bench.service().snapshot().automatic.clone();
    wanted.clear_manual();
    bench.service().save_automatic(wanted).wait().unwrap();
    bench.until("switched", |sonar| sonar.automatic_status == "Linked output confirmed · Preferred");
    // One that is in use but broken does count.
    engine.play_on(Some("chat"), "{gone}");
    let now = engine.snapshot().unwrap();
    assert!(now.is_ready() && !now.channel_ready(ChannelId::Master) && now.linked_output().is_none());
}

#[test]
fn incomplete_or_impossible_answers_are_refused() {
    let mut engine = Engine::new();
    engine.routes.clear();
    assert_eq!(engine.snapshot().unwrap_err().message(), "Sonar omitted the game redirection.");
    let mut engine = Engine::new();
    engine.volumes["devices"]["aux"]["classic"]["volume"] = 1.1.into();
    assert_eq!(engine.snapshot().unwrap_err().message(), "Sonar returned an invalid volume.");
    assert!(SonarSnapshot::parse("{}", "[]", "{}").is_err());
    assert!(parse_sessions("{}").is_err());
    assert!(ChatMix::parse(r#"{"balance":1.5,"state":"enabled"}"#).is_err());
    assert!(parse_flag("\"yes\"").is_err());
}

#[test]
fn an_apps_device_is_plain_or_quoted_text() {
    assert_eq!(parse_app_device("").unwrap(), "");
    assert_eq!(parse_app_device("{endpoint}").unwrap(), "{endpoint}");
    assert_eq!(parse_app_device("\"{endpoint}\"").unwrap(), "{endpoint}");
    assert!(parse_app_device("\"{endpoint}").is_err());
}

#[test]
fn chat_mix_says_what_it_does_or_why_it_cannot() {
    let text = |balance: f64, state: &str| ChatMix::parse(&json!({ "balance": balance, "state": state }).to_string()).unwrap().text();
    assert_eq!(text(0.001, "enabled"), "Centered · Media and Aux unaffected");
    assert_eq!(text(-0.4, "enabled"), "40% toward Game");
    assert_eq!(text(1.0, "enabled"), "100% toward Chat");
    assert_eq!(text(0.0, "differentDeviceSelected"), "Choose the same output for Game and Chat");
    assert_eq!(text(0.0, "finiteWheel"), "Controlled by the device's ChatMix wheel");
    assert_eq!(text(0.0, "something new"), "Select an available Game and Chat output");
}

#[test]
fn choices_are_real_devices_with_short_names() {
    let mut engine = Engine::new();
    engine.devices.push(device("{second}", "Headphones (Studio 5)", "render", "none", false));
    engine.set_active("{speakers}", false);
    let now = engine.snapshot().unwrap();
    let shown: Vec<_> = now.choices(Direction::Output).into_iter().map(|choice| (choice.id, choice.name, choice.kind)).collect();
    assert_eq!(
        shown,
        [
            ("{phones}".to_owned(), "Headphones (Studio 5)".to_owned(), DeviceKind::Headphones),
            ("{second}".to_owned(), "Headphones (Studio 5) (2)".to_owned(), DeviceKind::Headphones),
        ]
    );
    assert_eq!(now.choices(Direction::Input).iter().map(|choice| choice.name.as_str()).collect::<Vec<_>>(), ["Desk Mic", "Webcam"]);
}

#[test]
fn apps_are_grouped_and_say_where_they_play() {
    let mut engine = Engine::new();
    let apps = engine.listed();
    assert_eq!(apps.iter().map(|app| app.name.as_str()).collect::<Vec<_>>(), ["Example", "other.exe"], "no system sounds");
    assert_eq!((apps[0].channel, apps[0].status), (Some(ChannelId::Game), "Active session on this channel"));
    assert_eq!(apps[0].channels, ChannelId::PLAYBACK);
    assert_eq!(apps[1].status, "Windows reported a routing error");
    // A second session of the same app on another device.
    let mut second = engine.apps[0].clone();
    second["deviceId"] = "{speakers}".into();
    second["audioSessions"] = json!([{ "id": "session-c", "processId": 42, "displayName": null, "processName": "example.exe",
        "state": "active", "isSystemSound": false }]);
    engine.apps.as_array_mut().unwrap().push(second);
    let apps = engine.listed();
    assert_eq!((apps.len(), apps[0].channel, apps[0].status), (2, None, "Active sessions on different devices"));
    engine.apps[0]["audioSessions"][0]["state"] = "expired".into();
    let apps = engine.listed();
    assert_eq!((apps[0].channel, apps[0].status), (None, "Active on another Windows device"));
    engine.apps[1]["audioSessions"][0]["state"] = "inactive".into();
    assert_eq!(engine.listed()[0].status, "Idle audio session");
}

#[test]
fn nothing_is_asked_until_someone_looks() {
    let bench = Bench::new();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(bench.service().snapshot().state, SonarState::Connecting);
    assert!(bench.engine(|engine| engine.asked.is_empty()));
    let shown = bench.connected();
    assert_eq!(shown.state.text(), "Connected");
    assert_eq!(shown.state.notice(), None);
    bench.until("ChatMix", |sonar| sonar.chat_mix.is_some());
    assert!(bench.engine(|engine| engine.changes.is_empty()), "looking changes nothing");
}

#[test]
fn a_missing_stopped_or_switched_off_sonar_is_named() {
    let bench = Bench::with(|engine| engine.installed = false, |_| {});
    assert_eq!(bench.service().snapshot().state, SonarState::NotInstalled);
    assert!(bench.service().set_volume(ChannelId::Game, 0.5).wait().is_err());

    let bench = Bench::with(|engine| engine.running = false, |_| {});
    let shown = bench.until("not running", |sonar| sonar.state == SonarState::NotRunning);
    assert!(shown.now.is_none() && shown.problem.is_some());
    assert_eq!(shown.state.notice().unwrap().0, "Sonar isn't running");
    // It starts, and "Try again" finds it at once.
    bench.engine(|engine| {
        engine.running = true;
        engine.turn_off();
    });
    bench.service().refresh();
    let shown = bench.until("off", |sonar| sonar.state == SonarState::Off);
    assert!(shown.problem.is_none() && shown.state.notice().unwrap().1.starts_with("Turn on Sonar"));
}

#[test]
fn changes_count_once_sonar_reports_them() {
    let bench = Bench::new();
    let service = bench.service();
    service.set_volume(ChannelId::Chat, 0.25).wait().unwrap();
    service.set_muted(ChannelId::Master, false).wait().unwrap();
    service.set_chat_mix(-0.5).wait().unwrap();
    let shown = service.snapshot();
    let now = shown.now.as_ref().unwrap();
    assert_eq!(now.channel(ChannelId::Chat).unwrap().volume, 0.25);
    assert!(!now.channel(ChannelId::Master).unwrap().muted);
    assert_eq!(shown.chat_mix.as_ref().unwrap().balance, -0.5);
    assert_eq!(
        bench.engine(|engine| engine.changes.clone()),
        ["VolumeSettings/classic/chatRender/Volume/0.25", "VolumeSettings/classic/Master/Mute/false", "v1/ChatMix?balance=-0.5"]
    );
    for impossible in [-0.1, 1.1, f32::NAN] {
        assert!(service.set_volume(ChannelId::Game, impossible).wait().is_err());
    }
    bench.engine(|engine| engine.ignores = true);
    let failure = |answer: Result<()>| answer.unwrap_err().message().to_owned();
    assert_eq!(failure(service.set_volume(ChannelId::Game, 0.9).wait()), "Sonar did not confirm the requested level.");
    assert_eq!(failure(service.set_muted(ChannelId::Game, true).wait()), "Sonar did not confirm the requested mute state.");
    assert_eq!(failure(service.set_chat_mix(0.5).wait()), "Sonar did not confirm the ChatMix balance.");
    let unconfirmed = failure(service.set_device(ChannelId::Game, "{speakers}").wait());
    assert_eq!(unconfirmed, "Sonar has not confirmed an active route to the requested device.");
    bench.engine(|engine| engine.chat_mix["state"] = "finiteWheel".into());
    assert!(failure(service.set_chat_mix(0.5).wait()).starts_with("ChatMix requires"));
}

#[test]
fn a_restarted_sonar_is_found_again_without_a_click() {
    let bench = Bench::new();
    bench.connected();
    bench.engine(|engine| engine.running = false);
    bench.until("lost", |sonar| sonar.state == SonarState::NotRunning);
    bench.engine(|engine| engine.running = true);
    bench.connected();
}

#[test]
fn channels_move_together_only_while_linked() {
    let bench = Bench::new();
    let service = bench.service();
    service.set_device(ChannelId::Chat, "{SPEAKERS}").wait().unwrap();
    assert!((0..4).all(|bus| bench.engine(|engine| engine.output(bus) == "{speakers}")));
    assert_eq!(bench.engine(|engine| engine.output(4).to_owned()), "{mic}");
    let mut preferences = service.snapshot().preferences.clone();
    preferences.linked = false;
    service.save_preferences(preferences).wait().unwrap();
    service.set_device(ChannelId::Chat, "{phones}").wait().unwrap();
    assert_eq!(bench.engine(|engine| (engine.output(0).to_owned(), engine.output(1).to_owned())), ("{speakers}".into(), "{phones}".into()));
    service.set_device(ChannelId::Mic, "{webcam}").wait().unwrap();
    assert_eq!(bench.engine(|engine| engine.output(4).to_owned()), "{webcam}");
    assert_eq!(bench.saved_policy()["IndependentBusEndpointIds"], json!({ "chat": "{phones}" }));
    let before = bench.engine(|engine| engine.changes.len());
    for (channel, id) in [
        (ChannelId::Game, "virtual-1"),
        (ChannelId::Game, "{mic}"),
        (ChannelId::Mic, "{phones}"),
        (ChannelId::Game, "{unknown}"),
        (ChannelId::Game, ""),
    ] {
        let error = service.set_device(channel, id).wait().unwrap_err();
        assert_eq!(error.message(), "Choose an available physical device with the correct audio direction.");
    }
    assert_eq!(bench.engine(|engine| engine.changes.len()), before, "refused before anything is sent");
}

/// The list keeps every app that ever played until GG restarts; one PC had 4,900 ended sessions after three days.
#[test]
fn the_app_list_is_read_only_for_its_page_and_cannot_break_the_rest() {
    let bench = Bench::new();
    bench.connected();
    bench.service().set_volume(ChannelId::Game, 0.3).wait().unwrap();
    assert!(!bench.engine(|engine| engine.asked.contains(&"AudioDeviceRouting".to_owned())), "nobody looks at apps");
    assert_eq!(bench.service().snapshot().apps, None);
    bench.engine(|engine| {
        let ended = |id| json!({ "id": format!("old-{id}"), "processId": id + 100, "processName": "old.exe", "state": "expired", "isSystemSound": false });
        engine.apps[0]["audioSessions"].as_array_mut().unwrap().extend((0..5000).map(ended));
    });
    let shown = bench.with_apps();
    assert_eq!(shown.apps.as_ref().unwrap().len(), 2, "ended ones are gone");
    bench.engine(|engine| engine.apps_fail = Some("Sonar's answer is too large."));
    bench.service().refresh();
    bench.until("failed", |_| bench.service().watch_apps().apps_problem.is_some());
    let shown = bench.service().snapshot();
    assert_eq!((shown.state, &shown.apps), (SonarState::Connected, &None));
    assert!(shown.apps_problem.as_ref().unwrap().message().ends_with("Restart SteelSeries GG to see apps here again."));
    bench.service().set_device(ChannelId::Game, "{speakers}").wait().unwrap();
    bench.engine(|engine| engine.apps_fail = None);
    bench.with_apps();
    assert_eq!(bench.service().snapshot().apps_problem, None);
}

#[test]
fn an_app_goes_to_a_channel_while_its_session_lives() {
    let bench = Bench::new();
    let service = bench.service();
    let app = bench.with_apps().apps.as_ref().unwrap()[0].clone();
    assert_eq!(service.route_app(&app, ChannelId::Media).wait().unwrap(), SonarRoute::Playing);
    assert_eq!(bench.engine(|engine| engine.changes.last().cloned()).unwrap(), "AudioDeviceRouting/render/virtual-2/42");
    bench.engine(|engine| engine.apps_stay = true);
    assert_eq!(service.route_app(&app, ChannelId::Aux).wait().unwrap(), SonarRoute::Saved);
    bench.engine(|engine| engine.ignores = true);
    assert_eq!(service.route_app(&app, ChannelId::Chat).wait().unwrap(), SonarRoute::NotConfirmed);
    let sent = bench.engine(|engine| engine.changes.len());
    for wrong in [ChannelId::Mic, ChannelId::Master] {
        assert_eq!(service.route_app(&app, wrong).wait().unwrap_err().message(), "The selected audio channel is unavailable.");
    }
    // The process id now belongs to another app.
    bench.engine(|engine| engine.apps[0]["audioSessions"][0]["id"] = "someone-else".into());
    assert!(service.route_app(&app, ChannelId::Game).wait().unwrap_err().message().starts_with("This audio session ended"));
    assert_eq!(bench.engine(|engine| engine.changes.len()), sent);
}

#[test]
fn a_shortcut_works_before_the_page_was_ever_opened() {
    let bench = Bench::with(
        |_| {},
        |folder| std::fs::write(folder.join("preferences.json"), r#"{"Shortcuts":true,"Favorite2":"{speakers}"}"#).unwrap(),
    );
    bench.service().use_favorite(0).wait().unwrap();
    assert!(bench.engine(|engine| engine.asked.is_empty()), "no favorite, nothing to do");
    bench.service().use_favorite(1).wait().unwrap();
    assert_eq!(bench.engine(|engine| engine.output(3).to_owned()), "{speakers}");
}

fn automatic(bench: &Bench, priority: &[&str]) -> Result<()> {
    let mut wanted = bench.service().snapshot().automatic.clone();
    wanted.enabled = true;
    wanted.priority = priority.iter().map(|id| (*id).to_owned()).collect();
    bench.service().save_automatic(wanted).wait()
}

#[test]
fn a_better_device_takes_over_and_gives_back() {
    let bench = Bench::with(|engine| engine.set_active("{speakers}", false), |_| {});
    bench.connected();
    automatic(&bench, &["{speakers}", "{phones}"]).unwrap();
    assert_eq!(bench.service().snapshot().automatic_status, "Configured linked output priorities are enabled.");
    bench.engine(|engine| engine.set_active("{speakers}", true));
    let shown = bench.until("switched", |sonar| sonar.automatic_status == "Linked output confirmed · Preferred");
    assert_eq!(shown.now.as_ref().unwrap().linked_output(), Some("{speakers}"));
    assert_eq!(shown.automatic.manual, None, "its own switch isn't someone's choice");
    bench.engine(|engine| engine.set_active("{speakers}", false));
    bench.until("gave back", |sonar| sonar.automatic_status == "Linked output confirmed · Fallback");
    assert_eq!(bench.engine(|engine| engine.output(0).to_owned()), "{phones}");
    assert_eq!(bench.saved_policy()["LastObservedEndpointId"], "{phones}");
}

#[test]
fn automatic_switching_starts_only_when_it_can_work() {
    let bench = Bench::new();
    let refused = |priority: &[&str]| automatic(&bench, priority).unwrap_err().message().to_owned();
    assert_eq!(refused(&[]), "Choose at least one device with Use enabled and Exclude disabled.");
    bench.engine(|engine| engine.fallback = true);
    assert!(refused(&["{phones}"]).starts_with("Sonar's own device fallback is on."));
    bench.engine(|engine| {
        engine.fallback = false;
        engine.play_on(Some("chat"), "{speakers}");
    });
    assert!(refused(&["{phones}"]).starts_with("The playback channels use different outputs."));
    bench.engine(|engine| engine.running = false);
    assert_eq!(refused(&["{phones}"]), "Connect to Sonar before enabling automatic selection.");
    assert!(!bench.service().snapshot().automatic.enabled);
    assert!(bench.engine(|engine| engine.changes.is_empty()));
}

#[test]
fn an_unconfirmed_automatic_switch_stops_itself() {
    let bench = Bench::with(|engine| engine.set_active("{speakers}", false), |_| {});
    bench.connected();
    automatic(&bench, &["{speakers}", "{phones}"]).unwrap();
    bench.engine(|engine| {
        engine.ignores = true;
        engine.set_active("{speakers}", true);
    });
    let shown = bench.until("stopped", |sonar| !sonar.automatic.enabled);
    assert!(shown.automatic_status.starts_with("Automatic output change was not confirmed:"));
    assert_eq!(bench.saved_policy()["Enabled"], false);
}

#[test]
fn a_choice_made_elsewhere_wins_over_the_list() {
    let mut engine = Engine::new();
    let mut settings = AutomaticOutput::default();
    settings.enabled = true;
    settings.priority = vec!["{phones}".to_owned(), "{speakers}".to_owned()];
    let mut automatic = Automatic::new(settings);
    assert!(automatic.observe(&engine.snapshot().unwrap(), true));
    assert!(!automatic.observe(&engine.snapshot().unwrap(), true), "nothing new, nothing to save");
    assert_eq!(automatic.decide(&engine.snapshot().unwrap(), true), None);
    engine.play_on(None, "{speakers}");
    let now = engine.snapshot().unwrap();
    automatic.observe(&now, true);
    assert_eq!(automatic.settings.manual.as_deref(), Some("{speakers}"));
    assert_eq!(automatic.decide(&now, true), None);
    // The chosen device goes away: the list steps in, and the choice is remembered.
    engine.set_active("{speakers}", false);
    let now = engine.snapshot().unwrap();
    assert_eq!(automatic.decide(&now, true), Some(("{phones}".to_owned(), OutputReason::Fallback)));
    automatic.expected = Some("{phones}".to_owned());
    engine.play_on(None, "{phones}");
    automatic.observe(&engine.snapshot().unwrap(), true);
    assert_eq!((automatic.settings.manual.as_deref(), &automatic.expected), (Some("{speakers}"), &None));
}

#[test]
fn split_channels_pause_the_list_until_they_are_together_again() {
    let mut engine = Engine::new();
    let mut settings = AutomaticOutput::default();
    settings.enabled = true;
    settings.priority = vec!["{speakers}".to_owned()];
    settings.excluded = vec!["{phones}".to_owned()];
    let mut automatic = Automatic::new(settings);
    engine.play_on(None, "{speakers}");
    automatic.observe(&engine.snapshot().unwrap(), true);
    engine.play_on(Some("chat"), "{phones}");
    let now = engine.snapshot().unwrap();
    automatic.observe(&now, true);
    assert_eq!(automatic.decide(&now, true), None);
    assert_eq!(automatic.status, "Automatic output selection paused: the playback channels use different outputs.");
    engine.play_on(None, "{speakers}");
    automatic.observe(&engine.snapshot().unwrap(), true);
    assert!(!automatic.settings.on_hold);
    // An excluded device chosen by hand keeps it paused.
    engine.play_on(None, "{phones}");
    let now = engine.snapshot().unwrap();
    automatic.observe(&now, true);
    assert_eq!(automatic.decide(&now, true), None);
    assert!(automatic.settings.on_hold);
    assert_eq!(automatic.status, "Automatic output selection paused for an independent or excluded selection.");
}

#[test]
fn closing_does_not_wait_for_queued_changes() {
    let mut bench = Bench::new();
    let waiting: Vec<_> = (0..20).map(|step| bench.service().set_muted(ChannelId::Game, step % 2 == 0)).collect();
    let started = Instant::now();
    bench.service = None;
    assert!(started.elapsed() < Duration::from_secs(2));
    // Every one is answered, done or not.
    for answer in waiting {
        let _ = answer.wait();
    }
}
