//! The Audio page with a pretend sound card: no test changes a device or an app on this PC.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use egui::accesskit::Role;
use egui::{Key, vec2};
use egui_kittest::kittest::{NodeT, Queryable};
use soltex_audio::backend::{
    CoreAudio, Events, Found, FoundDevice, Level, Meter, Process, SessionHandle, SessionIdentity, SessionLevel, SessionState,
};
use soltex_audio::devices::{DeviceState, Direction, Role as For};
use soltex_audio::routing::{AppPolicies, AppPolicy};
use soltex_audio::sonar::{SonarApi, SonarPc, pretend};
use soltex_audio::{Audio, AudioService, Error, Result, SonarService, Time};

use crate::app::App;
use crate::hub::{Event, lock};
use crate::settings::Destination;
use crate::shell_tests::{Window, still, window};

/// The devices and apps of a made-up PC.
#[derive(Default)]
pub struct Pc {
    outputs: Vec<(&'static str, &'static str)>,
    pub inputs: Vec<(&'static str, &'static str)>,
    pub defaults: HashMap<Direction, String>,
    levels: HashMap<String, Level>,
    apps: Vec<(u32, &'static str, SessionLevel)>,
    /// Where an app was sent. Missing is the Windows default.
    routes: HashMap<(u32, For), String>,
    refuses: bool,
}

pub type Shared = Arc<Mutex<Pc>>;

struct Card(Shared);
struct Needle;
struct Apps(Shared);
struct OneApp(Shared, u32);
struct Playing(Shared, u32);
struct NoSonar;

impl CoreAudio for Card {
    fn listen(&mut self, _: &Arc<Events>) -> Result<()> {
        Ok(())
    }
    fn devices(&mut self, direction: Direction) -> Result<Found> {
        let pc = lock(&self.0);
        let list = if direction == Direction::Output { &pc.outputs } else { &pc.inputs };
        let bus = Some("USB".to_owned());
        let device = |(id, name): &(&str, &str)| FoundDevice {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            state: DeviceState::Active,
            bus: bus.clone(),
            form: None,
        };
        Ok(Found { devices: list.iter().map(device).collect(), ..Found::default() })
    }
    fn default_device(&mut self, direction: Direction, _: For) -> Result<Option<String>> {
        Ok(lock(&self.0).defaults.get(&direction).cloned())
    }
    fn set_default_device(&mut self, id: &str, _: For) -> Result<()> {
        let mut pc = lock(&self.0);
        if pc.refuses {
            return Err(Error::new("Windows refused to switch."));
        }
        let direction = if pc.outputs.iter().any(|(output, _)| *output == id) { Direction::Output } else { Direction::Input };
        pc.defaults.insert(direction, id.to_owned());
        Ok(())
    }
    fn level(&mut self, id: &str) -> Result<Level> {
        Ok(lock(&self.0).levels.get(id).copied().unwrap_or(Level { volume: 0.5, muted: false }))
    }
    fn set_volume(&mut self, id: &str, volume: f32) -> Result<()> {
        lock(&self.0).levels.entry(id.to_owned()).or_insert(Level { volume, muted: false }).volume = volume;
        Ok(())
    }
    fn set_muted(&mut self, id: &str, muted: bool) -> Result<()> {
        lock(&self.0).levels.entry(id.to_owned()).or_insert(Level { volume: 0.5, muted }).muted = muted;
        Ok(())
    }
    fn watch_levels(&mut self, _: &[&str]) {}
    fn open_meter(&mut self, _: &str) -> Result<Box<dyn Meter>> {
        Ok(Box::new(Needle))
    }
    fn sessions(&mut self, device_id: &str, _: usize) -> Result<(Vec<Box<dyn SessionHandle>>, bool)> {
        let pc = lock(&self.0);
        let default = pc.defaults.get(&Direction::Output).cloned().unwrap_or_default();
        let here = |id: &u32| match pc.routes.get(&(*id, For::Multimedia)) {
            Some(raw) => raw.contains(device_id),
            None => default == device_id,
        };
        let list = pc.apps.iter().filter(|(id, ..)| here(id));
        Ok((list.map(|(id, ..)| Box::new(Playing(Arc::clone(&self.0), *id)) as Box<dyn SessionHandle>).collect(), false))
    }
    fn process(&mut self, id: u32) -> Option<Process> {
        let pc = lock(&self.0);
        let (_, name, _) = pc.apps.iter().find(|(app, ..)| *app == id)?;
        Some(Process { started: 100 + u64::from(id), path: Some(format!(r"C:\Apps\{name}.exe")), description: Some((*name).to_owned()) })
    }
}

impl Meter for Needle {
    fn peak(&mut self) -> Result<f32> {
        Ok(0.2)
    }
}

impl Playing {
    fn change(&self, change: impl FnOnce(&mut SessionLevel)) -> Result<()> {
        let mut pc = lock(&self.0);
        let app = pc.apps.iter_mut().find(|(id, ..)| *id == self.1).ok_or(Error::new("The app is gone."))?;
        change(&mut app.2);
        Ok(())
    }
}

impl SessionHandle for Playing {
    fn identity(&self) -> Result<SessionIdentity> {
        Ok(SessionIdentity {
            instance_id: format!("session-{}", self.1),
            process_id: self.1,
            single_process: true,
            is_system_sounds: false,
        })
    }
    fn display_name(&self) -> Option<String> {
        None
    }
    fn icon_path(&self) -> Option<String> {
        None
    }
    fn level(&self) -> Result<SessionLevel> {
        lock(&self.0).apps.iter().find(|(id, ..)| *id == self.1).map(|(.., level)| *level).ok_or(Error::new("The app is gone."))
    }
    fn set_volume(&self, volume: f32) -> Result<()> {
        self.change(|level| level.volume = volume)
    }
    fn set_muted(&self, muted: bool) -> Result<()> {
        self.change(|level| level.muted = muted)
    }
}

impl AppPolicies for Apps {
    fn open(&mut self, process_id: u32, _: Time, _: &str) -> Result<Box<dyn AppPolicy>> {
        Ok(Box::new(OneApp(Arc::clone(&self.0), process_id)))
    }
}

impl AppPolicy for OneApp {
    fn get(&self, direction: Direction, role: For) -> Result<Option<String>> {
        Ok(lock(&self.0).routes.get(&(self.1, role)).filter(|_| direction == Direction::Output).cloned())
    }
    fn set(&self, _: Direction, role: For, raw_device_id: Option<&str>) -> Result<()> {
        let mut pc = lock(&self.0);
        match raw_device_id {
            Some(id) => _ = pc.routes.insert((self.1, role), id.to_owned()),
            None => _ = pc.routes.remove(&(self.1, role)),
        }
        Ok(())
    }
}

impl SonarPc for NoSonar {
    fn is_installed(&self) -> bool {
        false
    }
    fn candidates(&mut self, _: &Arc<AtomicBool>) -> Result<Vec<Box<dyn SonarApi>>> {
        Ok(Vec::new())
    }
}

pub fn plugged_in() -> Pc {
    let playing = |volume| SessionLevel { state: SessionState::Active, volume, muted: false, peak: Some(0.1) };
    Pc {
        outputs: vec![
            ("speakers", "Speakers (Desk Audio)"),
            ("headphones", "Headphones (Wireless Headset)"),
            ("monitor", "27-inch Monitor (HDMI Audio)"),
        ],
        inputs: vec![("interface", "Microphone (Studio Interface)"), ("camera", "Microphone (Webcam)")],
        defaults: [(Direction::Output, "speakers".to_owned()), (Direction::Input, "interface".to_owned())].into(),
        apps: vec![(11, "Music", playing(0.8)), (12, "Browser", playing(1.0))],
        ..Pc::default()
    }
}

pub fn connect(app: &App, pc: &Shared, folder: &Path) {
    connect_with(app, pc, folder, Box::new(NoSonar));
}

pub fn connect_with(app: &App, pc: &Shared, folder: &Path, sonar: Box<dyn SonarPc>) {
    let hub = Arc::clone(&app.hub);
    let changed: soltex_audio::Changed = Arc::new(move || hub.send(Event::Refresh));
    let (card, apps) = (Arc::clone(pc), Arc::clone(pc));
    let audio = AudioService::with_backends(
        Box::new(move || Ok(Box::new(Card(Arc::clone(&card))))),
        Box::new(move || Ok(Box::new(Apps(Arc::clone(&apps))))),
        &folder.join("AppRouting"),
        Arc::clone(&changed),
    );
    app.use_audio(Audio::from_parts(audio, SonarService::with_backend(sonar, &folder.join("Channels"), changed)));
}

fn open(size: egui::Vec2, pc: Pc) -> (Window, Shared) {
    let pc = Arc::new(Mutex::new(pc));
    let shared = Arc::clone(&pc);
    let window = window(size, still(), Some(Destination::Audio), move |app: &App| connect(app, &shared, &app.data.join("Audio")));
    (window, pc)
}

const HEADPHONES: &str = "Wireless Headset";
const SPEAKERS: &str = "Desk Audio";

fn is_chosen(window: &Window, name: &str) -> bool {
    let found = window.view.query_by_role_and_label(Role::RadioButton, name);
    found.is_some_and(|node| node.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True))
}

