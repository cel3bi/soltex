use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::*;
use crate::system_host::WindowsSystemHost;
use crate::testing::{TempFolder, ticking_clock};

const DATA_COLLECTION: &str = r"SOFTWARE\Policies\Microsoft\Windows\DataCollection";
const AUTO_UPDATE: &str = r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU";
const CONSOLIDATOR: &str = r"\Microsoft\Windows\Customer Experience Improvement Program\Consolidator";
const PROXY: &str = r"\Microsoft\Windows\Autochk\Proxy";

/// A PC in memory.
#[derive(Default)]
pub struct Pc {
    pub values: HashMap<(Hive, String, String), RegistryValue>,
    pub services: BTreeMap<String, i32>,
    pub tasks: BTreeMap<String, bool>,
    pub rules: BTreeSet<String>,
    pub packages: BTreeSet<String>,
    pub edge: bool,
    pub one_drive: bool,
    pub no_other_browser: bool,
    /// Services started, in order.
    pub started: Vec<String>,
    /// How often anything was changed.
    pub changes: usize,
    pub failing_removals: HashSet<String>,
    pub failing_services: HashSet<String>,
    pub failing_starts: HashSet<String>,
    pub unreadable_tasks: HashSet<String>,
    pub panicking_service: String,
}

#[derive(Default)]
pub struct FakeHost(Mutex<Pc>);

impl FakeHost {
    pub fn pc(&self) -> MutexGuard<'_, Pc> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self) -> MutexGuard<'_, Pc> {
        let mut pc = self.pc();
        pc.changes += 1;
        pc
    }

    pub fn is_untouched(&self) -> bool {
        self.pc().changes == 0
    }

    pub fn set_service(&self, service: &str, start: i32) {
        self.pc().services.insert(service.into(), start);
    }

    pub fn service(&self, service: &str) -> Option<i32> {
        self.pc().services.get(service).copied()
    }

    pub fn panic_on_service(&self, service: &str) {
        self.pc().panicking_service = service.into();
    }

    fn policy(&self, path: &str, name: &str) -> RegistryValue {
        self.read(Hive::LocalMachine, path, name).unwrap()
    }

    fn set_policy(&self, path: &str, name: &str, value: RegistryValue) {
        self.pc().values.insert((Hive::LocalMachine, path.into(), name.into()), value);
    }
}

impl SystemHost for FakeHost {
    fn read(&self, hive: Hive, path: &str, name: &str) -> HostResult<RegistryValue> {
        Ok(self.pc().values.get(&(hive, path.into(), name.into())).cloned().unwrap_or_default())
    }

    fn write(&self, hive: Hive, path: &str, name: &str, value: &RegistryValue) -> HostResult<()> {
        let place = (hive, path.into(), name.into());
        let mut pc = self.change();
        if value.exists() {
            pc.values.insert(place, value.clone())
        } else {
            pc.values.remove(&place)
        };
        Ok(())
    }

    fn service_start(&self, service: &str) -> HostResult<Option<i32>> {
        assert!(self.pc().panicking_service != service, "broken service");
        Ok(self.service(service))
    }

    fn set_service_start(&self, service: &str, start: i32) -> HostResult<()> {
        let mut pc = self.change();
        if pc.failing_services.contains(service) {
            return Err("sc.exe failed (5): Access is denied.".into());
        }
        pc.services.insert(service.into(), start);
        Ok(())
    }

    fn start_service(&self, service: &str) -> HostResult<()> {
        let mut pc = self.change();
        if pc.failing_starts.contains(service) {
            return Err("sc.exe failed (1058): The service cannot be started.".into());
        }
        pc.started.push(service.into());
        Ok(())
    }

    fn task_enabled(&self, path: &str) -> HostResult<Option<bool>> {
        let pc = self.pc();
        if pc.unreadable_tasks.contains(path) { Err("schtasks.exe did not finish.".into()) } else { Ok(pc.tasks.get(path).copied()) }
    }

    fn set_task_enabled(&self, path: &str, enabled: bool) -> HostResult<()> {
        self.change().tasks.insert(path.into(), enabled);
        Ok(())
    }

    fn firewall_rule_exists(&self, rule: &str) -> HostResult<bool> {
        Ok(self.pc().rules.contains(rule))
    }

    fn add_firewall_block(&self, rule: &str, _: Blocked) -> HostResult<()> {
        self.change().rules.insert(rule.into());
        Ok(())
    }

