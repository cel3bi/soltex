use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use super::*;
use crate::backend::{Found, FoundDevice, Level, Process, SessionHandle, SessionIdentity, SessionLevel, SessionState};
use crate::names::DeviceKind;

/// A PC with made-up devices and apps.
#[derive(Default)]
pub(crate) struct Pc {
    pub(crate) devices: Vec<(Direction, FoundDevice)>,
    pub(crate) levels: HashMap<String, Level>,
    pub(crate) defaults: HashMap<(Direction, Role), String>,
    refuse_role: Option<Role>,
    ignore_changes: bool,
    broken: bool,
    apps: Vec<App>,
    processes: HashMap<u32, Process>,
    events: Option<Arc<Events>>,
    watched: Vec<String>,
    peaks_read: usize,
    listed: usize,
    outputs: HashMap<(Direction, Role), String>,
}

#[derive(Clone)]
struct App {
    device: String,
    identity: SessionIdentity,
    level: SessionLevel,
    name: String,
}

pub(crate) type SharedPc = Arc<Mutex<Pc>>;

struct FakeAudio(SharedPc);
struct FakeMeter(SharedPc);
struct FakeSession(SharedPc, usize);
struct FakePolicies(SharedPc);

impl CoreAudio for FakeAudio {
    fn listen(&mut self, events: &Arc<Events>) -> Result<()> {
        lock(&self.0).events = Some(events.clone());
        Ok(())
    }

    fn devices(&mut self, direction: Direction) -> Result<Found> {
        let mut pc = lock(&self.0);
        pc.listed += 1;
        if pc.broken {
            return Err(Error::new("The device list couldn't be read (0x80070005)."));
        }
        let devices = pc.devices.iter().filter(|(flow, _)| *flow == direction).map(|(_, device)| device.clone()).collect();
        Ok(Found { devices, ..Found::default() })
    }

    fn default_device(&mut self, direction: Direction, role: Role) -> Result<Option<String>> {
        Ok(lock(&self.0).defaults.get(&(direction, role)).cloned())
    }

    fn set_default_device(&mut self, id: &str, role: Role) -> Result<()> {
        let mut pc = lock(&self.0);
        if pc.refuse_role == Some(role) {
            return Err(Error::new("Windows did not switch the device (0x80070005)."));
        }
        let direction = pc.devices.iter().find(|(_, device)| device.id == id).unwrap().0;
        if !pc.ignore_changes {
            pc.defaults.insert((direction, role), id.to_owned());
        }
        Ok(())
    }

    fn level(&mut self, id: &str) -> Result<Level> {
        lock(&self.0).levels.get(id).copied().ok_or_else(|| Error::new("no volume"))
    }

    fn set_volume(&mut self, id: &str, volume: f32) -> Result<()> {
        let mut pc = lock(&self.0);
        if !pc.ignore_changes {
            pc.levels.get_mut(id).unwrap().volume = volume;
        }
        Ok(())
    }

    fn set_muted(&mut self, id: &str, muted: bool) -> Result<()> {
        lock(&self.0).levels.get_mut(id).unwrap().muted = muted;
        Ok(())
    }

    fn watch_levels(&mut self, ids: &[&str]) {
        lock(&self.0).watched = ids.iter().map(|id| (*id).to_owned()).collect();
    }

    fn open_meter(&mut self, _id: &str) -> Result<Box<dyn Meter>> {
        Ok(Box::new(FakeMeter(self.0.clone())))
    }

    fn sessions(&mut self, device_id: &str, most: usize) -> Result<(Vec<Box<dyn SessionHandle>>, bool)> {
        let pc = lock(&self.0);
        let here = pc.apps.iter().enumerate().filter(|(_, app)| app.device == device_id).take(most);
        Ok((here.map(|(index, _)| Box::new(FakeSession(self.0.clone(), index)) as Box<dyn SessionHandle>).collect(), false))
    }

    fn process(&mut self, id: u32) -> Option<Process> {
        lock(&self.0).processes.get(&id).cloned()
    }
}

impl Meter for FakeMeter {
    fn peak(&mut self) -> Result<f32> {
        lock(&self.0).peaks_read += 1;
        Ok(0.5)
    }
}

impl SessionHandle for FakeSession {
    fn identity(&self) -> Result<SessionIdentity> {
        Ok(lock(&self.0).apps[self.1].identity.clone())
    }

    fn display_name(&self) -> Option<String> {
        Some(lock(&self.0).apps[self.1].name.clone())
    }