#[test]
fn one_click_moves_the_sound_to_the_headphones() {
    let (mut window, pc) = open(vec2(1120.0, 780.0), plugged_in());
    window.until("the devices", |w| w.has(Role::RadioButton, HEADPHONES));
    assert!(is_chosen(&window, SPEAKERS) && !is_chosen(&window, HEADPHONES));
    std::thread::sleep(std::time::Duration::from_millis(400));
    window.view.run_steps(3);
    window.shot("page-audio");
    window.click(Role::RadioButton, HEADPHONES);
    // At once, not only after Windows answered.
    assert!(is_chosen(&window, HEADPHONES));
    window.until("the switch", |_| lock(&pc).defaults[&Direction::Output] == "headphones");
    assert_eq!(lock(&pc).defaults[&Direction::Input], "interface");
    window.until("the answer", |w| is_chosen(w, HEADPHONES));

    window.click(Role::RadioButton, "Webcam");
    window.until("the microphone", |_| lock(&pc).defaults[&Direction::Input] == "camera");
}

#[test]
fn a_refused_switch_goes_back_and_says_why() {
    let (mut window, _) = open(vec2(1120.0, 780.0), Pc { refuses: true, ..plugged_in() });
    window.until("the devices", |w| w.has(Role::RadioButton, HEADPHONES));
    window.click(Role::RadioButton, HEADPHONES);
    window.until("the refusal", |w| !w.app.events().is_empty());
    window.view.run_steps(2);
    assert!(is_chosen(&window, SPEAKERS) && !is_chosen(&window, HEADPHONES));
}

