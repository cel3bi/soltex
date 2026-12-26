//! Keeps an eye on this PC's protection and puts what it finds into words.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::defender::{Defender, Health};
use crate::facts::ago_text;
use crate::outcome::Cancel;
use crate::security_center::WindowsHealth;
use crate::worker::Worker;

/// Between checks when Windows says by itself what changed; this only catches what changes slowly, such as outdated
/// security intelligence.
const RARELY: Duration = Duration::from_secs(6 * 3_600);
/// Between checks when it doesn't.
const OFTEN: Duration = Duration::from_secs(15 * 60);
/// A result older than this is refreshed when the page is shown.
const STALE: Duration = Duration::from_secs(15 * 60);
const RETRY: Duration = Duration::from_secs(5);
const LONGEST_RETRY: Duration = Duration::from_secs(5 * 60);
/// Windows announces one change several times over.
const SETTLE: Duration = Duration::from_secs(1);

/// The state of this PC's protection as last checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProtectionSnapshot {
    /// A check is under way or about to start.
    pub checking: bool,
    /// The last check, answered or not.
    pub latest: Option<Health>,
    /// The last one that was answered.
    pub good: Option<Health>,
    /// Checks in a row without an answer.
    pub failures: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectionState {
    /// The first check isn't done.
    Checking,
    Unavailable,
    AtRisk,
    Protected,
}

/// Something worth changing although the PC is protected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub title: &'static str,
    pub detail: &'static str,
}

/// What the Home page says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectionReport {
    pub state: ProtectionState,
    pub headline: &'static str,
    /// Empty when there is nothing to add.
    pub detail: String,
    pub issues: Vec<Issue>,
    /// Security intelligence is out of date, so offer to update it.
    pub offer_update: bool,
}

const OUT_OF_DATE: Issue =
    Issue { title: "Security intelligence is out of date", detail: "New threats may not be recognized until it updates." };
const TAMPER_OFF: Issue = Issue { title: "Tamper protection is off", detail: "Other software can change Microsoft Defender settings." };
const CLOUD_OFF: Issue = Issue {
    title: "Cloud-delivered protection is off",
    detail: "Brand-new threats are caught later. You can turn it on in Windows Security.",
};

impl ProtectionSnapshot {
    /// The result to show: the last one with an answer if there is any.
    pub fn health(&self) -> Option<&Health> {
        self.good.as_ref().or(self.latest.as_ref())
    }

    /// `cloud_by_policy`: a policy on this PC decides about cloud protection, which the page reports by itself.
    pub fn report(&self, cloud_by_policy: bool) -> ProtectionReport {
        match self.health() {
            Some(health) => describe(health, cloud_by_policy, SystemTime::now()),
            None => ProtectionReport {
                state: ProtectionState::Checking,
                headline: "Checking protection…",
                detail: String::new(),
                issues: Vec::new(),
                offer_update: false,
            },
        }
    }

    /// The line for the curious. `time` writes a date and time the way the app does.
    pub fn technical(&self, time: impl Fn(SystemTime) -> String) -> String {
        let Some(health) = self.health() else { return String::new() };
        let on = |value: bool| if value { "on" } else { "off" };
        let defender = match &health.defender {
            Some(status) => format!(
                "Defender mode: {}. Real-time {}, behavior monitoring {}, cloud {}, tamper protection {}. Intelligence version {}.",
                status.mode.as_deref().unwrap_or("not reported"),
                on(status.real_time),
                on(status.behavior),
                status.cloud.map_or("not reported", on),
                on(status.tamper_protection),
                status.version.as_deref().unwrap_or("unknown"),
            ),
            None => "Microsoft Defender gave no details.".into(),
        };
        let failures = match self.failures {
            0 => String::new(),
            1 => " The last check failed; showing the last good result.".into(),
            count => format!(" The last {count} checks failed; showing the last good result."),
        };
        let failures = if self.good.is_some() { failures } else { String::new() };
        format!("Windows Security Center: {}. {defender} Last checked {}.{failures}", health.windows.name(), time(health.checked))
    }
}