    fn remove_firewall_rule(&self, rule: &str) -> HostResult<()> {
        self.change().rules.remove(rule);
        Ok(())
    }

    fn app_installed(&self, app: App) -> HostResult<Option<bool>> {
        let pc = self.pc();
        Ok(match app {
            App::Edge => Some(pc.edge),
            App::OneDrive => Some(pc.one_drive),
            App::Store(package) => pc.packages.contains(package).then_some(true),
        })
    }

    fn remove_app(&self, app: App, name: &str) -> HostResult<()> {
        let mut pc = self.change();
        if pc.failing_removals.contains(name) {
            return Err(format!("Windows could not remove {name} (0x80073CFA)."));
        }
        match app {
            App::Edge => pc.edge = false,
            App::OneDrive => pc.one_drive = false,
            App::Store(package) => {
                pc.packages.remove(package);
            }
        }
        Ok(())
    }

    fn other_browser_installed(&self) -> HostResult<bool> {
        Ok(!self.pc().no_other_browser)
    }
}

struct Fixture {
    host: Arc<FakeHost>,
    engine: SystemEngine,
    folder: TempFolder,
}

impl Fixture {
    /// Both telemetry services are installed: DiagTrack starts automatically, the other by hand.
    fn new() -> Self {
        let (host, folder) = (Arc::new(FakeHost::default()), TempFolder::new());
        host.set_service("DiagTrack", 2);
        host.set_service("dmwappushservice", 3);
        let journal = ChangeJournal::open(folder.join("journal.jsonl")).unwrap();
        Self { engine: SystemEngine::with_clock(host.clone(), journal, ticking_clock()), host, folder }
    }

    fn with_packages(packages: &[&str]) -> Self {
        let fixture = Self::new();
        fixture.host.pc().packages.extend(packages.iter().map(|&p| p.to_owned()));
        fixture
    }

    fn apply(&self, id: &str) -> SystemResult {
        self.engine.apply(&[item(id)]).remove(0)
    }

    fn undo(&self, id: &str) -> SystemResult {
        self.engine.undo(&[item(id)]).remove(0)
    }

    fn state(&self, id: &str) -> (SystemState, bool) {
        let status = self.engine.inspect(item(id));
        (status.state, status.can_undo)
    }

    fn drifted(&self) -> Vec<&'static str> {
        self.engine.drifted().iter().map(|item| item.id).collect()
    }

    fn record(&self, kind: JournalKind, id: &str, path: &str, name: &str, before: i32, after: i32) {
        let record = JournalRecord {
            kind,
            operation_id: OperationId::new().unwrap(),
            setting_id: id.into(),
            path: path.into(),
            name: name.into(),
            before: RegistryValue::Dword(before),
            after: RegistryValue::Dword(after),
            at: UNIX_EPOCH + Duration::from_secs(1_790_000_000),
            note: None,
        };
        self.engine.journal.append(record).unwrap();
    }

    fn count(&self, kind: JournalKind) -> usize {
        self.engine.journal.records().iter().filter(|r| r.kind == kind).count()
    }
}

fn item(id: &str) -> &'static SystemItem {
    system_item(id).unwrap_or_else(|| panic!("no item {id}"))
}

const SERVICES: &str = "system.telemetry.services";
const TASKS: &str = "system.telemetry.tasks";
const POLICY: &str = "system.telemetry.policy";
const FIREWALL: &str = "system.telemetry.firewall";
const NEWS: &str = "system.apps.news";

#[test]
fn applies_and_undoes_every_kind_of_change() {
    let fixture = Fixture::new();
    fixture.host.pc().tasks.insert(CONSOLIDATOR.into(), true);
    let items = [POLICY, SERVICES, TASKS, FIREWALL].map(item);
    for item in items {
        assert_eq!(fixture.state(item.id), (SystemState::NotApplied, false), "{}", item.id);
    }
    for result in fixture.engine.apply(&items) {
        assert_eq!((result.ok, result.message.as_str()), (true, "Done"), "{}", result.item_id);
    }
    assert_eq!(fixture.host.policy(DATA_COLLECTION, "AllowTelemetry"), RegistryValue::Dword(0));
    assert_eq!((fixture.host.service("DiagTrack"), fixture.host.service("dmwappushservice")), (Some(4), Some(4)));
    assert!(!fixture.host.pc().tasks[CONSOLIDATOR]);
    assert!(fixture.host.pc().rules.contains("Soltex - Block DiagTrack"));
    for item in items {
        assert_eq!(fixture.state(item.id), (SystemState::Applied, true), "{}", item.id);
    }
    assert_eq!(fixture.count(JournalKind::Intent), fixture.count(JournalKind::Applied));

    for result in fixture.engine.undo(&items) {
        assert_eq!((result.ok, result.message.as_str()), (true, "Undone"), "{}", result.item_id);
    }
    assert!(!fixture.host.policy(DATA_COLLECTION, "AllowTelemetry").exists());
    assert_eq!((fixture.host.service("DiagTrack"), fixture.host.service("dmwappushservice")), (Some(2), Some(3)));
    assert!(fixture.host.pc().tasks[CONSOLIDATOR] && fixture.host.pc().rules.is_empty());
}