#[test]
fn volume_and_mute_act_on_the_chosen_device() {
    let (mut window, pc) = open(vec2(1120.0, 780.0), plugged_in());
    window.until("the devices", |w| w.has(Role::RadioButton, HEADPHONES));
    window.view.get_by_role_and_label(Role::Slider, "Volume").focus();
    window.view.run_steps(2);
    window.view.key_press(Key::ArrowRight);
    window.until("the volume", |_| lock(&pc).levels.get("speakers").is_some_and(|level| (level.volume - 0.51).abs() < 0.001));
    window.click(Role::Button, "Mute sound");
    window.until("the mute", |_| lock(&pc).levels["speakers"].muted);
    window.until("the button", |w| w.has(Role::Button, "Unmute sound"));
    assert!(!lock(&pc).levels.contains_key("interface"), "the microphone stays as it is");
}

#[test]
fn an_app_gets_its_own_volume_and_output() {
    let (mut window, pc) = open(vec2(1120.0, 780.0), plugged_in());
    window.click(Role::Tab, "Apps");
    window.until("the apps", |w| w.has(Role::Slider, "Music volume"));
    window.shot("page-audio-apps");
    window.click(Role::Button, "Mute Music");
    window.until("the mute", |_| lock(&pc).apps[0].2.muted && !lock(&pc).apps[1].2.muted);

    window.click(Role::ComboBox, "Where Music plays");
    window.click(Role::ListBoxOption, HEADPHONES);
    window.until("the new output", |_| lock(&pc).routes.get(&(11, For::Communications)).is_some_and(|id| id.contains("headphones")));
    window.until("the message", |w| w.has(Role::Button, "Undo"));
    assert!(window.app.events()[0].text.starts_with("Music "), "{}", window.app.events()[0].text);
    window.click(Role::Button, "Undo");
    window.until("the undo", |_| lock(&pc).routes.is_empty());
}