fn describe(health: &Health, cloud_by_policy: bool, now: SystemTime) -> ProtectionReport {
    let report = |state, headline, detail: &str| ProtectionReport {
        state,
        headline,
        detail: detail.into(),
        issues: Vec::new(),
        offer_update: false,
    };
    if !health.answered() {
        let detail = "Windows did not answer. Open Windows Security to check, or try again in a moment.";
        return report(ProtectionState::Unavailable, "Protection status is unavailable right now", detail);
    }
    if !health.protected() {
        let detail = "Windows reports a protection problem. Open Windows Security to see what needs fixing.";
        let mut report = report(ProtectionState::AtRisk, "Your PC may not be protected", detail);
        // Outdated security intelligence may be the very problem.
        report.offer_update = health.defender.as_ref().is_some_and(|status| status.in_charge() && status.out_of_date);
        return report;
    }
    let Some(status) = health.defender.as_ref().filter(|status| status.in_charge()) else {
        // With another antivirus in charge, Defender's own settings say nothing about how safe this PC is.
        let detail = "Windows Security reports that an antivirus is active.";
        return report(ProtectionState::Protected, "Protected by your antivirus", detail);
    };
    let mut detail = "Real-time protection is on.".to_owned();
    if let Some(updated) = status.updated {
        detail += &format!(" Security intelligence updated {}.", ago_text(updated, now));
    }
    let mut report = report(ProtectionState::Protected, "Protected by Microsoft Defender", &detail);
    report.offer_update = status.out_of_date;
    let issues = [
        (status.out_of_date, OUT_OF_DATE),
        (!status.tamper_protection, TAMPER_OFF),
        (status.cloud == Some(false) && !cloud_by_policy, CLOUD_OFF),
    ];
    report.issues = issues.into_iter().filter_map(|(wrong, issue)| wrong.then_some(issue)).collect();
    report
}

struct Shared {
    mail: Mutex<Mail>,
    wake: Condvar,
    state: Mutex<ProtectionSnapshot>,
    cancel: Cancel,
    changed: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Mail {
    /// Somebody asked for a check.
    refresh: bool,
    /// When Windows last said that something changed.
    notice: Option<Instant>,
    quit: bool,
}

#[derive(Clone, Copy)]
struct Pace {
    rarely: Duration,
    often: Duration,
    retry: Duration,
    longest_retry: Duration,
    settle: Duration,
}

const PACE: Pace = Pace { rarely: RARELY, often: OFTEN, retry: RETRY, longest_retry: LONGEST_RETRY, settle: SETTLE };

/// Checks once at the start, whenever Windows says something changed, and now and then.
pub(crate) struct ProtectionMonitor {
    shared: Arc<Shared>,
    worker: Worker,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProtectionMonitor {
    pub(crate) fn start(defender: Arc<dyn Defender>, changed: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with(defender, PACE, changed)
    }

    fn with(defender: Arc<dyn Defender>, pace: Pace, changed: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared {
            mail: Mutex::default(),
            wake: Condvar::new(),
            state: Mutex::new(ProtectionSnapshot { checking: true, ..Default::default() }),
            cancel: Cancel::new(),
            changed,
        });
        let own = shared.clone();
        let worker = Worker::spawn("protection", move || own.run(defender.as_ref(), pace));
        Self { shared, worker }
    }

    pub(crate) fn snapshot(&self) -> ProtectionSnapshot {
        lock(&self.shared.state).clone()
    }

    /// Checks again now.
    pub(crate) fn refresh(&self) {
        lock(&self.shared.state).checking = true;
        self.shared.post(|mail| mail.refresh = true);
    }