#[test]
fn applying_again_changes_nothing() {
    let fixture = Fixture::new();
    fixture.apply(SERVICES);
    let (changes, records) = (fixture.host.pc().changes, fixture.engine.journal.records().len());
    assert!(fixture.apply(SERVICES).ok);
    assert_eq!((fixture.host.pc().changes, fixture.engine.journal.records().len()), (changes, records));
}

#[test]
fn undo_keeps_a_later_change_and_can_not_bring_apps_back() {
    let fixture = Fixture::with_packages(&["Microsoft.BingNews"]);
    fixture.apply(SERVICES);
    fixture.host.set_service("DiagTrack", 3); // changed again elsewhere
    assert_eq!(fixture.undo(SERVICES).message, "Undone");
    assert_eq!((fixture.host.service("DiagTrack"), fixture.host.service("dmwappushservice")), (Some(3), Some(3)));

    assert_eq!(fixture.state(NEWS).0, SystemState::NotApplied);
    assert!(fixture.apply(NEWS).ok && fixture.host.pc().packages.is_empty());
    assert!(!fixture.state(NEWS).1);
    let undo = fixture.undo(NEWS);
    assert!(!undo.ok && undo.message.contains("use the Microsoft Store"), "{}", undo.message);
}

#[test]
fn edge_stays_when_it_is_the_only_browser() {
    let fixture = Fixture::new();
    (fixture.host.pc().edge, fixture.host.pc().no_other_browser) = (true, true);
    let refused = fixture.apply("system.apps.edge");
    assert_eq!((refused.ok, refused.message.as_str()), (false, "Install another browser first; Edge is the only one on this PC."));
    assert!(fixture.host.is_untouched() && fixture.engine.journal.records().is_empty());
    fixture.host.pc().no_other_browser = false;
    assert!(fixture.apply("system.apps.edge").ok && !fixture.host.pc().edge);
}

#[test]
fn one_failure_does_not_stop_the_rest() {
    let fixture = Fixture::with_packages(&["Microsoft.BingNews", "Microsoft.BingWeather", "Microsoft.Todos"]);
    fixture.host.pc().failing_removals.insert("News".into());
    fixture.host.pc().tasks.insert(PROXY.into(), true);
    fixture.host.pc().unreadable_tasks.insert(PROXY.into());
    let results = fixture.engine.apply(&[NEWS, TASKS, SERVICES, "system.apps.todo"].map(item));
    assert_eq!(results.iter().map(|r| r.ok).collect::<Vec<_>>(), [false, false, true, true]);
    assert_eq!(results[0].message, "News: Windows could not remove News (0x80073CFA).");
    assert_eq!(results[1].message, "Proxy task: schtasks.exe did not finish.");
    assert_eq!(fixture.host.pc().packages, BTreeSet::from(["Microsoft.BingNews".to_owned()]));
    assert_eq!(fixture.host.service("DiagTrack"), Some(4));
    let settled = fixture.count(JournalKind::Applied) + fixture.count(JournalKind::Failed);
    assert_eq!(fixture.count(JournalKind::Intent), settled);
}

#[test]
fn an_app_that_stays_keeps_working_and_its_policy_can_be_undone() {
    const ONE_DRIVE: &str = "system.apps.onedrive";
    let fixture = Fixture::new();
    fixture.host.pc().one_drive = true;
    fixture.host.pc().failing_removals.insert("OneDrive".into());
    let policy = || {
        let sync = item(ONE_DRIVE).actions.iter().find_map(|action| match *action {
            SystemAction::Policy { path, name, .. } => Some((path, name)),
            _ => None,
        });
        let (path, name) = sync.unwrap();
        fixture.host.policy(path, name)
    };
    assert!(!fixture.apply(ONE_DRIVE).ok && fixture.host.pc().one_drive);
    assert!(!policy().exists(), "syncing is not blocked while OneDrive stays installed");
    fixture.host.pc().failing_removals.clear();
    assert!(fixture.apply(ONE_DRIVE).ok && !fixture.host.pc().one_drive);
    assert_eq!((policy(), fixture.state(ONE_DRIVE)), (RegistryValue::Dword(1), (SystemState::Applied, true)));
    let undo = fixture.undo(ONE_DRIVE);
    assert!(undo.ok && undo.message.starts_with("Undone. To get OneDrive back, download it from "), "{}", undo.message);
    assert!(!policy().exists() && !fixture.host.pc().one_drive && !fixture.state(ONE_DRIVE).1);
}

