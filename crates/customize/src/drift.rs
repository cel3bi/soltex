//! Notices settings that are different again since Soltex set them, and offers to put them back.
//!
//! It looks a little after the start and twice a day, and only reads. An offer stays until the user puts the settings back
//! or dismisses it; only then is it remembered and not made again. One nobody answered comes back with the next check.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::catalog::Setting;
use crate::engine::{ChangeEngine, ChangeResult};
use crate::registry::plain;
use crate::system_catalog::SystemItem;
use crate::system_client::{SystemAct, SystemChanges, SystemResponse};

/// So the first check never slows the start down.
const FIRST_CHECK: Duration = Duration::from_secs(20);
const CHECK_EVERY: Duration = Duration::from_secs(12 * 60 * 60);

/// What the dark mode schedule switches on purpose.
const SCHEDULED: [&str; 2] = ["appearance.apps", "appearance.windows"];

/// Automatic dark mode sets this one while it is on.
pub fn set_by_schedule(setting: &Setting) -> bool {
    SCHEDULED.contains(&setting.id)
}

/// What the app's settings file remembers for the watcher. Called from any thread.
pub trait DriftMemory: Send + Sync {
    /// The differences the user already answered (`ReportedDrift`).
    fn reported(&self) -> Option<String>;
    fn set_reported(&self, ids: Option<String>);
    /// The dark mode schedule is on.
    fn dark_mode_schedule(&self) -> bool;
}

/// What is different now from what Soltex set.
#[derive(Clone, Debug, Default)]
pub struct DriftReport {
    pub settings: Vec<&'static Setting>,
    /// Full De-Windows items; putting them back needs an administrator.
    pub items: Vec<&'static SystemItem>,
}

impl DriftReport {
    pub fn count(&self) -> usize {
        self.settings.len() + self.items.len()
    }

    pub fn ids(&self) -> impl Iterator<Item = &'static str> {
        self.settings.iter().map(|s| s.id).chain(self.items.iter().map(|i| i.id))
    }

    /// Neutral wording: the user may have made the change elsewhere.
    pub fn summary(&self) -> String {
        let names: Vec<String> =
            self.settings.iter().map(|s| s.title).chain(self.items.iter().map(|i| i.subject)).map(Into::into).collect();
        match names.as_slice() {
            [name] => format!("A setting you changed with Soltex is different now: {name}."),
            names => format!("{} settings you changed with Soltex are different now: {}.", names.len(), list(names)),
        }
    }
}

/// What came of putting settings back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PutBack {
    /// Ids that are still different.
    pub still_different: Vec<&'static str>,
    pub message: String,
}

impl PutBack {
    pub fn succeeded(&self) -> bool {
        self.still_different.is_empty()
    }

    /// `system` is the helper's answer about `items`.
    fn new(settings: &[ChangeResult], items: &[&'static SystemItem], system: &SystemResponse) -> Self {
        let (mut still_different, mut names) = (Vec::new(), Vec::new());
        for result in settings.iter().filter(|r| r.failed()) {
            still_different.push(result.setting.id);
            names.push(result.setting.title.to_owned());
        }
        for item in items {
            let result = system.results.iter().find(|r| r.item_id == item.id);
            if system.error.is_none() && result.is_some_and(|r| r.ok) {
                continue;
            }
            still_different.push(item.id);
            let why = result.map(|r| r.message.trim().trim_end_matches('.')).filter(|why| !why.is_empty());
            names.push(why.map_or_else(|| item.subject.to_owned(), |why| format!("{} ({why})", item.subject)));
        }
        let total = settings.len() + items.len();
        let done = total - names.len();
        let message = if names.is_empty() {
            let noun = if done == 1 { "setting" } else { "settings" };
            format!("Put back {done} {noun}.{}", if items.is_empty() { "" } else { " Some changes finish after a restart." })
        } else {
            let some = if done > 0 { format!("Put back {done} of {total}. ") } else { String::new() };
            let reason = system.error.as_ref().map(|error| format!(" {error}")).unwrap_or_default();
            format!("{some}Not put back: {}.{reason}", list(&names))
        };
        Self { still_different, message }
    }
}

/// "A", "A and B", "A, B and C", "A, B, C and 2 more".
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [name] => name.clone(),
        [first @ .., last] if names.len() <= 3 => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..3].join(", "), names.len() - 3),
    }
}