    /// Checks again if the last answer is more than fifteen minutes old.
    pub(crate) fn refresh_if_stale(&self) {
        let latest = lock(&self.shared.state).latest.as_ref().map(|health| health.checked);
        // A clock that was set back makes it stale, too.
        if latest.is_some_and(|checked| checked.elapsed().is_ok_and(|age| age > STALE) || checked > SystemTime::now()) {
            self.refresh();
        }
    }
}

impl Drop for ProtectionMonitor {
    fn drop(&mut self) {
        self.shared.cancel.cancel();
        self.shared.post(|mail| mail.quit = true);
        self.worker.finish();
    }
}

impl Shared {
    fn post(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut lock(&self.mail));
        self.wake.notify_all();
    }

    fn run(self: &Arc<Self>, defender: &dyn Defender, pace: Pace) {
        let own = Arc::downgrade(self);
        let notices = defender.listen(Arc::new(move || {
            if let Some(shared) = own.upgrade() {
                shared.post(|mail| mail.notice = Some(Instant::now()));
            }
        }));
        let interval = if notices.is_some() { pace.rarely } else { pace.often };
        loop {
            let health = defender.health(&self.cancel);
            if self.cancel.cancelled() {
                return;
            }
            let failures = {
                let refresh = lock(&self.mail).refresh;
                let mut state = lock(&self.state);
                state.checking = refresh;
                if health.answered() {
                    state.failures = 0;
                    state.good = Some(health.clone());
                } else {
                    state.failures = state.failures.saturating_add(1);
                }
                state.latest = Some(health);
                state.failures
            };
            (self.changed)();
            let wait = if failures == 0 { interval } else { backoff(failures, pace) };
            if !self.wait(Instant::now() + wait, pace.settle) {
                return;
            }
        }
    }