#[test]
fn forged_records_are_never_written_back() {
    const UPDATES: &str = "system.updates.notify";
    let fixture = Fixture::new();
    let key = format!(r"HKLM\{AUTO_UPDATE}");
    fixture.host.set_service("DiagTrack", 4);
    fixture.host.set_policy(AUTO_UPDATE, "NoAutoUpdate", RegistryValue::Dword(0));
    fixture.host.set_policy(AUTO_UPDATE, "NoAutoRebootWithLoggedOnUsers", RegistryValue::Dword(5));
    fixture.record(JournalKind::Applied, UPDATES, &key, "NoAutoUpdate", 1, 0);
    fixture.record(JournalKind::Applied, UPDATES, &key, "NoAutoRebootWithLoggedOnUsers", 0, 5);
    fixture.record(JournalKind::Applied, SERVICES, "service:DiagTrack", "Start", 1, 4);
    // A place outside the item is not looked at either.
    fixture.record(JournalKind::Applied, SERVICES, "service:WinDefend", "Start", 4, 2);
    assert!(!fixture.state(UPDATES).1 && !fixture.state(SERVICES).1);
    assert_eq!(fixture.undo(UPDATES).message, "Nothing left to undo. Automatic updates stay on.");
    let kept = "Nothing left to undo. The earlier value is not one this app restores, so it was left as it is.";
    assert_eq!(fixture.undo(SERVICES).message, kept);
    assert!(fixture.host.is_untouched());
    for id in [UPDATES, SERVICES] {
        assert_eq!(fixture.undo(id).message, "Nothing left to undo", "refused records don't stay live");
    }
}

#[test]
fn a_task_that_is_gone_is_not_undone() {
    let fixture = Fixture::new();
    fixture.host.pc().tasks.insert(PROXY.into(), true);
    assert!(fixture.apply(TASKS).ok && fixture.state(TASKS).1);
    fixture.host.pc().tasks.clear(); // removed by a Windows update
    assert_eq!(fixture.undo(TASKS), SystemResult::new(item(TASKS), true, "Nothing left to undo"));
    assert_eq!(fixture.state(TASKS), (SystemState::NotPresent, false));
}

#[test]
fn drift_counts_only_values_that_were_set() {
    let fixture = Fixture::with_packages(&["Microsoft.BingNews"]);
    fixture.host.pc().failing_services.insert("dmwappushservice".into());
    assert!(!fixture.apply(SERVICES).ok && fixture.apply(NEWS).ok);
    assert_eq!(fixture.state(SERVICES).0, SystemState::Partial);
    assert!(fixture.drifted().is_empty(), "a part that never applied was not turned back on");
    fixture.host.set_service("DiagTrack", 2);
    fixture.host.pc().packages.insert("Microsoft.BingNews".into()); // installed again
    assert_eq!(fixture.drifted(), [SERVICES, NEWS]);
    // Earlier versions could record that the user keeps an app.
    fixture.record(JournalKind::Kept, NEWS, "app:Store:Microsoft.BingNews", "Installed", 0, 1);
    assert_eq!(fixture.drifted(), [SERVICES]);
    fixture.undo(SERVICES);
    assert!(fixture.drifted().is_empty(), "undone is not drift");
}

#[test]
fn firewall_rules_of_the_first_versions_count() {
    let fixture = Fixture::new();
    for rule in ["DiagTrack", "CompatTelRunner", "DeviceCensus"] {
        let name = format!("Lintel - Block {rule}");
        fixture.record(JournalKind::Applied, FIREWALL, &format!("firewall:{name}"), "Exists", 0, 1);
        fixture.host.pc().rules.insert(name);
    }
    assert_eq!(fixture.state(FIREWALL), (SystemState::Applied, true));
    assert!(fixture.apply(FIREWALL).ok && fixture.host.pc().rules.len() == 3, "no second set of rules");
    assert!(fixture.undo(FIREWALL).ok && fixture.host.pc().rules.is_empty());
}

