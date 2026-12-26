//! Applies and undoes the administrator items.
//!
//! What was there is journalled before each change, and every change is read back. Undo restores only what still holds
//! Soltex's value, and only values the action itself handles, because the journal is an ordinary file. App removals are
//! final; an item's other changes can still be undone.

use std::io;
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use soltex_win::registry::Hive;

use crate::engine::{Clock, HistoryEntry, group_operations};
use crate::journal::{ChangeJournal, JournalKind, JournalRecord, OperationId, newest_per_value, open_intents};
use crate::registry::plain;
use crate::system_catalog::{
    App, Blocked, RULE_TAG, SystemAction, SystemItem, allowed_policy, restorable, rule_names, system_item, system_items,
    weakens_protection, weakens_updates,
};
use crate::value::RegistryValue;

/// An error is a short sentence for people.
pub type HostResult<T> = Result<T, String>;

/// What the engine needs from Windows. The real one needs administrator rights to change anything.
pub trait SystemHost: Send + Sync {
    fn read(&self, hive: Hive, path: &str, name: &str) -> HostResult<RegistryValue>;
    fn write(&self, hive: Hive, path: &str, name: &str, value: &RegistryValue) -> HostResult<()>;
    /// 2 automatic, 3 by hand, 4 disabled; `None` when the service isn't installed.
    fn service_start(&self, service: &str) -> HostResult<Option<i32>>;
    /// Also stops a service it disables.
    fn set_service_start(&self, service: &str, start: i32) -> HostResult<()>;
    /// Starts a service now. One that already runs counts as started.
    fn start_service(&self, service: &str) -> HostResult<()>;
    /// `None` when there is no such task.
    fn task_enabled(&self, path: &str) -> HostResult<Option<bool>>;
    fn set_task_enabled(&self, path: &str, enabled: bool) -> HostResult<()>;
    fn firewall_rule_exists(&self, rule: &str) -> HostResult<bool>;
    fn add_firewall_block(&self, rule: &str, blocked: Blocked) -> HostResult<()>;
    fn remove_firewall_rule(&self, rule: &str) -> HostResult<()>;
    /// `None` when the app isn't on this PC at all.
    fn app_installed(&self, app: App) -> HostResult<Option<bool>>;
    fn remove_app(&self, app: App, name: &str) -> HostResult<()>;
    /// A browser other than Edge is installed. Edge is never removed without one.
    fn other_browser_installed(&self) -> HostResult<bool>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemState {
    NotApplied,
    Partial,
    Applied,
    NotPresent,
}

impl SystemState {
    /// The word next to the item; empty when there is nothing to say.
    pub fn label(self) -> &'static str {
        match self {
            Self::NotApplied => "",
            Self::Partial => "Partly done",
            Self::Applied => "Done",
            Self::NotPresent => "Not on this PC",
        }
    }

    /// Applying the item would change something.
    pub fn actionable(self) -> bool {
        matches!(self, Self::NotApplied | Self::Partial)
    }
}

#[derive(Clone, Debug)]
pub struct SystemItemStatus {
    pub item: &'static SystemItem,
    pub state: SystemState,
    pub can_undo: bool,
}

/// What happened to one item, as the helper reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SystemResult {
    pub item_id: String,
    pub ok: bool,
    #[serde(default)]
    pub message: String,
}

impl SystemResult {
    fn new(item: &SystemItem, ok: bool, message: impl Into<String>) -> Self {
        Self { item_id: item.id.into(), ok, message: message.into() }
    }

    /// Done, with nothing else to say.
    pub(crate) fn is_plain(&self) -> bool {
        self.ok && (self.message == DONE || self.message == UNDONE)
    }
}

const DONE: &str = "Done";
const UNDONE: &str = "Undone";

/// Slow: Windows can take a second to list its apps and tasks, and changes take longer. Call from a worker thread.
pub struct SystemEngine {
    host: Arc<dyn SystemHost>,
    journal: ChangeJournal,
    clock: Clock,
}

impl SystemEngine {
    pub fn new(host: Arc<dyn SystemHost>, journal: ChangeJournal) -> Self {
        Self::with_clock(host, journal, Arc::new(SystemTime::now))
    }

    pub(crate) fn with_clock(host: Arc<dyn SystemHost>, journal: ChangeJournal, clock: Clock) -> Self {
        Self { host, journal, clock }
    }