    /// Until it is time for the next check. `false` to stop.
    fn wait(&self, next: Instant, settle: Duration) -> bool {
        let mut mail = lock(&self.mail);
        loop {
            if mail.quit {
                return false;
            }
            let due = if mail.refresh { Instant::now() } else { mail.notice.map_or(next, |notice| next.min(notice + settle)) };
            let now = Instant::now();
            if now >= due {
                (mail.refresh, mail.notice) = (false, None);
                lock(&self.state).checking = true;
                return true;
            }
            mail = self.wake.wait_timeout(mail, due - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

fn backoff(failures: u32, pace: Pace) -> Duration {
    (pace.retry * 2u32.pow(failures.saturating_sub(1).min(10))).min(pace.longest_retry)
}

impl Health {
    /// Another antivirus than Defender keeps this PC safe.
    pub fn other_antivirus(&self) -> bool {
        self.windows == WindowsHealth::Good && !self.defender.as_ref().is_some_and(|status| status.in_charge())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::*;
    use crate::defender::tests::{health, healthy};
    use crate::defender::{DefenderStatus, Request};
    use crate::events::DefenderEvent;
    use crate::outcome::Error;

    fn snapshot(health: Health) -> ProtectionSnapshot {
        ProtectionSnapshot { checking: false, good: health.answered().then(|| health.clone()), latest: Some(health), failures: 0 }
    }

    fn titles(report: &ProtectionReport) -> Vec<&str> {
        report.issues.iter().map(|issue| issue.title).collect()
    }

    #[test]
    fn a_healthy_defender() {
        let report = snapshot(health(WindowsHealth::Good, Some(healthy()))).report(false);
        assert_eq!((report.state, report.headline), (ProtectionState::Protected, "Protected by Microsoft Defender"));
        assert_eq!(report.detail, "Real-time protection is on. Security intelligence updated 3 hours ago.");
        assert!(report.issues.is_empty() && !report.offer_update);

        let unknown = DefenderStatus { updated: None, cloud: None, ..healthy() };
        let report = snapshot(health(WindowsHealth::Good, Some(unknown))).report(false);
        assert_eq!(report.detail, "Real-time protection is on.");
        assert!(report.issues.is_empty());
    }

    #[test]
    fn weak_spots_of_a_defender_in_charge() {
        let weak = DefenderStatus { out_of_date: true, tamper_protection: false, cloud: Some(false), ..healthy() };
        let snapshot = snapshot(health(WindowsHealth::Good, Some(weak)));
        let report = snapshot.report(false);
        assert_eq!(
            titles(&report),
            ["Security intelligence is out of date", "Tamper protection is off", "Cloud-delivered protection is off"]
        );
        assert!(report.offer_update);
        // The page already names the policy.
        assert_eq!(titles(&snapshot.report(true)).len(), 2);
    }

    #[test]
    fn another_antivirus_is_not_blamed_for_defenders_settings() {
        let passive = DefenderStatus { mode: Some("Passive Mode".into()), out_of_date: true, ..Default::default() };
        for defender in [Some(passive), None] {
            let health = health(WindowsHealth::Good, defender);
            assert!(health.other_antivirus());
            let report = snapshot(health).report(false);
            assert_eq!((report.state, report.headline), (ProtectionState::Protected, "Protected by your antivirus"));
            assert!(report.issues.is_empty() && !report.offer_update);
        }
    }

    #[test]
    fn problems_are_named() {
        let report = snapshot(health(WindowsHealth::Poor, Some(healthy()))).report(false);
        assert_eq!((report.state, report.headline), (ProtectionState::AtRisk, "Your PC may not be protected"));
        let report = snapshot(Health::unknown()).report(false);
        assert_eq!((report.state, report.headline), (ProtectionState::Unavailable, "Protection status is unavailable right now"));
        assert_eq!(ProtectionSnapshot::default().report(false).state, ProtectionState::Checking);
    }

    #[test]
    fn a_failed_check_shows_the_last_good_one() {
        let mut snapshot = snapshot(health(WindowsHealth::Good, Some(healthy())));
        snapshot.latest = Some(Health::unknown());
        snapshot.failures = 2;
        assert_eq!(snapshot.report(false).state, ProtectionState::Protected);
        assert_eq!(
            snapshot.technical(|_| "12:00".into()),
            "Windows Security Center: Good. Defender mode: Normal. Real-time on, behavior monitoring on, cloud on, tamper protection on. \
             Intelligence version 1.449.1.0. Last checked 12:00. The last 2 checks failed; showing the last good result."
        );
        let silent = self::snapshot(health(WindowsHealth::Poor, None));
        assert_eq!(
            silent.technical(|_| "12:00".into()),
            "Windows Security Center: Poor. Microsoft Defender gave no details. Last checked 12:00."
        );
    }

    /// Answers with what the test sends, and says when it was asked.
    struct Script {
        asked: Mutex<Sender<()>>,
        answers: Mutex<Receiver<Health>>,
        /// Where the test gets hold of what Windows would call.
        listeners: Mutex<Sender<Listener>>,
        notices: bool,
    }

    type Listener = Arc<dyn Fn() + Send + Sync>;

    impl Defender for Script {
        fn health(&self, _: &Cancel) -> Health {
            let _ = lock(&self.asked).send(());
            lock(&self.answers).recv().unwrap_or_else(|_| Health::unknown())
        }
        fn run(&self, _: &Request, _: &Cancel) -> Result<(), Error> {
            unreachable!()
        }
        fn events(&self) -> Result<Vec<DefenderEvent>, Error> {
            unreachable!()
        }
        fn listen(&self, changed: Listener) -> Option<Box<dyn std::any::Any>> {
            lock(&self.listeners).send(changed).unwrap();
            self.notices.then(|| Box::new(()) as Box<dyn std::any::Any>)
        }
    }

    const LONG: Duration = Duration::from_secs(20);
    const NEVER: Duration = Duration::from_secs(3_600);
    const SOON: Duration = Duration::from_millis(5);
    const STILL: Duration = Duration::from_millis(80);

    struct Stage {
        monitor: ProtectionMonitor,
        asked: Receiver<()>,
        answer: Sender<Health>,
        changes: Receiver<()>,
        notify: Listener,
    }

    fn stage(pace: Pace, notices: bool) -> Stage {
        let ((ask, asked), (answer, answers), (change, changes), (listen, listeners)) = (channel(), channel(), channel(), channel());
        let change = Mutex::new(change);
        let changed = Arc::new(move || {
            let _ = lock(&change).send(());
        });
        let script = Script { asked: Mutex::new(ask), answers: Mutex::new(answers), listeners: Mutex::new(listen), notices };
        let monitor = ProtectionMonitor::with(Arc::new(script), pace, changed);
        Stage { monitor, asked, answer, changes, notify: listeners.recv_timeout(LONG).unwrap() }
    }

    impl Stage {
        fn check(&self, health: Health) -> ProtectionSnapshot {
            self.asked.recv_timeout(LONG).unwrap();
            assert!(self.monitor.snapshot().checking);
            self.answer.send(health).unwrap();
            self.changes.recv_timeout(LONG).unwrap();
            self.monitor.snapshot()
        }
        fn quiet(&self) {
            assert!(self.asked.recv_timeout(STILL).is_err());
        }
    }

    const SLOW: Pace = Pace { rarely: NEVER, often: NEVER, retry: NEVER, longest_retry: NEVER, settle: SOON };

    fn good() -> Health {
        health(WindowsHealth::Good, Some(healthy()))
    }

    #[test]
    fn checks_at_the_start_on_request_and_when_windows_says_so() {
        let stage = stage(SLOW, true);
        let first = stage.check(good());
        assert!(!first.checking && first.good.is_some() && first.failures == 0);
        stage.quiet();

        stage.monitor.refresh();
        stage.check(good());
        stage.quiet();
        // Fresh, so showing the page asks for nothing.
        stage.monitor.refresh_if_stale();
        stage.quiet();

        // A burst is one change.
        for _ in 0..5 {
            (stage.notify)();
        }
        stage.check(good());
        stage.quiet();
    }

    #[test]
    fn stale_results_are_refreshed() {
        let stage = stage(SLOW, true);
        let mut old = good();
        old.checked -= STALE + Duration::from_secs(1);
        stage.check(old);
        stage.monitor.refresh_if_stale();
        stage.check(good());
    }

    #[test]
    fn asks_often_only_without_notices() {
        let pace = Pace { often: SOON, ..SLOW };
        let polling = stage(pace, false);
        polling.check(good());
        polling.check(good());
        let notified = stage(pace, true);
        notified.check(good());
        notified.quiet();
    }

    #[test]
    fn failures_are_retried_and_keep_the_last_good_result() {
        let stage = stage(Pace { retry: SOON, longest_retry: SOON, ..SLOW }, true);
        stage.check(good());
        stage.monitor.refresh();
        let failed = stage.check(Health::unknown());
        assert!(failed.failures == 1 && failed.good.is_some() && !failed.latest.unwrap().answered());
        assert_eq!(stage.check(Health::unknown()).failures, 2);
        assert_eq!(stage.check(good()).failures, 0);
        stage.quiet();
    }

    #[test]
    fn waits_longer_after_every_failure() {
        let seconds = |failures| backoff(failures, PACE).as_secs();
        assert_eq!([1, 2, 3, 6, 7, 40].map(seconds), [5, 10, 20, 160, 300, 300]);
    }

    #[test]
    fn a_stuck_check_does_not_hold_up_closing() {
        let stage = stage(SLOW, true);
        stage.asked.recv_timeout(LONG).unwrap();
        let started = Instant::now();
        let Stage { monitor, answer, .. } = stage;
        drop(monitor);
        assert!(started.elapsed() < LONG);
        drop(answer);
    }
}
