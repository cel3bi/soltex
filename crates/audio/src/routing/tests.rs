use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::backend::SessionState;
use crate::devices::{Device, DeviceState};
use crate::names::Hardware;
use crate::sessions::SessionDevice;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("soltex-routing-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        Self(std::env::temp_dir().join(name))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Windows {
    folder: PathBuf,
    policies: Vec<Policy>,
    writes: usize,
    fail_after_write: usize,
    change_first_before_failure: bool,
    lose_identity_after_first: bool,
    lost: bool,
    record_missing: bool,
}

struct FakePolicy(Rc<RefCell<Windows>>);

impl AppPolicy for FakePolicy {
    fn get(&self, direction: Direction, role: Role) -> Result<Option<String>> {
        let windows = self.0.borrow();
        if windows.lost {
            return Err(Error::new("Process identity changed."));
        }
        Ok(windows.policies.iter().find(|p| p.direction == direction && p.role == role).unwrap().raw_device_id.clone())
    }

    fn set(&self, direction: Direction, role: Role, raw_device_id: Option<&str>) -> Result<()> {
        let windows = &mut *self.0.borrow_mut();
        let journal = fs::read_dir(windows.folder.join("routing-journals")).unwrap().next().unwrap().unwrap().path();
        let journal: serde_json::Value = serde_json::from_slice(&fs::read(journal).unwrap()).unwrap();
        let recorded = journal["AttemptedRoles"].as_array().unwrap().iter().any(|tried| *tried == serde_json::to_value(role).unwrap());
        windows.record_missing |= !recorded;
        windows.policies.iter_mut().find(|p| p.direction == direction && p.role == role).unwrap().raw_device_id =
            raw_device_id.map(str::to_owned);
        windows.writes += 1;
        windows.lost |= windows.lose_identity_after_first;
        if windows.writes == windows.fail_after_write {
            if windows.change_first_before_failure {
                windows.policies[0].raw_device_id = Some("later-user-choice".into());
            }
            return Err(Error::new("Injected native failure after write."));
        }
        Ok(())
    }
}

struct Fake {
    windows: Rc<RefCell<Windows>>,
    app: Session,
    devices: Devices,
    arrives: bool,
}

impl World for Fake {
    fn devices(&mut self) -> Arc<Devices> {
        Arc::new(self.devices.clone())
    }

    fn sessions(&mut self) -> Arc<Sessions> {
        let mut session = self.app.clone();
        if self.arrives && self.windows.borrow().writes > 0 {
            session.key.device_id = "new".into();
        }
        let device = SessionDevice {
            id: session.key.device_id.clone(),
            name: "device".into(),
            is_virtual: false,
            peak: None,
            sessions: vec![session],
        };
        Arc::new(Sessions { reading: Reading::Current, devices: vec![device], problems: Vec::new() })
    }

    fn open(&mut self, _: u32, _: Time, _: &str) -> Result<Box<dyn AppPolicy>> {
        Ok(Box::new(FakePolicy(self.windows.clone())))
    }
}

fn setup() -> (Folder, Router, Fake) {
    let folder = Folder::new();
    let device = |id: &str, direction| Device::new(id, id, direction, DeviceState::Active, Hardware::default());
    let mut devices = Devices {
        reading: Reading::Current,
        list: vec![device("old", Direction::Output), device("new", Direction::Output), device("capture", Direction::Input)],
        ..Devices::default()
    };
    devices.output_defaults.multimedia = Some("old".into());
    let policy = |direction, role, raw: Option<&str>| Policy { direction, role, raw_device_id: raw.map(str::to_owned) };
    let windows = Windows {
        folder: folder.0.clone(),
        policies: vec![
            policy(Direction::Output, Role::Console, None),
            policy(Direction::Output, Role::Multimedia, Some("")),
            policy(Direction::Output, Role::Communications, Some("old-render")),
            policy(Direction::Input, Role::Console, Some("capture-console")),
            policy(Direction::Input, Role::Multimedia, None),
            policy(Direction::Input, Role::Communications, Some("")),
        ],
        ..Windows::default()
    };
    let app = Session {
        key: SessionKey {
            device_id: "old".into(),
            instance_id: "session".into(),
            process_id: 1234,
            started: Some(Time(134_000_000_000_000_001)),
        },
        name: "Test player".into(),
        executable_path: Some(r"D:\Applications\player.exe".into()),
        icon_path: None,
        state: SessionState::Active,
        volume: Some(1.0),
        muted: false,
        peak: Some(0.1),
        is_system_sounds: false,
        can_control: true,
        output: AppOutput::Unknown,
    };
    let router = Router::new(&folder.0);
    (folder, router, Fake { windows: Rc::new(RefCell::new(windows)), app, devices, arrives: false })
}