/// Sorted, distinct ids joined with `|`: at most 256, each at most 100 characters. `None` when there are none.
pub fn normalize_ids(ids: &str) -> Option<String> {
    let mut ids: Vec<&str> = ids.split('|').map(str::trim).filter(|id| !id.is_empty() && id.chars().count() <= 100).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(256);
    (!ids.is_empty()).then(|| ids.join("|"))
}

/// `ids` holds something that isn't in the remembered list.
fn is_new(mut ids: impl Iterator<Item = &'static str>, reported: Option<&str>) -> bool {
    let reported = reported.unwrap_or_default();
    ids.any(|id| !reported.split('|').any(|seen| seen.trim() == id))
}

#[derive(Clone, Debug, Default)]
pub struct DriftSnapshot {
    /// Differences the user has not answered yet, to show with Put back and Dismiss.
    pub offer: Option<DriftReport>,
    /// Why the last check failed.
    pub problem: Option<String>,
}

/// Checks on its own thread, which ends when this is dropped.
pub struct DriftWatcher {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    settings: Arc<ChangeEngine>,
    system: Arc<SystemChanges>,
    memory: Arc<dyn DriftMemory>,
    changed: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<DriftSnapshot>,
    /// Held while checking or putting back.
    busy: Mutex<()>,
    stopped: Mutex<bool>,
    wake: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DriftWatcher {
    /// `changed` is called from any thread when [`snapshot`](Self::snapshot) has something new, and again when a later
    /// check repeats an offer nobody answered.
    pub fn start(
        settings: Arc<ChangeEngine>,
        system: Arc<SystemChanges>,
        memory: Arc<dyn DriftMemory>,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::every(FIRST_CHECK, CHECK_EVERY, settings, system, memory, changed)
    }

    fn every(
        first: Duration,
        every: Duration,
        settings: Arc<ChangeEngine>,
        system: Arc<SystemChanges>,
        memory: Arc<dyn DriftMemory>,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let shared = Arc::new(Shared {
            settings,
            system,
            memory,
            changed,
            state: Mutex::default(),
            busy: Mutex::default(),
            stopped: Mutex::default(),
            wake: Condvar::new(),
        });
        let watched = shared.clone();
        let work = move || {
            let mut pause = first;
            while watched.wait(pause) {
                watched.check();
                pause = every;
            }
        };
        // Without the thread nothing is offered by itself; `check` still works.
        let thread = thread::Builder::new().name("drift".into()).spawn(work).ok();
        Self { shared, thread }
    }

    pub fn snapshot(&self) -> DriftSnapshot {
        lock(&self.shared.state).clone()
    }

    /// Compares now. `None` when that failed or another check is running. Slow: call from a worker thread.
    pub fn check(&self) -> Option<DriftReport> {
        self.shared.check()
    }

    /// Puts everything in the report back; Full De-Windows items go through the administrator prompt. What is still
    /// different is remembered, so it isn't offered again. Slow: call from a worker thread.
    pub fn put_back(&self, report: &DriftReport) -> PutBack {
        let shared = &self.shared;
        let busy = lock(&shared.busy);
        let settings: Vec<_> = report.settings.iter().map(|setting| shared.settings.reapply(setting)).collect();
        let ids: Vec<_> = report.items.iter().map(|item| item.id).collect();
        let system = if ids.is_empty() { SystemResponse::default() } else { shared.system.run(SystemAct::Apply, &ids) };
        let result = PutBack::new(&settings, &report.items, &system);
        drop(busy);
        shared.answer(result.still_different.iter().copied());
        result
    }

    /// The user leaves these differences as they are: they are not offered again.
    pub fn dismiss(&self, report: &DriftReport) {
        self.shared.answer(report.ids());
    }
}

impl Drop for DriftWatcher {
    fn drop(&mut self) {
        *lock(&self.shared.stopped) = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    /// `false` when it is time to stop.
    fn wait(&self, pause: Duration) -> bool {
        let waited = self.wake.wait_timeout_while(lock(&self.stopped), pause, |stopped| !*stopped);
        !*waited.unwrap_or_else(PoisonError::into_inner).0
    }

    fn check(&self) -> Option<DriftReport> {
        let busy = match self.busy.try_lock() {
            Ok(busy) => busy,
            Err(std::sync::TryLockError::Poisoned(busy)) => busy.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        let found = self.system.inspector().map(|system| {
            let mut settings = self.settings.drifted();
            if self.memory.dark_mode_schedule() {
                settings.retain(|setting| !set_by_schedule(setting));
            }
            DriftReport { settings, items: system.drifted() }
        });
        // `changed` may ask for something that waits for this.
        drop(busy);
        // The app is closing and waits for this thread, so it must not be called.
        if *lock(&self.stopped) {
            return None;
        }
        let report = match found {
            Ok(report) => report,
            Err(error) => {
                lock(&self.state).problem = Some(format!("Could not check your changes: {}", plain(&error)));
                (self.changed)();
                return None;
            }
        };
        let new = is_new(report.ids(), self.memory.reported().as_deref());
        if !new {
            // Forget what is no longer different, so it counts as new if it changes back again.
            self.remember(report.ids());
        }
        let offer = new.then(|| report.clone());
        let before = std::mem::replace(&mut *lock(&self.state), DriftSnapshot { offer, problem: None });
        if new || before.offer.is_some() || before.problem.is_some() {
            (self.changed)();
        }
        Some(report)
    }

    /// The user answered the offer; `left` is what stays different.
    fn answer(&self, left: impl Iterator<Item = &'static str>) {
        self.remember(left);
        lock(&self.state).offer = None;
        (self.changed)();
    }

    fn remember(&self, ids: impl Iterator<Item = &'static str>) {
        let ids = normalize_ids(&ids.collect::<Vec<_>>().join("|"));
        if ids != self.memory.reported() {
            self.memory.set_reported(ids);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Instant;

    use super::*;
    use crate::engine::ChangeOutcome;
    use crate::journal::ChangeJournal;
    use crate::system_catalog::system_item;
    use crate::system_client::tests::FakeElevation;
    use crate::system_engine::SystemResult;
    use crate::testing::{MemoryRegistry, TempFolder, find, ticking_clock};
    use crate::value::RegistryValue;

    #[derive(Default)]
    struct Memory {
        reported: Mutex<Option<String>>,
        schedule: AtomicBool,
    }

    impl DriftMemory for Memory {
        fn reported(&self) -> Option<String> {
            lock(&self.reported).clone()
        }

        fn set_reported(&self, ids: Option<String>) {
            *lock(&self.reported) = ids;
        }

        fn dark_mode_schedule(&self) -> bool {
            self.schedule.load(Ordering::Relaxed)
        }
    }

    struct Fixture {
        registry: Arc<MemoryRegistry>,
        engine: Arc<ChangeEngine>,
        elevation: Arc<FakeElevation>,
        system: Arc<SystemChanges>,
        memory: Arc<Memory>,
        changed: Arc<AtomicU32>,
        _folder: TempFolder,
    }

    const NEVER: Duration = Duration::from_secs(3600);
    const SERVICES: &str = "system.telemetry.services";

    impl Fixture {
        fn new() -> Self {
            let (folder, registry, elevation) = (TempFolder::new(), Arc::new(MemoryRegistry::default()), Arc::new(FakeElevation::new()));
            let journal = ChangeJournal::open(folder.join("journal-v1.jsonl")).unwrap();
            let engine = Arc::new(ChangeEngine::with_clock(registry.clone(), journal, 26300, Arc::new(|| {}), ticking_clock()));
            let system = Arc::new(SystemChanges::with_elevation(&elevation.data(), false, Arc::new(|| {}), elevation.clone()));
            Self { registry, engine, elevation, system, memory: Arc::default(), changed: Arc::default(), _folder: folder }
        }

        fn watcher(&self, first: Duration) -> DriftWatcher {
            let changed = self.changed.clone();
            let changed = Arc::new(move || _ = changed.fetch_add(1, Ordering::Relaxed));
            DriftWatcher::every(first, NEVER, self.engine.clone(), self.system.clone(), self.memory.clone(), changed)
        }

        /// Soltex sets it, and then something sets another value. Returns what Soltex set.
        fn drift(&self, id: &str) -> RegistryValue {
            let setting = find(id);
            let now = self.engine.inspect(setting).choice.unwrap();
            let other = usize::from(now == 0);
            assert_eq!(self.engine.apply_choice(setting, other).outcome, ChangeOutcome::Applied);
            let set = self.registry.get(&setting.targets[0]);
            self.registry.set(&setting.targets[0], setting.choices[now].values[0].clone());
            set
        }

        fn changes(&self) -> u32 {
            self.changed.load(Ordering::Relaxed)
        }
    }

    fn ids(report: Option<DriftReport>) -> Vec<&'static str> {
        report.map(|report| report.ids().collect()).unwrap_or_default()
    }

    #[test]
    fn an_offer_stays_until_it_is_answered() {
        let fixture = Fixture::new();
        let widgets = fixture.drift("taskbar.widgets");
        let watcher = fixture.watcher(NEVER);
        assert_eq!(ids(watcher.check()), ["taskbar.widgets"]);
        assert_eq!((ids(watcher.snapshot().offer), fixture.memory.reported(), fixture.changes()), (vec!["taskbar.widgets"], None, 1));
        watcher.check();
        assert_eq!((ids(watcher.snapshot().offer), fixture.changes()), (vec!["taskbar.widgets"], 2), "nobody answered, so it comes again");
        watcher.dismiss(&watcher.snapshot().offer.unwrap());
        assert_eq!(fixture.memory.reported().as_deref(), Some("taskbar.widgets"));
        assert_eq!(ids(watcher.check()), ["taskbar.widgets"]);
        assert!(watcher.snapshot().offer.is_none(), "an answered difference is not offered again");
        assert_eq!(fixture.changes(), 3);

        let search = fixture.drift("taskbar.search");
        watcher.check();
        assert_eq!(watcher.snapshot().offer.map(|offer| offer.count()), Some(2), "a new difference is");
        // Set by hand to what Soltex set: nothing is left to offer, and it counts as new another time.
        for (id, value) in [("taskbar.widgets", widgets), ("taskbar.search", search)] {
            fixture.registry.set(&find(id).targets[0], value);
        }
        watcher.check();
        assert!(watcher.snapshot().offer.is_none() && fixture.memory.reported().is_none());
    }

    #[test]
    fn everything_is_put_back() {
        let fixture = Fixture::new();
        fixture.drift("taskbar.widgets");
        fixture.elevation.host.set_service("DiagTrack", 2);
        assert!(fixture.system.run(SystemAct::Apply, &[SERVICES]).error.is_none());
        fixture.elevation.host.set_service("DiagTrack", 2); // an update turned it back on
        let watcher = fixture.watcher(NEVER);
        let report = watcher.check().unwrap();
        assert_eq!(ids(Some(report.clone())), ["taskbar.widgets", SERVICES]);

        *fixture.elevation.instead.lock().unwrap() = Some(Err("Cancelled at the administrator prompt.".into()));
        let cancelled = watcher.put_back(&report);
        assert_eq!(cancelled.still_different, [SERVICES]);
        assert_eq!(cancelled.message, "Put back 1 of 2. Not put back: Telemetry services. Cancelled at the administrator prompt.");
        assert_eq!(fixture.memory.reported().as_deref(), Some(SERVICES));

        *fixture.elevation.instead.lock().unwrap() = None;
        let done = watcher.put_back(&watcher.check().unwrap());
        assert!(done.succeeded());
        assert_eq!(done.message, "Put back 1 setting. Some changes finish after a restart.");
        assert_eq!(fixture.elevation.host.service("DiagTrack"), Some(4));
        assert!(watcher.check().unwrap().count() == 0 && fixture.memory.reported().is_none());
    }

    #[test]
    fn the_dark_mode_schedule_is_not_drift() {
        let fixture = Fixture::new();
        fixture.drift("appearance.apps");
        fixture.drift("taskbar.widgets");
        let watcher = fixture.watcher(NEVER);
        assert_eq!(watcher.check().unwrap().count(), 2);
        fixture.memory.schedule.store(true, Ordering::Relaxed);
        assert_eq!(ids(watcher.check()), ["taskbar.widgets"]);
    }

    #[test]
    fn a_check_that_fails_says_so() {
        let fixture = Fixture::new();
        fixture.drift("taskbar.widgets");
        let journal = fixture.elevation.folder.join(r"state\system-journal-v1.jsonl");
        fs::create_dir_all(&journal).unwrap();
        let watcher = fixture.watcher(NEVER);
        assert!(watcher.check().is_none());
        assert!(watcher.snapshot().problem.unwrap().starts_with("Could not check your changes: "));
        fs::remove_dir(&journal).unwrap();
        assert!(watcher.check().is_some() && watcher.snapshot().problem.is_none());
    }

    #[test]
    fn it_checks_by_itself_and_stops_when_dropped() {
        let fixture = Fixture::new();
        fixture.drift("taskbar.widgets");
        let watcher = fixture.watcher(Duration::ZERO);
        let started = Instant::now();
        while watcher.snapshot().offer.is_none() && started.elapsed() < Duration::from_secs(20) {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ids(watcher.snapshot().offer), ["taskbar.widgets"]);
        let shared = Arc::downgrade(&watcher.shared);
        drop(watcher);
        assert!(shared.upgrade().is_none(), "the thread is gone");
    }

    #[test]
    fn differences_are_named_neutrally() {
        let (apps, widgets, item) = (find("appearance.apps"), find("taskbar.widgets"), system_item(SERVICES).unwrap());
        let report = DriftReport { settings: vec![apps, widgets], items: vec![item] };
        let expected =
            format!("3 settings you changed with Soltex are different now: {}, {} and {}.", apps.title, widgets.title, item.subject);
        assert_eq!(report.summary(), expected);
        let one = DriftReport { settings: vec![widgets], items: vec![] };
        assert_eq!(one.summary(), format!("A setting you changed with Soltex is different now: {}.", widgets.title));
        assert_eq!(list(&["A", "B", "C", "D", "E"].map(String::from)), "A, B, C and 2 more");
        assert_eq!(list(&["A", "B"].map(String::from)), "A and B");
    }

    #[test]
    fn the_remembered_list_ignores_order_and_spacing() {
        assert_eq!(normalize_ids(" b | a|b||").as_deref(), Some("a|b"));
        assert_eq!((normalize_ids(" | "), normalize_ids(&"x".repeat(101))), (None, None));
        let many = (0..300).map(|i| format!("{i:03}")).collect::<Vec<_>>().join("|");
        assert_eq!(normalize_ids(&many).unwrap().split('|').count(), 256);
        let ids = ["taskbar.widgets", "appearance.apps"];
        assert!(!is_new(ids.into_iter(), Some("appearance.apps|taskbar.widgets")));
        assert!(!is_new(ids[..1].iter().copied(), Some("appearance.apps | taskbar.widgets")), "fewer is nothing new");
        assert!(is_new(ids.into_iter(), Some("taskbar.widgets")) && is_new(ids.into_iter(), None));
    }

    #[test]
    fn what_was_not_put_back_is_named() {
        let (widgets, item) = (find("taskbar.widgets"), system_item(SERVICES).unwrap());
        let fixture = Fixture::new();
        fixture.registry.faults().ignored.insert(widgets.targets[0].name.into());
        let failed = fixture.engine.apply_choice(widgets, 0);
        assert!(failed.failed());
        let answer = |ok, message: &str| SystemResponse {
            results: vec![SystemResult { item_id: item.id.into(), ok, message: message.into() }],
            error: None,
        };
        let partial = PutBack::new(std::slice::from_ref(&failed), &[item], &answer(true, "Done"));
        assert_eq!(partial.message, format!("Put back 1 of 2. Not put back: {}.", widgets.title));
        assert_eq!(partial.still_different, [widgets.id]);
        let refused = PutBack::new(&[], &[item], &answer(false, "Access is denied."));
        assert_eq!(refused.message, format!("Not put back: {} (Access is denied).", item.subject));
        let missing = PutBack::new(&[], &[item], &SystemResponse::default());
        assert_eq!(missing.still_different, [item.id], "an item without a result was not put back");
        assert_eq!(fixture.registry.get(&widgets.targets[0]), RegistryValue::Absent);
    }
}