    fn icon_path(&self) -> Option<String> {
        None
    }

    fn level(&self) -> Result<SessionLevel> {
        Ok(lock(&self.0).apps[self.1].level)
    }

    fn set_volume(&self, volume: f32) -> Result<()> {
        lock(&self.0).apps[self.1].level.volume = volume;
        Ok(())
    }

    fn set_muted(&self, muted: bool) -> Result<()> {
        lock(&self.0).apps[self.1].level.muted = muted;
        Ok(())
    }
}

impl AppPolicies for FakePolicies {
    fn open(&mut self, _: u32, _: Time, _: &str) -> Result<Box<dyn AppPolicy>> {
        Ok(Box::new(Self(self.0.clone())))
    }
}

impl AppPolicy for FakePolicies {
    fn get(&self, direction: Direction, role: Role) -> Result<Option<String>> {
        Ok(lock(&self.0).outputs.get(&(direction, role)).cloned())
    }

    fn set(&self, direction: Direction, role: Role, raw_device_id: Option<&str>) -> Result<()> {
        let mut pc = lock(&self.0);
        match raw_device_id {
            Some(id) => pc.outputs.insert((direction, role), id.to_owned()),
            None => pc.outputs.remove(&(direction, role)),
        };
        Ok(())
    }
}

pub(crate) fn pc() -> SharedPc {
    let mut pc = Pc::default();
    let mut add = |id: &str, name: &str, direction, state| {
        let device = FoundDevice { id: id.into(), name: name.into(), state, ..FoundDevice::default() };
        pc.devices.push((direction, device));
        pc.levels.insert(id.into(), Level { volume: 0.5, muted: false });
    };
    add("phones", "Headphones (Studio 5)", Direction::Output, DeviceState::Active);
    add("speakers", "Speakers (Desk Audio)", Direction::Output, DeviceState::Active);
    add("old", "Headphones (Old)", Direction::Output, DeviceState::NotPresent);
    add("mic", "Microphone (Studio 5)", Direction::Input, DeviceState::Active);
    for role in Role::ALL {
        pc.defaults.insert((Direction::Output, role), "speakers".into());
        pc.defaults.insert((Direction::Input, role), "mic".into());
    }
    let identity = |instance: &str, process_id| SessionIdentity {
        instance_id: instance.into(),
        process_id,
        single_process: true,
        is_system_sounds: false,
    };
    let level = SessionLevel { state: SessionState::Active, volume: 1.0, muted: false, peak: Some(0.2) };
    pc.apps.push(App { device: "speakers".into(), identity: identity("player", 40), level, name: String::new() });
    let system = SessionIdentity { is_system_sounds: true, ..identity("system", 0) };
    pc.apps.push(App { device: "speakers".into(), identity: system, level, name: "@%SystemRoot%\\System32\\AudioSrv.Dll,-202".into() });
    let player = Process { started: 77, path: Some(r"D:\Applications\player.exe".into()), description: Some("Music Player".into()) };
    pc.processes.insert(40, player);
    Arc::new(Mutex::new(pc))
}