fn rule(id: Option<&str>) -> Rule {
    Rule { executable_path: r"D:\Applications\player.exe".into(), direction: Direction::Output, endpoint_id: id.map(str::to_owned) }
}

#[test]
fn requests_that_make_no_sense_never_reach_windows() {
    let (_folder, router, mut world) = setup();
    let app = world.app.clone();
    let stale = SessionKey { started: Some(Time(9)), ..app.key.clone() };
    let refused = [
        Session { is_system_sounds: true, ..app.clone() },
        Session { can_control: false, ..app.clone() },
        Session { key: stale, ..app.clone() },
        Session { state: SessionState::Expired, ..app.clone() },
        Session { executable_path: None, ..app.clone() },
    ];
    for session in refused {
        assert!(!router.route(&mut world, &session, Some("new")).done);
    }
    for target in ["missing", "capture", " "] {
        assert!(!router.route(&mut world, &app, Some(target)).done, "{target}");
    }
    world.devices.reading = Reading::Partial;
    assert!(!router.route(&mut world, &app, Some("new")).done);
    assert_eq!(world.windows.borrow().writes, 0);
}

#[test]
fn a_route_is_recorded_first_and_undone_exactly() {
    let (_folder, router, mut world) = setup();
    let (app, initial) = (world.app.clone(), world.windows.borrow().policies.clone());
    router.rules.put(rule(Some("old"))).unwrap();
    let outcome = router.route(&mut world, &app, Some("new"));
    assert!(outcome.done && !outcome.playing_there, "{outcome:?}");
    let routed = world.windows.borrow().policies.clone();
    assert!(!world.windows.borrow().record_missing);
    assert_eq!(world.windows.borrow().writes, 3);
    assert!(routed[..3].iter().all(|p| p.raw_device_id.as_deref() == Some(raw_device_id("new", Direction::Output).as_str())));
    assert_eq!(routed[3..], initial[3..], "microphone settings stay as they were");
    assert_eq!(output_of(&FakePolicy(world.windows.clone())), AppOutput::Device("new".into()));
    assert_eq!(router.rules.load().unwrap(), [rule(Some("new"))]);
    assert_eq!(router.history()[0].state, RouteState::Confirmed);

    let undone = router.undo(&mut world, &outcome.undo.unwrap(), &app);
    assert!(undone.done && undone.undo.is_none(), "{undone:?}");
    assert_eq!(world.windows.borrow().policies, initial, "never set and empty are told apart");
    assert_eq!(router.rules.load().unwrap(), [rule(Some("old"))]);
    assert_eq!(router.history()[0].state, RouteState::Restored);
}

#[test]
fn an_app_can_go_back_to_the_windows_default() {
    let (_folder, router, mut world) = setup();
    let app = world.app.clone();
    world.windows.borrow_mut().policies.iter_mut().for_each(|p| p.raw_device_id = Some("somewhere".into()));
    assert!(router.route(&mut world, &app, None).done);
    assert!(world.windows.borrow().policies[..3].iter().all(|p| p.raw_device_id.is_none()));
    assert_eq!(output_of(&FakePolicy(world.windows.clone())), AppOutput::WindowsDefault);
}

#[test]
fn sound_arriving_at_the_device_is_reported_only_when_seen() {
    let (_folder, router, mut world) = setup();
    world.arrives = true;
    let app = world.app.clone();
    assert!(router.route(&mut world, &app, Some("new")).playing_there);
}

#[test]
fn an_app_that_moved_to_the_new_device_can_be_put_back() {
    let (_folder, router, mut world) = setup();
    world.arrives = true;
    let (app, initial) = (world.app.clone(), world.windows.borrow().policies.clone());
    let outcome = router.route(&mut world, &app, Some("new"));
    assert!(outcome.playing_there);
    let undone = router.undo(&mut world, &outcome.undo.unwrap(), &app);
    assert!(undone.done, "{undone:?}");
    assert_eq!(world.windows.borrow().policies, initial);
}