#[test]
fn history_reads_like_a_sentence() {
    let fixture = Fixture::with_packages(&["Microsoft.BingNews", "Microsoft.Todos"]);
    fixture.apply(SERVICES);
    fixture.apply(NEWS);
    fixture.host.pc().failing_removals.insert("To Do".into());
    fixture.apply("system.apps.todo");
    fixture.undo(SERVICES);
    let history = fixture.engine.history(10);
    let summaries: Vec<_> = history.iter().map(|entry| entry.summary.as_str()).collect();
    let [undone, failed, removed, changed] = summaries[..] else { panic!("{summaries:?}") };
    assert_eq!(undone, "Full De‑Windows: Undone");
    assert_eq!(failed, "Full De‑Windows: Could not change: Windows could not remove To Do (0x80073CFA).");
    assert!(removed.starts_with("Removed by Full De‑Windows. To get "), "{removed}");
    assert_eq!(changed, "Changed by Full De‑Windows. Undo it on Home › Full De‑Windows.");
    assert!(history.iter().all(|entry| !entry.can_undo && !entry.title.is_empty()));
    assert_eq!(fixture.engine.history(1).len(), 1);
}

#[test]
fn interrupted_changes_are_settled_from_what_is_there() {
    let fixture = Fixture::new();
    fixture.host.set_service("DiagTrack", 4); // written before the helper stopped; the other service was not
    fixture.host.pc().tasks.insert(PROXY.into(), false);
    fixture.host.pc().unreadable_tasks.insert(PROXY.into());
    fixture.record(JournalKind::Intent, SERVICES, "service:DiagTrack", "Start", 2, 4);
    fixture.record(JournalKind::Intent, SERVICES, "service:dmwappushservice", "Start", 3, 4);
    fixture.record(JournalKind::Intent, TASKS, &format!("task:{PROXY}"), "Enabled", 1, 0);
    assert!(!fixture.state(SERVICES).1);
    assert_eq!(fixture.engine.reconcile(), 2, "the task can't be read yet");
    assert_eq!((fixture.count(JournalKind::Recovered), fixture.count(JournalKind::Abandoned)), (1, 1));
    assert!(fixture.state(SERVICES).1);
    assert_eq!(fixture.engine.reconcile(), 0);
    fixture.host.pc().unreadable_tasks.clear();
    assert_eq!(fixture.engine.reconcile(), 1);
    assert!(fixture.state(TASKS).1);
    assert!(fixture.undo(SERVICES).ok);
    assert_eq!((fixture.host.service("DiagTrack"), fixture.host.service("dmwappushservice")), (Some(2), Some(3)));
}

#[test]
fn an_interrupted_removal_counts_when_the_app_is_gone() {
    let fixture = Fixture::with_packages(&["Microsoft.BingWeather"]);
    fixture.record(JournalKind::Intent, NEWS, "app:Store:Microsoft.BingNews", "Installed", 1, 0);
    fixture.record(JournalKind::Intent, NEWS, "app:Store:Microsoft.BingWeather", "Installed", 1, 0);
    assert_eq!(fixture.engine.reconcile(), 2);
    assert_eq!((fixture.count(JournalKind::Recovered), fixture.count(JournalKind::Abandoned)), (1, 1));
}

#[test]
fn undo_starts_automatic_services_again() {
    let fixture = Fixture::new();
    fixture.apply(SERVICES);
    assert_eq!(fixture.undo(SERVICES).message, "Undone");
    assert_eq!(fixture.host.pc().started, ["DiagTrack"], "the other one starts by hand");
    fixture.host.pc().failing_starts.insert("DiagTrack".into());
    fixture.apply(SERVICES);
    let undo = fixture.undo(SERVICES);
    assert_eq!((undo.ok, undo.message.as_str()), (true, "Undone. The DiagTrack service starts again after a restart."));
    assert_eq!(fixture.host.service("DiagTrack"), Some(2));
}

#[test]
fn a_policy_of_another_type_is_left_alone() {
    let fixture = Fixture::new();
    fixture.host.set_policy(DATA_COLLECTION, "AllowTelemetry", RegistryValue::text("1"));
    let result = fixture.apply(POLICY);
    let reason = "AllowTelemetry: stored as another kind of value, so it was left as it is";
    assert_eq!((result.ok, result.message.as_str()), (false, reason));
    assert_eq!(fixture.host.policy(DATA_COLLECTION, "AllowTelemetry"), RegistryValue::text("1"));
    assert_eq!(fixture.host.policy(DATA_COLLECTION, "MaxTelemetryAllowed"), RegistryValue::Dword(0));
}