struct Running {
    service: AudioService,
    pc: SharedPc,
    changes: Arc<AtomicUsize>,
    folder: std::path::PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn start(pc: SharedPc) -> Running {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let folder = std::env::temp_dir().join(format!("soltex-audio-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let changes = Arc::new(AtomicUsize::new(0));
    let changed: Changed = {
        let changes = changes.clone();
        Arc::new(move || {
            changes.fetch_add(1, Ordering::Relaxed);
        })
    };
    let service = service(&pc, &folder, changed);
    Running { service, pc, changes, folder }
}

/// A service for the made-up PC that has read it once.
pub(crate) fn service(pc: &SharedPc, folder: &Path, changed: Changed) -> AudioService {
    let (audio, policies) = (pc.clone(), pc.clone());
    let service = AudioService::with_backends(
        Box::new(move || Ok(Box::new(FakeAudio(audio.clone())))),
        Box::new(move || Ok(Box::new(FakePolicies(policies.clone())))),
        folder,
        changed,
    );
    until(|| service.devices().reading != Reading::Starting);
    service
}

fn until(done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "waited too long");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn devices_are_read_with_names_kinds_defaults_and_volumes() {
    let running = start(pc());
    let devices = running.service.devices();
    assert_eq!((devices.reading, devices.list.len()), (Reading::Current, 4));
    let speakers = devices.find("SPEAKERS").unwrap();
    assert!(speakers.is_default && speakers.is_default_for_calls);
    assert_eq!((speakers.name.as_str(), speakers.volume, speakers.muted), ("Desk Audio", Some(0.5), Some(false)));
    let phones = devices.find("phones").unwrap();
    assert_eq!((phones.kind, phones.is_default), (DeviceKind::Headphones, false));
    assert_eq!(devices.find("old").unwrap().volume, None, "a device that is away has no volume to show");
    assert_eq!(devices.default_device(Direction::Input).unwrap().id, "mic");
    assert_eq!(lock(&running.pc).watched, ["phones", "speakers", "mic"]);
}

#[test]
fn a_change_in_windows_shows_up_by_itself() {
    let running = start(pc());
    let events = lock(&running.pc).events.clone().unwrap();
    lock(&running.pc).levels.insert("mic".into(), Level { volume: 0.25, muted: true });
    let before = running.changes.load(Ordering::Relaxed);
    events.level_changed("mic");
    until(|| running.service.devices().find("mic").unwrap().muted == Some(true));
    assert!(running.changes.load(Ordering::Relaxed) > before);

    lock(&running.pc).devices[2].1.state = DeviceState::Active;
    let listed = lock(&running.pc).listed;
    for _ in 0..50 {
        events.device_reconnected("old");
        events.devices_changed();
    }
    until(|| running.service.devices().find("old").unwrap().is_active());
    std::thread::sleep(SETTLE * 3);
    assert!(lock(&running.pc).listed - listed <= 8, "a burst of notifications is read together");
}

#[test]
fn choosing_a_default_switches_every_role_or_only_calls() {
    let running = start(pc());
    running.service.set_default("phones", DefaultFor::Calls).wait().unwrap();
    let devices = running.service.devices();
    assert_eq!(devices.default_for_calls(Direction::Output).unwrap().id, "phones");
    assert_eq!(devices.default_device(Direction::Output).unwrap().id, "speakers");
    running.service.set_default("phones", DefaultFor::Everything).wait().unwrap();
    assert!(Role::ALL.iter().all(|role| running.service.devices().output_defaults.get(*role) == Some("phones")));
    assert_eq!(running.service.devices().input_defaults.main(), Some("mic"));
    let missing = running.service.set_default("old", DefaultFor::Everything).wait();
    assert_eq!(missing.unwrap_err().message(), "That device isn't connected right now.");
}

#[test]
fn a_half_done_switch_is_put_back() {
    let running = start(pc());
    lock(&running.pc).refuse_role = Some(Role::Communications);
    assert!(running.service.set_default("phones", DefaultFor::Everything).wait().is_err());
    assert!(Role::ALL.iter().all(|role| running.service.devices().output_defaults.get(*role) == Some("speakers")));
    let mut pc = lock(&running.pc);
    pc.refuse_role = None;
    pc.ignore_changes = true;
    drop(pc);
    let ignored = running.service.set_default("phones", DefaultFor::Everything).wait();
    assert_eq!(ignored.unwrap_err().message(), "Windows accepted the change but still reports another default.");
}

#[test]
fn volume_and_mute_change_one_device_and_are_confirmed() {
    let running = start(pc());
    running.service.set_volume("phones", 0.8).wait().unwrap();
    running.service.set_muted("phones", true).wait().unwrap();
    let devices = running.service.devices();
    let phones = devices.find("phones").unwrap();
    assert_eq!((phones.volume, phones.muted), (Some(0.8), Some(true)));
    assert_eq!(devices.find("mic").unwrap().volume, Some(0.5), "the microphone keeps its volume");
    for wrong in [f32::NAN, f32::INFINITY, -0.001, 1.001] {
        assert!(running.service.set_volume("phones", wrong).wait().is_err());
    }
    for (id, reason) in [("", "Select an endpoint"), ("gone", "no longer present"), ("old", "not active")] {
        assert!(running.service.set_volume(id, 0.5).wait().unwrap_err().message().contains(reason), "{id}");
    }
    lock(&running.pc).ignore_changes = true;
    assert!(running.service.set_volume("phones", 0.1).wait().unwrap_err().message().contains("did not confirm"));
}

#[test]
fn a_dragged_slider_ends_on_its_last_value_without_errors() {
    let running = start(pc());
    let answers: Vec<_> = (0..=100).map(|step| running.service.set_volume("phones", step as f32 / 100.0)).collect();
    for answer in answers {
        answer.wait().unwrap();
    }
    assert_eq!(running.service.devices().find("phones").unwrap().volume, Some(1.0));
}

#[test]
fn levels_are_measured_only_while_someone_asks() {
    let running = start(pc());
    assert_eq!(lock(&running.pc).peaks_read, 0);
    until(|| running.service.peak("phones") == Some(0.5));
    assert_eq!(running.service.peak("old"), None);
    std::thread::sleep(METER_INTEREST + METER_PERIOD * 4);
    let quiet = lock(&running.pc).peaks_read;
    std::thread::sleep(METER_PERIOD * 4);
    assert_eq!(lock(&running.pc).peaks_read, quiet);
}

#[test]
fn apps_have_names_volumes_and_an_output() {
    let running = start(pc());
    until(|| running.service.sessions().reading == Reading::Current);
    let sessions = running.service.sessions();
    let player = sessions.all().find(|session| session.key.process_id == 40).unwrap();
    assert_eq!((player.name.as_str(), &player.output, player.can_route()), ("Music Player", &AppOutput::WindowsDefault, true));
    assert_eq!(player.icon_path.as_deref(), Some(r"D:\Applications\player.exe"));
    let system = sessions.all().find(|session| session.is_system_sounds).unwrap();
    assert_eq!((system.name.as_str(), system.can_control), ("System sounds", false));

    running.service.set_session_volume(&player.key, 0.3).wait().unwrap();
    running.service.set_session_muted(&player.key, true).wait().unwrap();
    until(|| running.service.sessions().find(&player.key).is_some_and(|now| now.volume == Some(0.3) && now.muted));
    assert!(running.service.set_session_volume(&system.key, 0.3).wait().is_err());
    assert!(running.service.set_session_volume(&player.key, f32::NAN).wait().is_err());

    // Another program now has that process id.
    lock(&running.pc).processes.get_mut(&40).unwrap().started = 78;
    assert!(running.service.set_session_volume(&player.key, 0.9).wait().is_err());
    assert_eq!(lock(&running.pc).apps[0].level.volume, 0.3);
}

#[test]
fn an_app_is_sent_to_an_output_and_back() {
    let running = start(pc());
    until(|| running.service.sessions().reading == Reading::Current);
    let player = running.service.sessions().all().find(|session| session.can_route()).unwrap().clone();
    let outcome = running.service.route(&player, Some("phones")).wait().unwrap();
    assert!(outcome.done, "{outcome:?}");
    until(|| running.service.sessions().find(&player.key).is_some_and(|now| now.output == AppOutput::Device("phones".into())));
    let saved = running.service.saved_outputs().find(r"D:\Applications\player.exe", Direction::Output).unwrap().unwrap();
    assert_eq!(saved.endpoint_id.as_deref(), Some("phones"));
    let undone = running.service.undo_route(&outcome.undo.unwrap(), &player).wait().unwrap();
    assert!(undone.done, "{undone:?}");
    until(|| running.service.sessions().find(&player.key).is_some_and(|now| now.output == AppOutput::WindowsDefault));
    assert_eq!(running.service.route_history().wait().unwrap().len(), 1);
}

#[test]
fn a_pc_without_working_audio_says_so_and_changes_nothing() {
    let running = {
        let pc = pc();
        lock(&pc).broken = true;
        start(pc)
    };
    let devices = running.service.devices();
    assert_eq!((devices.reading, devices.list.is_empty()), (Reading::Unavailable, true));
    assert!(!devices.problems.is_empty());
    assert!(running.service.set_default("phones", DefaultFor::Everything).wait().is_err());
    lock(&running.pc).broken = false;
    running.service.refresh();
    until(|| running.service.devices().reading == Reading::Current);

    let failed = AudioService::with_backends(
        Box::new(|| Err(Error::new("Windows audio is unavailable (0x80040154)."))),
        Box::new(|| Err(Error::new("no"))),
        &running.folder,
        Arc::new(|| {}),
    );
    until(|| failed.devices().reading == Reading::Unavailable);
    assert_eq!(failed.set_volume("phones", 0.5).wait().unwrap_err().message(), "Windows audio is unavailable (0x80040154).");
    until(|| failed.sessions().reading == Reading::Unavailable);
}

#[test]
fn closing_finishes_the_last_change() {
    let mut running = start(pc());
    let answer = running.service.set_volume("phones", 0.7);
    running.service = AudioService::with_backends(
        Box::new(|| Err(Error::new("unused"))),
        Box::new(|| Err(Error::new("unused"))),
        &running.folder.clone(),
        Arc::new(|| {}),
    );
    answer.wait().unwrap();
    assert_eq!(lock(&running.pc).levels["phones"].volume, 0.7);
}