#[test]
fn search_opens_the_right_tab_and_narrow_windows_fit() {
    let (mut narrow, _) = open(vec2(460.0, 640.0), plugged_in());
    narrow.until("the devices", |w| w.has(Role::RadioButton, HEADPHONES));
    narrow.shot("page-audio-narrow");
    narrow.view.key_press_modifiers(egui::Modifiers::COMMAND, Key::K);
    narrow.view.run();
    narrow.view.event(egui::Event::Text("volume of one app".to_owned()));
    narrow.view.run();
    narrow.keys(&[Key::Enter]);
    narrow.until("the apps", |w| w.has(Role::Slider, "Music volume"));
    narrow.shot("page-audio-apps-narrow");

    let (mut empty, _) = open(vec2(1120.0, 780.0), Pc::default());
    empty.until("nothing", |w| w.view.query_by_label("No headphones or speakers are connected.").is_some());
    empty.shot("page-audio-empty");
}

#[test]
fn sonar_is_set_from_its_own_tab() {
    let sonar = Arc::new(Mutex::new(pretend::Engine::default()));
    let (pc, engine) = (Arc::new(Mutex::new(plugged_in())), Arc::clone(&sonar));
    let mut window = window(vec2(1120.0, 1300.0), still(), Some(Destination::Audio), move |app: &App| {
        connect_with(app, &pc, &app.data.join("Audio"), Box::new(pretend::Pc(engine)));
    });
    window.until("the tab", |w| w.has(Role::Tab, "Sonar"));
    window.click(Role::Tab, "Sonar");
    window.until("the channels", |w| w.has(Role::Slider, "Sonar Game volume"));
    window.shot("page-audio-sonar");
    // Linked: one choice moves all four.
    window.click(Role::ComboBox, "Sonar plays on");
    window.click(Role::ListBoxOption, "USB Speaker");
    window.until("the output", |_| (0..4).all(|bus| lock(&sonar).output(bus) == "{speakers}"));
    assert_eq!(lock(&sonar).output(4), "{mic}");

    window.click(Role::Button, "Mute Sonar Chat");
    window.until("the mute", |w| {
        w.has(Role::Button, "Unmute Sonar Chat") && lock(&sonar).changes.iter().any(|c| c.contains("chatRender/Mute"))
    });

    window.click(Role::Switch, super::sonar::LINKED);
    window.until("a device of its own", |w| w.has(Role::ComboBox, "Where Media plays"));
    window.click(Role::ComboBox, "Where Media plays");
    window.click(Role::ListBoxOption, "Studio 5");
    window.until("one channel", |_| lock(&sonar).output(2) == "{phones}" && lock(&sonar).output(0) == "{speakers}");

    window.click(Role::Button, "Open Apps in Sonar");
    window.until("the apps", |w| w.has(Role::ComboBox, "Channel of Example"));
    window.click(Role::ComboBox, "Channel of Example");
    window.click(Role::ListBoxOption, "Media");
    window.until("the move", |_| lock(&sonar).apps[0]["deviceId"] == "virtual-2");
    window.click(Role::Button, &format!("Open {}", super::sonar::FAVORITES));
    window.click(Role::Button, &format!("Open {}", super::sonar::AUTOMATIC));
    window.shot("page-audio-sonar-open");
}

#[test]
fn sonar_that_is_not_running_says_what_to_do() {
    let sonar = Arc::new(Mutex::new(pretend::Engine::default()));
    lock(&sonar).running = false;
    let (pc, engine) = (Arc::new(Mutex::new(plugged_in())), Arc::clone(&sonar));
    let mut window = window(vec2(460.0, 900.0), still(), Some(Destination::Audio), move |app: &App| {
        connect_with(app, &pc, &app.data.join("Audio"), Box::new(pretend::Pc(engine)));
    });
    window.until("the tab", |w| w.has(Role::Tab, "Sonar"));
    window.click(Role::Tab, "Sonar");
    window.until("the advice", |w| w.has(Role::Button, "Try again"));
    window.shot("page-audio-sonar-off");
    lock(&sonar).running = true;
    window.click(Role::Button, "Try again");
    window.until("the channels", |w| w.has(Role::Slider, "Sonar Game volume"));
    window.shot("page-audio-sonar-narrow");
}