#[test]
fn a_failure_half_way_puts_everything_back() {
    let (_folder, router, mut world) = setup();
    let (app, initial) = (world.app.clone(), world.windows.borrow().policies.clone());
    world.windows.borrow_mut().fail_after_write = 2;
    let outcome = router.route(&mut world, &app, Some("new"));
    assert!(!outcome.done && outcome.undo.is_some());
    assert_eq!(world.windows.borrow().policies, initial);
    assert!(router.rules.load().unwrap().is_empty());
    assert_eq!(router.history()[0].state, RouteState::ApplyFailed);
}

#[test]
fn a_newer_choice_made_elsewhere_is_kept() {
    let (_folder, router, mut world) = setup();
    let app = world.app.clone();
    {
        let mut windows = world.windows.borrow_mut();
        windows.fail_after_write = 2;
        windows.change_first_before_failure = true;
    }
    let outcome = router.route(&mut world, &app, Some("new"));
    assert!(outcome.message.contains("Console: newer policy preserved."), "{}", outcome.message);
    assert_eq!(world.windows.borrow().policies[0].raw_device_id.as_deref(), Some("later-user-choice"));
}

#[test]
fn undo_keeps_newer_choices_and_newer_rules() {
    let (_folder, router, mut world) = setup();
    let app = world.app.clone();
    let outcome = router.route(&mut world, &app, Some("new"));
    world.windows.borrow_mut().policies[0].raw_device_id = Some("newer".into());
    router.rules.put(rule(Some("later"))).unwrap();
    let undone = router.undo(&mut world, &outcome.undo.unwrap(), &app);
    assert!(!undone.done && undone.undo.is_some());
    assert_eq!(world.windows.borrow().policies[0].raw_device_id.as_deref(), Some("newer"));
    assert_eq!(router.rules.load().unwrap(), [rule(Some("later"))]);
    assert_eq!(router.history()[0].state, RouteState::RestoreConflict);
}

#[test]
fn a_process_that_ends_stops_the_change_and_keeps_the_record() {
    let (_folder, router, mut world) = setup();
    let app = world.app.clone();
    world.windows.borrow_mut().lose_identity_after_first = true;
    let outcome = router.route(&mut world, &app, Some("new"));
    assert!(!outcome.done && outcome.undo.is_some());
    assert_eq!(world.windows.borrow().writes, 1);
}

#[test]
fn undo_only_accepts_a_record_of_the_same_app() {
    let (_folder, router, mut world) = setup();
    let app = world.app.clone();
    let id = router.route(&mut world, &app, Some("new")).undo.unwrap();
    let writes = world.windows.borrow().writes;
    let other = Session { executable_path: Some(r"D:\Applications\other.exe".into()), ..app.clone() };
    assert!(router.undo(&mut world, &id, &other).message.contains("belonging to the journal's executable"));
    for id in ["..", "0123", "zz23456789012345678901234567890z"] {
        assert!(!router.undo(&mut world, &RouteId(id.into()), &app).done);
    }
    assert_eq!(world.windows.borrow().writes, writes);
}

/// Exactly as released versions write it.
const SAVED_JOURNAL: &str = r#"{
  "Version": 1,
  "Id": "0f8fad5b-d9cb-469f-a165-70867728950e",
  "CreatedAtUtc": "2026-11-11T08:09:10.1234567+00:00",
  "ExecutablePath": "D:\\Applications\\player.exe",
  "Selection": {
    "EndpointId": "old",
    "SessionInstanceId": "session",
    "ProcessId": 1234,
    "ProcessStartTimeUtc": "2026-11-11T08:00:00+00:00"
  },
  "Direction": "Render",
  "TargetEndpointId": null,
  "BeforePolicies": [
    { "Direction": "Render", "Role": "Console", "RawDeviceId": null },
    { "Direction": "Render", "Role": "Multimedia", "RawDeviceId": "" },
    { "Direction": "Render", "Role": "Communications", "RawDeviceId": "x" },
    { "Direction": "Capture", "Role": "Console", "RawDeviceId": null },
    { "Direction": "Capture", "Role": "Multimedia", "RawDeviceId": null },
    { "Direction": "Capture", "Role": "Communications", "RawDeviceId": null }
  ],
  "BeforeRule": { "ExecutablePath": "D:\\Applications\\player.exe", "Direction": "Render", "EndpointId": "old" },
  "AttemptedRoles": ["Console", "Multimedia"],
  "State": "Confirmed",
  "Notes": []
}"#;