#[test]
fn nothing_changes_that_can_not_be_recorded() {
    let fixture = Fixture::new();
    // A folder where the journal file should be.
    fs::create_dir_all(fixture.folder.join("journal.jsonl")).unwrap();
    let result = fixture.apply(SERVICES);
    assert!(!result.ok && result.message.starts_with("DiagTrack service: the change history could not be saved: "), "{}", result.message);
    assert!(fixture.host.is_untouched());
}

#[test]
fn the_last_guard_holds_whatever_it_is_given() {
    let fixture = Fixture::new();
    let policy = |hive, path, name, value| SystemAction::Policy { hive, path, name, value };
    let outside = "This location is outside what De-Windows may change.";
    for (action, reason) in [
        (policy(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Services\WinDefend", "Start", 4), outside),
        (policy(Hive::LocalMachine, r"SOFTWARE\Policies\Microsoft\Windows Defender", "DisableAntiSpyware", 1), outside),
        (policy(Hive::Users, r"SOFTWARE\Policies\Microsoft\Windows\System", "X", 1), outside),
        (policy(Hive::LocalMachine, AUTO_UPDATE, "NoAutoUpdate", 1), "This would turn off automatic updates, so it is not changed."),
    ] {
        assert_eq!(fixture.engine.write(&action, &desired(&action)).unwrap_err(), reason);
    }
    let bad = "This is not a state this app sets.";
    assert_eq!(fixture.engine.write(&SystemAction::DisableService("DiagTrack"), &RegistryValue::Dword(0)).unwrap_err(), bad);
    assert_eq!(fixture.engine.write(&item(NEWS).actions[0], &RegistryValue::Dword(1)).unwrap_err(), bad);
    assert!(fixture.host.is_untouched());
}

/// Every item of the catalogue, applied and undone on a PC that has all of it.
#[test]
fn every_item_round_trips() {
    let fixture = Fixture::new();
    for action in system_items().iter().flat_map(|item| item.actions) {
        let mut pc = fixture.host.pc();
        match *action {
            SystemAction::DisableService(service) => drop(pc.services.insert(service.into(), 3)),
            SystemAction::DisableTask(path) => drop(pc.tasks.insert(path.into(), true)),
            SystemAction::RemoveApp { app: App::Store(package), .. } => drop(pc.packages.insert(package.into())),
            SystemAction::RemoveApp { app: App::Edge, .. } => pc.edge = true,
            SystemAction::RemoveApp { app: App::OneDrive, .. } => pc.one_drive = true,
            _ => {}
        }
    }
    let all: Vec<_> = system_items().iter().collect();
    for result in fixture.engine.apply(&all) {
        assert!(result.ok, "{}: {}", result.item_id, result.message);
    }
    for status in fixture.engine.inspect_all() {
        let only_removes = status.item.actions.iter().all(is_removal);
        let expected = if only_removes { SystemState::NotPresent } else { SystemState::Applied };
        let edge = status.item.id == "system.apps.edge";
        assert!(status.state == expected || edge, "{}: {:?}", status.item.id, status.state);
        assert_eq!(status.can_undo, !only_removes, "{}", status.item.id);
    }
    for result in fixture.engine.undo(&all) {
        assert_eq!(result.ok, item(&result.item_id).actions.iter().any(|action| !is_removal(action)), "{}", result.item_id);
    }
    assert!(fixture.host.pc().values.is_empty() && fixture.host.pc().rules.is_empty());
    assert!(fixture.host.pc().services.values().all(|&start| start == 3) && fixture.host.pc().tasks.values().all(|&on| on));
}

/// Reads this PC and changes nothing: the journal stays empty and is never created.
#[test]
fn the_real_pc_is_only_read() {
    let folder = TempFolder::new();
    let journal = ChangeJournal::open(folder.join("journal.jsonl")).unwrap();
    let engine = SystemEngine::new(Arc::new(WindowsSystemHost::default()), journal);
    let started = Instant::now();
    assert_eq!(engine.inspect_all().len(), system_items().len());
    assert!(started.elapsed() < Duration::from_secs(60), "{:?}", started.elapsed());
    assert!(engine.drifted().is_empty() && !engine.journal.path().exists());
}