    pub fn inspect(&self, item: &'static SystemItem) -> SystemItemStatus {
        let (mut present, mut done) = (0, 0);
        for action in item.actions {
            // A value Windows can't report counts as not on this PC.
            let Ok(Some(now)) = self.current(action) else { continue };
            present += 1;
            done += usize::from(now == desired(action));
        }
        let state = match (present, done) {
            (0, _) => SystemState::NotPresent,
            _ if done == present => SystemState::Applied,
            (_, 0) => SystemState::NotApplied,
            _ => SystemState::Partial,
        };
        let undoable =
            |r: &JournalRecord| matching(item, r).is_some_and(|a| !is_removal(a) && r.after == desired(a) && restorable(a, &r.before));
        SystemItemStatus { item, state, can_undo: self.live(item).iter().any(undoable) }
    }

    pub fn inspect_all(&self) -> Vec<SystemItemStatus> {
        system_items().iter().map(|item| self.inspect(item)).collect()
    }

    /// Items with a value Soltex set that is different now: a Windows update turned something back on, or a removed app
    /// came back. A part whose last attempt failed, that was undone or that the user kept doesn't count.
    pub fn drifted(&self) -> Vec<&'static SystemItem> {
        let changed_back = |item: &SystemItem| {
            let latest = self.latest(item, |kind| !matches!(kind, JournalKind::Intent | JournalKind::Abandoned | JournalKind::RolledBack));
            latest.iter().filter(|r| took_effect(r.kind)).any(|r| {
                let now = matching(item, r).map(|action| self.current(action));
                matches!(now, Some(Ok(Some(now))) if now != r.after)
            })
        };
        system_items().iter().filter(|item| changed_back(item) && self.inspect(item).state.actionable()).collect()
    }

    /// Applies items one by one; a failure is reported and the next change still runs.
    pub fn apply(&self, items: &[&'static SystemItem]) -> Vec<SystemResult> {
        items.iter().map(|item| self.apply_item(item)).collect()
    }

    fn apply_item(&self, item: &SystemItem) -> SystemResult {
        let refused = self.refusal(item).and_then(|()| OperationId::new().map_err(|error| plain(&error)));
        let operation = match refused {
            Ok(operation) => operation,
            Err(reason) => return SystemResult::new(item, false, reason),
        };
        let mut failures = Vec::new();
        // Removals first: the item's policies assume the app is gone, so they are left alone when it could not be removed.
        for removals in [true, false] {
            if !failures.is_empty() {
                break;
            }
            for action in item.actions.iter().filter(|action| is_removal(action) == removals) {
                if let Err(failure) = self.apply_action(operation, item, action) {
                    failures.push(format!("{}: {failure}", describe(action)));
                }
            }
        }
        if failures.is_empty() { SystemResult::new(item, true, DONE) } else { SystemResult::new(item, false, failures.join("; ")) }
    }

    fn refusal(&self, item: &SystemItem) -> HostResult<()> {
        let removes_edge = item.actions.iter().any(|a| matches!(a, SystemAction::RemoveApp { app: App::Edge, .. }));
        if removes_edge && self.host.app_installed(App::Edge)? == Some(true) && !self.host.other_browser_installed()? {
            return Err("Install another browser first; Edge is the only one on this PC.".into());
        }
        Ok(())
    }

    /// `Ok` when the change is in place, or there is nothing to change on this PC.
    fn apply_action(&self, operation: OperationId, item: &SystemItem, action: &SystemAction) -> HostResult<()> {
        let desired = desired(action);
        let Some(before) = self.current(action)? else { return Ok(()) };
        if before == desired {
            return Ok(());
        }
        // Undo writes back only DWORD policies, so one stored as another type is left alone rather than lost.
        if matches!(action, SystemAction::Policy { .. }) && !matches!(before, RegistryValue::Absent | RegistryValue::Dword(_)) {
            return Err("stored as another kind of value, so it was left as it is".into());
        }
        let (path, name) = key(action);
        let intent = JournalRecord {
            kind: JournalKind::Intent,
            operation_id: operation,
            setting_id: item.id.into(),
            path,
            name: name.into(),
            before,
            after: desired,
            at: (self.clock)(),
            note: None,
        };
        self.journal.append(intent.clone()).map_err(unrecorded)?;
        let outcome = self.write(action, &intent.after).and_then(|()| match self.current(action)? {
            Some(now) if now == intent.after => Ok(()),
            // A removed Store app is simply no longer on this PC.
            None if is_removal(action) => Ok(()),
            _ => Err("Windows did not keep the change.".into()),
        });
        if let Err(failure) = outcome {
            // Without this record the next run settles the intent from what is on this PC.
            let _ = self.journal.append(intent.settled(JournalKind::Failed, (self.clock)(), Some(&failure)));
            return Err(failure);
        }
        self.journal.append(intent.settled(JournalKind::Applied, (self.clock)(), None)).map_err(|error| {
            // A change without a record could not be undone.
            if !is_removal(action) {
                let _ = self.write(action, &intent.before);
            }
            unrecorded(error)
        })
    }

    pub fn undo(&self, items: &[&'static SystemItem]) -> Vec<SystemResult> {
        items.iter().map(|item| self.undo_item(item)).collect()
    }

    fn undo_item(&self, item: &SystemItem) -> SystemResult {
        let mut undo = Undo::default();
        for change in self.live(item) {
            let action = matching(item, &change);
            if action.is_some_and(is_removal) {
                continue; // final; the result says how to get the app back
            }
            if let Err(error) = self.undo_change(&change, action, &mut undo) {
                undo.failures.push(format!("{}: {error}", action.map_or_else(|| "change".into(), describe)));
            }
        }
        if !undo.failures.is_empty() {
            return SystemResult::new(item, false, undo.failures.join("; "));
        }
        let mut extra = undo.notes;
        extra.extend(item.reinstall_hint());
        let with = |head: &str| if extra.is_empty() { head.to_owned() } else { format!("{head}. {}", extra.join(" ")) };
        match undo {
            Undo { restored: 1.., .. } => SystemResult::new(item, true, with(UNDONE)),
            Undo { kept: 1.., .. } => SystemResult::new(item, true, with("Changed since; kept")),
            _ if item.removes_apps() => SystemResult::new(item, false, extra.join(" ")),
            _ => SystemResult::new(item, true, with("Nothing left to undo")),
        }
    }

    fn undo_change(&self, change: &JournalRecord, action: Option<&SystemAction>, undo: &mut Undo) -> HostResult<()> {
        let skip = |now: RegistryValue, note: &str| {
            let mut record = change.settled(JournalKind::UndoSkipped, (self.clock)(), Some(note));
            record.before = std::mem::replace(&mut record.after, now);
            self.journal.append(record).map_err(unrecorded)
        };
        let Some(action) = action.filter(|action| change.after == desired(action)) else {
            return skip(change.after.clone(), "Not a change this app makes; left as it is.");
        };
        if !restorable(action, &change.before) {
            let updates = matches!(action, SystemAction::Policy { path, name, .. } if weakens_updates(path, name, &change.before));
            let note = if updates {
                "Automatic updates stay on."
            } else {
                "The earlier value is not one this app restores, so it was left as it is."
            };
            undo.note(note.into());
            return skip(change.after.clone(), note);
        }
        let Some(now) = self.current(action)? else {
            return skip(change.after.clone(), "No longer on this PC.");
        };
        if now != change.after {
            undo.kept += 1;
            return skip(now, "Changed since; kept.");
        }
        self.write(action, &change.before)?;
        if self.current(action)?.as_ref() != Some(&change.before) {
            return Err("Windows did not keep the previous state.".into());
        }
        let mut record = change.settled(JournalKind::Undone, (self.clock)(), None);
        std::mem::swap(&mut record.before, &mut record.after);
        self.journal.append(record).map_err(unrecorded)?;
        undo.restored += 1;
        // Disabling stopped the service; back to automatic, it runs again now rather than only after a restart.
        if let SystemAction::DisableService(service) = action
            && change.before == RegistryValue::Dword(2)
            && self.host.start_service(service).is_err()
        {
            undo.note(format!("The {service} service starts again after a restart."));
        }
        Ok(())
    }

    /// What Soltex changed as administrator, newest first. These are undone on the Full De-Windows card, not in History.
    pub fn history(&self, limit: usize) -> Vec<HistoryEntry> {
        use JournalKind::{Applied, Failed, Kept, Recovered, UndoSkipped, Undone};
        self.journal.read(|records| {
            let shown = records.iter().filter(|r| matches!(r.kind, Applied | Recovered | Failed | Undone | UndoSkipped | Kept));
            let mut entries = group_operations(shown);
            entries.truncate(limit);
            let entry = |(first, at): (&JournalRecord, SystemTime)| {
                let item = system_item(&first.setting_id);
                let removed = || {
                    let same = records.iter().filter(|r| r.operation_id == first.operation_id && r.kind == first.kind);
                    same.into_iter().any(|r| r.path.starts_with("app:"))
                };
                let note = first.note.as_deref().unwrap_or_default().trim_end_matches('.');
                let summary = match first.kind {
                    Applied | Recovered if removed() => {
                        let hint = item.and_then(SystemItem::reinstall_hint).unwrap_or_else(|| "Can't be undone.".into());
                        format!("Removed by Full De‑Windows. {hint}")
                    }
                    Applied | Recovered => "Changed by Full De‑Windows. Undo it on Home › Full De‑Windows.".into(),
                    Failed => format!("Full De‑Windows: Could not change: {}", first.note.as_deref().unwrap_or_default()),
                    Undone => "Full De‑Windows: Undone".into(),
                    Kept => "Full De‑Windows: Kept as it is now".into(),
                    _ if note.is_empty() => "Full De‑Windows: Undo kept a newer value".into(),
                    _ => format!("Full De‑Windows: {note}"),
                };
                HistoryEntry {
                    operation: first.operation_id,
                    id: first.setting_id.clone(),
                    title: item.map_or_else(|| first.setting_id.clone(), |item| item.title.into()),
                    at,
                    summary,
                    can_undo: false,
                }
            };
            entries.into_iter().map(entry).collect()
        })
    }

    /// Settles changes a crash of the helper left open: what is on this PC now decides whether each took effect. One whose
    /// state can't be read stays open for the next run. Returns how many were settled.
    pub fn reconcile(&self) -> usize {
        let open: Vec<JournalRecord> = self.journal.read(|records| open_intents(records).into_iter().cloned().collect());
        let settle = |intent: &JournalRecord| {
            let action = system_item(&intent.setting_id).and_then(|item| matching(item, intent)).filter(|a| intent.after == desired(a));
            let took_effect = match action {
                Some(action) => match self.current(action)? {
                    Some(now) => now == intent.after,
                    None => is_removal(action),
                },
                None => false,
            };
            let (kind, note) = if took_effect {
                (JournalKind::Recovered, "The administrator helper stopped during this change; the change had taken effect.")
            } else {
                (JournalKind::Abandoned, "The administrator helper stopped before this change took effect.")
            };
            self.journal.append(intent.settled(kind, (self.clock)(), Some(note))).map_err(unrecorded)
        };
        open.iter().filter(|intent| settle(intent).is_ok()).count()
    }

    /// The state now, or `None` when there is no such thing on this PC.
    fn current(&self, action: &SystemAction) -> HostResult<Option<RegistryValue>> {
        let state = |on: bool| RegistryValue::Dword(i32::from(on));
        Ok(match *action {
            SystemAction::Policy { hive, path, name, .. } => Some(self.host.read(hive, path, name)?),
            SystemAction::DisableService(service) => self.host.service_start(service)?.map(RegistryValue::Dword),
            SystemAction::DisableTask(path) => self.host.task_enabled(path)?.map(state),
            SystemAction::BlockNetwork { rule, .. } => {
                let [current, earlier] = rule_names(rule);
                Some(state(self.host.firewall_rule_exists(&current)? || self.host.firewall_rule_exists(&earlier)?))
            }
            SystemAction::RemoveApp { app, .. } => self.host.app_installed(app)?.map(state),
        })
    }

    /// The last guard before Windows: holds whatever the catalogue or the journal says.
    fn write(&self, action: &SystemAction, value: &RegistryValue) -> HostResult<()> {
        match (*action, value) {
            (SystemAction::Policy { hive, path, name, .. }, value) => {
                if !allowed_policy(hive, path) || weakens_protection(path, name) {
                    return Err("This location is outside what De-Windows may change.".into());
                }
                if weakens_updates(path, name, value) {
                    return Err("This would turn off automatic updates, so it is not changed.".into());
                }
                self.host.write(hive, path, name, value)
            }
            (SystemAction::DisableService(service), RegistryValue::Dword(start @ 2..=4)) => self.host.set_service_start(service, *start),
            (SystemAction::DisableTask(path), RegistryValue::Dword(on @ 0..=1)) => self.host.set_task_enabled(path, *on == 1),
            (SystemAction::BlockNetwork { rule, blocked }, RegistryValue::Dword(1)) => {
                self.host.add_firewall_block(&format!("{RULE_TAG}{rule}"), blocked)
            }
            (SystemAction::BlockNetwork { rule, .. }, RegistryValue::Dword(0)) => {
                for name in rule_names(rule) {
                    if self.host.firewall_rule_exists(&name)? {
                        self.host.remove_firewall_rule(&name)?;
                    }
                }
                Ok(())
            }
            (SystemAction::RemoveApp { app, name }, RegistryValue::Dword(0)) => self.host.remove_app(app, name),
            _ => Err("This is not a state this app sets.".into()),
        }
    }

    /// The latest change of each value that is not undone, skipped or kept.
    fn live(&self, item: &SystemItem) -> Vec<JournalRecord> {
        use JournalKind::{Kept, UndoSkipped, Undone};
        let mut live = self.latest(item, |kind| took_effect(kind) || matches!(kind, Undone | UndoSkipped | Kept));
        live.retain(|r| took_effect(r.kind));
        live
    }

    fn latest(&self, item: &SystemItem, counts: impl Fn(JournalKind) -> bool) -> Vec<JournalRecord> {
        self.journal.read(|records| newest_per_value(records, item.id, counts).into_iter().cloned().collect())
    }
}

#[derive(Default)]
struct Undo {
    restored: usize,
    kept: usize,
    notes: Vec<String>,
    failures: Vec<String>,
}

impl Undo {
    fn note(&mut self, note: String) {
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }
}

fn unrecorded(error: io::Error) -> String {
    format!("the change history could not be saved: {}", plain(&error))
}

fn took_effect(kind: JournalKind) -> bool {
    matches!(kind, JournalKind::Applied | JournalKind::Recovered)
}

fn is_removal(action: &SystemAction) -> bool {
    matches!(action, SystemAction::RemoveApp { .. })
}

fn desired(action: &SystemAction) -> RegistryValue {
    RegistryValue::Dword(match *action {
        SystemAction::Policy { value, .. } => value,
        SystemAction::DisableService(_) => 4,
        SystemAction::BlockNetwork { .. } => 1,
        SystemAction::DisableTask(_) | SystemAction::RemoveApp { .. } => 0,
    })
}

/// Where the journal records an action.
fn key(action: &SystemAction) -> (String, &'static str) {
    match *action {
        SystemAction::Policy { hive: Hive::LocalMachine, path, name, .. } => (format!(r"HKLM\{path}"), name),
        SystemAction::Policy { path, name, .. } => (format!(r"HKCU\{path}"), name),
        SystemAction::DisableService(service) => (format!("service:{service}"), "Start"),
        SystemAction::DisableTask(path) => (format!("task:{path}"), "Enabled"),
        SystemAction::BlockNetwork { rule, .. } => (format!("firewall:{RULE_TAG}{rule}"), "Exists"),
        SystemAction::RemoveApp { app, name } => {
            let app = match app {
                App::OneDrive => format!("OneDrive:{name}"),
                App::Edge => format!("Edge:{name}"),
                App::Store(package) => format!("Store:{package}"),
            };
            (format!("app:{app}"), "Installed")
        }
    }
}

/// The item's action a record is about. Firewall rules may have been recorded under their earlier name.
fn matching(item: &SystemItem, record: &JournalRecord) -> Option<&'static SystemAction> {
    item.actions.iter().find(|action| match action {
        SystemAction::BlockNetwork { rule, .. } => {
            record.name == "Exists" && record.path.strip_prefix("firewall:").is_some_and(|name| rule_names(rule).iter().any(|r| r == name))
        }
        _ => key(action) == (record.path.clone(), record.name.as_str()),
    })
}

fn describe(action: &SystemAction) -> String {
    match *action {
        SystemAction::Policy { name, .. } | SystemAction::RemoveApp { name, .. } => name.into(),
        SystemAction::DisableService(service) => format!("{service} service"),
        SystemAction::DisableTask(path) => format!("{} task", path.rsplit('\\').next().unwrap_or(path)),
        SystemAction::BlockNetwork { rule, .. } => format!("{RULE_TAG}{rule}"),
    }
}

#[cfg(test)]
pub(crate) mod tests;