#[test]
fn records_from_an_earlier_version_load_and_keep_their_exact_shape() {
    let (folder, router, _world) = setup();
    let journals = folder.0.join("routing-journals");
    fs::create_dir_all(&journals).unwrap();
    let name = "0f8fad5bd9cb469fa16570867728950e";
    fs::write(journals.join(format!("{name}.json")), SAVED_JOURNAL).unwrap();
    fs::write(journals.join("11111111111111111111111111111111.json"), "{ damaged").unwrap();
    fs::write(journals.join("notes.json"), "{}").unwrap();
    let history = router.history();
    assert_eq!(history.len(), 1, "one damaged record doesn't hide the others");
    assert_eq!((history[0].state, history[0].device_id.as_deref()), (RouteState::Confirmed, None));

    let id = RouteId(name.into());
    let journal = router.journals.load(&id).unwrap();
    router.journals.save(&id, &journal).unwrap();
    let written: serde_json::Value = serde_json::from_slice(&fs::read(journals.join(format!("{name}.json"))).unwrap()).unwrap();
    assert_eq!(written, serde_json::from_str::<serde_json::Value>(SAVED_JOURNAL).unwrap());
}

#[test]
fn saved_choices_survive_a_damaged_neighbour_but_not_a_damaged_file() {
    let (folder, router, mut world) = setup();
    fs::create_dir_all(&folder.0).unwrap();
    let path = folder.0.join("application-routes-v1.json");
    let good = r#"{ "ExecutablePath": "D:\\Applications\\player.exe", "Direction": "Render", "EndpointId": "new", "Later": 1 }"#;
    let odd = r#"{ "ExecutablePath": "player.exe", "Direction": "Sideways" }"#;
    fs::write(&path, format!(r#"{{ "Version": 1, "Later": true, "Rules": [{odd}, {good}] }}"#)).unwrap();
    assert_eq!(router.rules.load().unwrap(), [rule(Some("new"))]);

    fs::write(&path, "not json").unwrap();
    let app = world.app.clone();
    assert!(!router.route(&mut world, &app, Some("new")).done, "nothing is changed that couldn't be remembered");
    assert_eq!(world.windows.borrow().writes, 0);
    assert_eq!(fs::read(&path).unwrap(), b"not json");
}

#[test]
fn choices_can_be_exported_and_imported_but_only_sound_ones() {
    let (folder, router, world) = setup();
    let export = folder.0.join("export.json");
    router.rules.put(rule(Some("new"))).unwrap();
    router.rules.export(&export).unwrap();
    router.rules.remove(r"d:\applications\PLAYER.exe", Direction::Output).unwrap();
    assert!(router.rules.load().unwrap().is_empty());
    assert_eq!(router.rules.import(&export).unwrap(), 1);
    assert_eq!(router.rules.load().unwrap(), [rule(Some("new"))]);

    let upper = Rule { executable_path: r"D:\APPLICATIONS\PLAYER.EXE".into(), ..rule(None) };
    assert_eq!(router.rules.save(vec![rule(None), upper]).unwrap_err().message(), "Duplicate executable/direction rule.");
    for path in ["relative.exe", r"D:\Applications\player.txt", ""] {
        assert!(router.rules.save(vec![Rule { executable_path: path.into(), ..rule(None) }]).is_err(), "{path}");
    }
    fs::write(&export, r#"{ "Version": 2, "Rules": [] }"#).unwrap();
    assert!(router.rules.import(&export).unwrap_err().message().contains("Unsupported"));
    fs::write(&export, vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert_eq!(router.rules.import(&export).unwrap_err().message(), "Routing document exceeds 1 MiB.");
    assert_eq!(router.rules.load().unwrap(), [rule(Some("new"))]);
    assert_eq!(world.windows.borrow().writes, 0);
}

#[test]
fn device_ids_are_spelled_as_windows_wants_them() {
    let raw = raw_device_id("{0.0.0.00000000}.{id}", Direction::Output);
    assert_eq!(raw, r"\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{id}#{e6327cad-dcec-4949-ae8a-991e976a79d2}");
    assert!(raw_device_id("x", Direction::Input).ends_with("#{2eef81be-33fa-4800-9670-1cd474972c3f}"));
}
