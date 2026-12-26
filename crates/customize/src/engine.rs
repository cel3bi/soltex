//! Reads, changes and undoes the per-user settings.
//!
//! Each write is journalled before it happens and read back after. The values of one setting change together or not at
//! all. Undo restores only values that still hold what Soltex wrote, so a newer change by the user or another app stays.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::SystemTime;

use soltex_win::registry::Hive;

use crate::catalog::{Setting, Target, settings};
use crate::journal::{ChangeJournal, JournalKind, JournalRecord, OperationId, newest_per_value, open_intents};
use crate::notify::notify_windows;
use crate::registry::{RegistryStore, WindowsRegistry, denied, plain};
use crate::value::RegistryValue;
use crate::windows_info::windows_build;

/// What a change or undo says when Windows refused the write.
pub const BLOCKED_BY_WINDOWS: &str = "Windows doesn't let apps change this. Use Windows Settings instead.";

/// A value undo could not put back.
const UNCHANGEABLE: &str = "This is stored in a form this app does not change, so it was left as it is.";

/// What is true right now for one setting.
#[derive(Clone, Debug)]
pub struct SettingState {
    pub setting: &'static Setting,
    /// The option that matches what is set now; `None` for a value of its own.
    pub choice: Option<usize>,
    /// The setting is part of the De-Windows profile and as the profile sets it, whoever set it.
    pub in_place: bool,
    /// The setting's fixed remark, and a policy that may also govern it.
    pub notes: Vec<String>,
    /// Why the setting can't be used on this PC.
    pub not_applicable: Option<&'static str>,
    pub can_undo: bool,
    /// Windows refused the last change, and the value is still the one it kept. Show a link to Windows Settings.
    pub blocked_by_windows: bool,
}

impl SettingState {
    /// The row's control can be used. `scheduled`: automatic dark mode sets this row now.
    pub fn enabled(&self, scheduled: bool) -> bool {
        self.not_applicable.is_none() && !scheduled
    }

    /// The text under the row, or `None` when there is nothing to say.
    pub fn row_note(&self, scheduled: bool) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        if self.blocked_by_windows {
            parts.push(BLOCKED_BY_WINDOWS);
        }
        if scheduled {
            parts.push("Set by automatic dark mode.");
        }
        parts.extend(self.not_applicable);
        parts.extend(self.notes.iter().map(String::as_str));
        if !scheduled && self.choice.is_none() && !self.setting.is_switch {
            parts.push("Set to a value not listed here.");
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeOutcome {
    Applied,
    AlreadyInPlace,
    NotApplicable,
    Refused,
    Failed,
}

#[derive(Clone, Debug)]
pub struct ChangeResult {
    pub setting: &'static Setting,
    pub outcome: ChangeOutcome,
    pub message: String,
    /// Windows denied the write. It guards some values from apps, such as the Widgets button on 24H2 and later.
    pub blocked_by_windows: bool,
}

impl ChangeResult {
    fn new(setting: &'static Setting, outcome: ChangeOutcome, message: impl Into<String>) -> Self {
        Self { setting, outcome, message: message.into(), blocked_by_windows: false }
    }

    /// The setting is not as it was asked to be.
    pub fn failed(&self) -> bool {
        matches!(self.outcome, ChangeOutcome::Failed | ChangeOutcome::Refused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoOutcome {
    Restored,
    ChangedSince,
    NothingToUndo,
    Failed,
}

#[derive(Clone, Debug)]
pub struct UndoResult {
    pub setting: &'static Setting,
    pub outcome: UndoOutcome,
    pub message: String,
}

/// One operation as History lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub operation: OperationId,
    /// The setting's or item's id.
    pub id: String,
    pub title: String,
    pub at: SystemTime,
    pub summary: String,
    pub can_undo: bool,
}

/// How much of the De-Windows profile is in place on this PC.
#[derive(Clone, Debug)]
pub struct ProfileState {
    pub total: usize,
    pub done: usize,
    /// What applying the profile would change; [`Setting::profile_title`] says how.
    pub pending: Vec<&'static Setting>,
    /// The profile's settings Soltex changed and can put back.
    pub undoable: Vec<&'static Setting>,
}

impl ProfileState {
    /// Counts what is set now, whoever set it.
    pub fn summary(&self) -> String {
        if self.done == self.total {
            format!("All {} already in place", self.total)
        } else {
            format!("{} of {} already in place", self.done, self.total)
        }
    }
}

pub(crate) type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// Changes wait for each other, so any thread may call this. Reading takes a few registry reads; everything that changes
/// a value also writes the journal and tells Windows, so call it from a worker thread.
pub struct ChangeEngine {
    registry: Arc<dyn RegistryStore>,
    journal: ChangeJournal,
    windows_build: u32,
    notify: Arc<dyn Fn() + Send + Sync>,
    clock: Clock,
    changing: Mutex<()>,
    /// Settings whose last change Windows refused, with the choice it kept.
    blocked: Mutex<HashMap<&'static str, Option<usize>>>,
    home_edition: OnceLock<bool>,
    recovered: usize,
}

struct Failure {
    message: String,
    blocked: bool,
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        if denied(&error) {
            Self { message: BLOCKED_BY_WINDOWS.into(), blocked: true }
        } else {
            Self { message: plain(&error), blocked: false }
        }
    }
}

impl ChangeEngine {
    /// The engine for this account. `data` is Soltex's folder, normally [`soltex_win::paths::soltex_data`].
    pub fn open(data: &Path) -> io::Result<Self> {
        let journal = ChangeJournal::open(data.join(r"Customize\journal-v1.jsonl"))?;
        Ok(Self::new(Arc::new(WindowsRegistry), journal, windows_build(), Arc::new(notify_windows)))
    }

    /// `notify` runs once after each change, on the thread that made it.
    pub fn new(registry: Arc<dyn RegistryStore>, journal: ChangeJournal, windows_build: u32, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_clock(registry, journal, windows_build, notify, Arc::new(SystemTime::now))
    }

    pub(crate) fn with_clock(
        registry: Arc<dyn RegistryStore>,
        journal: ChangeJournal,
        windows_build: u32,
        notify: Arc<dyn Fn() + Send + Sync>,
        clock: Clock,
    ) -> Self {
        let mut engine = Self {
            registry,
            journal,
            windows_build,
            notify,
            clock,
            changing: Mutex::default(),
            blocked: Mutex::default(),
            home_edition: OnceLock::new(),
            recovered: 0,
        };
        engine.recovered = engine.reconcile();
        engine
    }

    pub fn journal(&self) -> &ChangeJournal {
        &self.journal
    }

    /// Interrupted changes found and settled when the engine started.
    pub fn recovered_on_start(&self) -> usize {
        self.recovered
    }

    pub fn inspect(&self, setting: &'static Setting) -> SettingState {
        let mut notes: Vec<String> = setting.note.iter().map(|note| note.to_string()).collect();
        let (mut choice, mut in_place) = (None, false);
        match self.current(setting) {
            Ok(current) => {
                choice = choice_of(setting, &current);
                in_place = setting.in_profile && setting.targets.iter().zip(&current).all(|(t, stored)| matches(t, stored, &t.profile));
            }
            Err(error) => notes.push(format!("Could not read this setting: {}", plain(&error))),
        }
        if setting.policies.iter().any(|hint| self.registry.read(hint.hive, hint.path, hint.name).is_ok_and(|value| value.exists())) {
            let ignored = "A policy for this is also set; Windows Home may ignore it.";
            let wins = "A policy on this PC controls this, so a change here may not take effect.";
            notes.push(if self.is_home_edition() { ignored } else { wins }.into());
        }
        SettingState {
            setting,
            choice,
            in_place,
            notes,
            not_applicable: self.not_applicable(setting),
            can_undo: self.can_undo(setting),
            blocked_by_windows: self.still_blocked(setting, choice),
        }
    }

    pub fn inspect_all(&self, settings: impl IntoIterator<Item = &'static Setting>) -> Vec<SettingState> {
        settings.into_iter().map(|setting| self.inspect(setting)).collect()
    }

    /// Picks one of the setting's options (a switch: 0 is off, 1 is on).
    pub fn apply_choice(&self, setting: &'static Setting, choice: usize) -> ChangeResult {
        self.apply_choices(&[(setting, choice)]).remove(0)
    }

    /// Picks an option for each of several settings, and tells Windows once at the end.
    pub fn apply_choices(&self, choices: &[(&'static Setting, usize)]) -> Vec<ChangeResult> {
        self.change_all(choices.iter().map(|&(setting, choice)| (setting, setting.choices.get(choice).map(|c| c.values.clone()))))
    }

    /// Sets these settings as the De-Windows profile has them. One that isn't part of the profile is left out.
    pub fn apply_profile(&self, settings: &[&'static Setting]) -> Vec<ChangeResult> {
        let profile = settings.iter().filter(|s| s.in_profile);
        self.change_all(profile.map(|&s| (s, Some(s.targets.iter().map(|t| t.profile.clone()).collect()))))
    }

    fn change_all(&self, changes: impl Iterator<Item = (&'static Setting, Option<Vec<RegistryValue>>)>) -> Vec<ChangeResult> {
        let results: Vec<ChangeResult> = {
            let _alone = self.alone();
            changes.map(|(setting, wanted)| self.change(setting, wanted)).collect()
        };
        if results.iter().any(|r| matches!(r.outcome, ChangeOutcome::Applied | ChangeOutcome::Failed)) {
            (self.notify)();
        }
        results
    }

    fn change(&self, setting: &'static Setting, wanted: Option<Vec<RegistryValue>>) -> ChangeResult {
        let Some(wanted) = wanted else {
            return ChangeResult::new(setting, ChangeOutcome::Refused, "This setting has no such option.");
        };
        if let Some(reason) = self.not_applicable(setting) {
            return ChangeResult::new(setting, ChangeOutcome::NotApplicable, reason);
        }
        if self.current(setting).is_ok_and(|current| gives(setting, &current, &wanted)) {
            return ChangeResult::new(setting, ChangeOutcome::AlreadyInPlace, "Already set.");
        }
        self.write(setting, wanted.into_iter().map(Some).collect(), format!("Changed. {}.", setting.takes_effect.when()))
    }

    /// Writes a value for each target, in target order; `None` leaves that value alone. Nothing is written when any of
    /// them is stored in a form that could not be put back.
    fn write(&self, setting: &'static Setting, values: Vec<Option<RegistryValue>>, success: String) -> ChangeResult {
        let result = |outcome, message: &str| ChangeResult::new(setting, outcome, message);
        if setting.targets.iter().any(Target::is_protected) {
            return result(ChangeOutcome::Refused, "This affects security or updates, so it is not changed.");
        }
        let mut plan = Vec::new();
        for (target, wanted) in setting.targets.iter().zip(values) {
            let Some(wanted) = wanted else { continue };
            let before = match self.read(target) {
                Ok(before) => before,
                Err(error) => return result(ChangeOutcome::Failed, &Failure::from(error).message),
            };
            if matches(target, &before, &wanted) {
                continue;
            }
            match compose(target, &before, wanted) {
                Some(desired) if !matches!(before, RegistryValue::Unsupported(_)) => plan.push((target, before, desired)),
                _ => return result(ChangeOutcome::Refused, UNCHANGEABLE),
            }
        }

        let operation = match OperationId::new() {
            Ok(operation) => operation,
            Err(error) => return result(ChangeOutcome::Failed, &plain(&error)),
        };
        let mut done: Vec<JournalRecord> = Vec::new();
        for (target, before, desired) in plan {
            let intent = JournalRecord {
                kind: JournalKind::Intent,
                operation_id: operation,
                setting_id: setting.id.into(),
                path: target.path.into(),
                name: target.name.into(),
                before,
                after: desired,
                at: (self.clock)(),
                note: None,
            };
            if let Err(failure) = self.write_value(&intent) {
                self.roll_back(&done);
                let choice = self.current(setting).ok().and_then(|current| choice_of(setting, &current));
                let mut blocked = self.blocked();
                if failure.blocked {
                    blocked.insert(setting.id, choice);
                } else {
                    blocked.remove(setting.id);
                }
                drop(blocked);
                return ChangeResult { blocked_by_windows: failure.blocked, ..result(ChangeOutcome::Failed, &failure.message) };
            }
            done.push(intent);
        }
        self.blocked().remove(setting.id);
        result(ChangeOutcome::Applied, &success)
    }

    /// Journals, writes and checks one value.
    fn write_value(&self, intent: &JournalRecord) -> Result<(), Failure> {
        let unrecorded = |error: io::Error| Failure {
            message: format!("The change history could not be saved, so this was not changed: {}", plain(&error)),
            blocked: false,
        };
        self.journal.append(intent.clone()).map_err(unrecorded)?;
        let (path, name) = (&intent.path, &intent.name);
        let written = self.registry.write(path, name, &intent.after).map_err(Failure::from).and_then(|()| {
            let now = self.registry.read(Hive::CurrentUser, path, name)?;
            if now == intent.after {
                return Ok(());
            }
            Err(Failure { message: format!("Windows did not keep the new value (it read back as {now})."), blocked: false })
        });
        if let Err(failure) = written {
            // Without this record the next start settles the intent from what is in the registry.
            let _ = self.journal.append(intent.settled(JournalKind::Failed, (self.clock)(), Some(&failure.message)));
            return Err(failure);
        }
        self.journal.append(intent.settled(JournalKind::Applied, (self.clock)(), None)).map_err(|error| {
            // A change without a record could not be undone.
            let _ = self.registry.write(path, name, &intent.before);
            unrecorded(error)
        })
    }

    fn roll_back(&self, done: &[JournalRecord]) {
        for change in done.iter().rev() {
            // A value someone changed in between is theirs.
            if !self.registry.read(Hive::CurrentUser, &change.path, &change.name).is_ok_and(|now| now == change.after)
                || self.registry.write(&change.path, &change.name, &change.before).is_err()
            {
                continue;
            }
            let mut record =
                change.settled(JournalKind::RolledBack, (self.clock)(), Some("Rolled back because another value of this setting failed."));
            std::mem::swap(&mut record.before, &mut record.after);
            let _ = self.journal.append(record);
        }
    }

    /// Undoes Soltex's latest change to a setting, value by value, keeping anything changed since.
    pub fn undo(&self, setting: &'static Setting) -> UndoResult {
        self.undo_many(&[setting]).remove(0)
    }

    /// Undoes several settings, and tells Windows once at the end.
    pub fn undo_many(&self, settings: &[&'static Setting]) -> Vec<UndoResult> {
        let results: Vec<UndoResult> = {
            let _alone = self.alone();
            settings.iter().map(|setting| self.undo_one(setting)).collect()
        };
        if results.iter().any(|r| matches!(r.outcome, UndoOutcome::Restored | UndoOutcome::Failed)) {
            (self.notify)();
        }
        results
    }

    fn undo_one(&self, setting: &'static Setting) -> UndoResult {
        let result = |outcome, message: String| UndoResult { setting, outcome, message };
        let live = self.live_changes(setting.id);
        if live.is_empty() {
            return result(UndoOutcome::NothingToUndo, "Nothing to undo.".into());
        }
        let (mut restored, mut kept, mut failure) = (0, 0, None);
        for change in &live {
            match self.undo_value(setting, change) {
                Ok(true) => restored += 1,
                Ok(false) => kept += 1,
                Err(error) => failure = Some(error.message),
            }
        }
        if let Some(failure) = failure {
            return result(UndoOutcome::Failed, format!("Could not undo: {failure}"));
        }
        if restored == 0 {
            let message = "This was changed since by you or another app, so the newer value was kept.";
            return result(UndoOutcome::ChangedSince, message.into());
        }
        self.blocked().remove(setting.id);
        result(UndoOutcome::Restored, if kept > 0 { "Partly undone; a value changed since was kept." } else { "Undone." }.into())
    }

    /// `Ok(false)` when the value was changed since and stays.
    fn undo_value(&self, setting: &Setting, change: &JournalRecord) -> Result<bool, Failure> {
        let target = target_of(setting, change);
        let now = self.registry.read(Hive::CurrentUser, &change.path, &change.name)?;
        if !holds(target, &now, &change.after) {
            let note = "Changed since; the newer value was kept.";
            let mut record = change.settled(JournalKind::UndoSkipped, (self.clock)(), Some(note));
            record.before = std::mem::replace(&mut record.after, now);
            self.journal.append(record)?;
            return Ok(false);
        }
        // Normally exactly what was there before. When other bits of a flags number changed since, only this setting's bits
        // go back.
        let restore = target
            .filter(|t| t.mask != 0 && now != change.after)
            .and_then(|t| compose(t, &now, RegistryValue::Dword(bits(t, &change.before)? as i32)))
            .unwrap_or_else(|| change.before.clone());
        self.registry.write(&change.path, &change.name, &restore)?;
        if self.registry.read(Hive::CurrentUser, &change.path, &change.name)? != restore {
            return Err(Failure { message: "Windows did not keep the previous value.".into(), blocked: false });
        }
        let mut record = change.settled(JournalKind::Undone, (self.clock)(), None);
        (record.before, record.after) = (now.clone(), restore);
        if let Err(error) = self.journal.append(record) {
            // Still listed as changed by Soltex, so it has to be.
            let _ = self.registry.write(&change.path, &change.name, &now);
            return Err(error.into());
        }
        Ok(true)
    }

    /// Settings Soltex changed that are not undone yet.
    pub fn undoable(&self) -> Vec<&'static Setting> {
        settings().iter().filter(|setting| self.can_undo(setting)).collect()
    }

    pub fn profile(&self) -> ProfileState {
        let states = self.inspect_all(settings().iter().filter(|s| s.in_profile));
        let usable = || states.iter().filter(|s| s.not_applicable.is_none());
        ProfileState {
            total: usable().count(),
            done: usable().filter(|s| s.in_place).count(),
            pending: usable().filter(|s| !s.in_place).map(|s| s.setting).collect(),
            undoable: states.iter().filter(|s| s.can_undo).map(|s| s.setting).collect(),
        }
    }

    /// What Soltex did, newest first.
    pub fn history(&self, limit: usize) -> Vec<HistoryEntry> {
        use JournalKind::{Applied, Failed, Recovered, RolledBack, UndoSkipped, Undone};
        self.journal.read(|records| {
            // A value written and then rolled back was never really changed.
            let rolled_back: HashSet<_> = records.iter().filter(|r| r.kind == RolledBack).map(|r| (r.operation_id, r.key())).collect();
            let shown = records.iter().filter(|r| matches!(r.kind, Applied | Failed | Undone | UndoSkipped | Recovered));
            let mut entries = group_operations(shown.filter(|r| r.kind != Applied || !rolled_back.contains(&(r.operation_id, r.key()))));
            entries.truncate(limit);
            let entry = |(first, at): (&JournalRecord, SystemTime)| HistoryEntry {
                operation: first.operation_id,
                id: first.setting_id.clone(),
                title: crate::catalog::setting(&first.setting_id).map_or_else(|| first.setting_id.clone(), |s| s.title.into()),
                at,
                summary: match first.kind {
                    Failed => format!("Could not change: {}", first.note.as_deref().unwrap_or_default()),
                    Undone => "Undone".into(),
                    UndoSkipped => "Undo kept a newer value".into(),
                    _ => "Changed".into(),
                },
                can_undo: matches!(first.kind, Applied | Recovered)
                    && live(records, &first.setting_id).iter().any(|r| r.operation_id == first.operation_id),
            };
            entries.into_iter().map(entry).collect()
        })
    }

    /// Settings Soltex changed (and didn't undo) that are different now, usually after a Windows update.
    pub fn drifted(&self) -> Vec<&'static Setting> {
        let changed = |setting: &Setting, record: &JournalRecord| {
            self.registry
                .read(Hive::CurrentUser, &record.path, &record.name)
                .is_ok_and(|now| !holds(target_of(setting, record), &now, &record.after))
        };
        settings().iter().filter(|setting| self.live_changes(setting.id).iter().any(|record| changed(setting, record))).collect()
    }

    /// Writes Soltex's last values for a setting again. This can be undone like any change.
    pub fn reapply(&self, setting: &'static Setting) -> ChangeResult {
        let result = {
            let _alone = self.alone();
            let live = self.live_changes(setting.id);
            if live.is_empty() {
                return ChangeResult::new(setting, ChangeOutcome::AlreadyInPlace, "Nothing to put back.");
            }
            // Values Soltex did not change, or whose change was undone, stay as they are.
            let last = |target: &Target| {
                let record = live.iter().rev().find(|r| target.is(&r.path, &r.name))?;
                Some(match bits(target, &record.after) {
                    Some(bits) if target.mask != 0 && record.after.exists() => RegistryValue::Dword(bits as i32),
                    _ => record.after.clone(),
                })
            };
            self.write(setting, setting.targets.iter().map(last).collect(), "Put back.".into())
        };
        (self.notify)();
        result
    }

    fn can_undo(&self, setting: &Setting) -> bool {
        self.journal.read(|records| !live(records, setting.id).is_empty())
    }

    fn live_changes(&self, setting: &str) -> Vec<JournalRecord> {
        self.journal.read(|records| live(records, setting).into_iter().cloned().collect())
    }

    /// Settles intents a crash left open: what is in the registry decides what happened.
    fn reconcile(&self) -> usize {
        let open: Vec<JournalRecord> = self.journal.read(|records| open_intents(records).into_iter().cloned().collect());
        let settle = |intent: &JournalRecord| {
            let now = self.registry.read(Hive::CurrentUser, &intent.path, &intent.name)?;
            let (kind, note) = if now == intent.after {
                (JournalKind::Recovered, "The app stopped during this change; the change had taken effect.")
            } else {
                (JournalKind::Abandoned, "The app stopped before this change took effect.")
            };
            self.journal.append(intent.settled(kind, (self.clock)(), Some(note)))
        };
        // One that can't be read or recorded now is settled on a later start.
        open.iter().filter(|intent| settle(intent).is_ok()).count()
    }

    fn not_applicable(&self, setting: &Setting) -> Option<&'static str> {
        (self.windows_build > 0 && self.windows_build < setting.minimum_build).then_some("Needs a newer version of Windows 11.")
    }

    /// Home editions mostly ignore policies; other editions apply them over the setting.
    fn is_home_edition(&self) -> bool {
        *self.home_edition.get_or_init(|| {
            let edition = self.registry.read(Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "EditionID");
            matches!(edition, Ok(RegistryValue::Text(edition)) if crate::guard::starts_with(&edition, "Core"))
        })
    }

    /// Windows' refusal stops describing the row once the value changes elsewhere, such as in Windows Settings.
    fn still_blocked(&self, setting: &Setting, choice: Option<usize>) -> bool {
        let mut blocked = self.blocked();
        let still = blocked.get(setting.id).is_some_and(|kept| *kept == choice);
        if !still {
            blocked.remove(setting.id);
        }
        still
    }

    fn read(&self, target: &Target) -> io::Result<RegistryValue> {
        self.registry.read(Hive::CurrentUser, target.path, target.name)
    }

    fn current(&self, setting: &Setting) -> io::Result<Vec<RegistryValue>> {
        setting.targets.iter().map(|target| self.read(target)).collect()
    }

    fn alone(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn blocked(&self) -> MutexGuard<'_, HashMap<&'static str, Option<usize>>> {
        self.blocked.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The records of each operation and kind as one entry: its first record and its latest time, newest first.
pub(crate) fn group_operations<'a>(records: impl Iterator<Item = &'a JournalRecord>) -> Vec<(&'a JournalRecord, SystemTime)> {
    let mut entries: Vec<(&JournalRecord, SystemTime)> = Vec::new();
    let mut known = HashMap::new();
    for record in records {
        let index = *known.entry((record.operation_id, record.kind)).or_insert_with(|| {
            entries.push((record, record.at));
            entries.len() - 1
        });
        entries[index].1 = entries[index].1.max(record.at);
    }
    entries.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    entries
}

/// The latest change of each value that is not undone, rolled back or replaced.
fn live<'a>(records: &'a [JournalRecord], setting: &str) -> Vec<&'a JournalRecord> {
    use JournalKind::{Applied, Recovered, RolledBack, UndoSkipped, Undone};
    let mut newest = newest_per_value(records, setting, |kind| matches!(kind, Applied | Recovered | Undone | UndoSkipped | RolledBack));
    newest.retain(|r| matches!(r.kind, Applied | Recovered));
    newest
}

fn target_of<'a>(setting: &'a Setting, record: &JournalRecord) -> Option<&'a Target> {
    setting.targets.iter().find(|t| t.is(&record.path, &record.name))
}

fn choice_of(setting: &Setting, current: &[RegistryValue]) -> Option<usize> {
    setting.choices.iter().position(|choice| gives(setting, current, &choice.values))
}

fn gives(setting: &Setting, current: &[RegistryValue], wanted: &[RegistryValue]) -> bool {
    setting.targets.iter().zip(current).zip(wanted).all(|((target, stored), wanted)| matches(target, stored, wanted))
}

/// Same value, counting "not set" as the value Windows assumes when that is known.
fn equivalent(current: &RegistryValue, wanted: &RegistryValue, implied: Option<&RegistryValue>) -> bool {
    or_implied(current, implied) == or_implied(wanted, implied)
}

/// The stored value gives the target the value `wanted`; for a flag, the same bits.
fn matches(target: &Target, stored: &RegistryValue, wanted: &RegistryValue) -> bool {
    if target.mask == 0 || !wanted.exists() {
        return equivalent(stored, wanted, target.implied.as_ref());
    }
    matches!((bits(target, stored), wanted.number()), (Some(bits), Some(value)) if bits == value & i64::from(target.mask))
}

/// The value still holds what Soltex wrote. Other bits of a flags number may have changed since. A value the setting no
/// longer has must be exactly the same.
fn holds(target: Option<&Target>, now: &RegistryValue, written: &RegistryValue) -> bool {
    let Some(target) = target else { return now == written };
    if target.mask == 0 {
        return equivalent(now, written, target.implied.as_ref());
    }
    match (bits(target, now), bits(target, written)) {
        (Some(now), Some(written)) => now == written,
        _ => now == written,
    }
}

/// The value to store so the target gives `wanted`, in the type it is stored in; `None` when flags aren't a number.
fn compose(target: &Target, before: &RegistryValue, wanted: RegistryValue) -> Option<RegistryValue> {
    if target.mask == 0 || !wanted.exists() {
        return Some(wanted);
    }
    let basis = or_implied(before, target.implied.as_ref());
    let mask = i64::from(target.mask);
    let next = basis.number()? & !mask | wanted.number()? & mask;
    Some(match basis {
        RegistryValue::Dword(_) => RegistryValue::Dword(next as i32),
        RegistryValue::Qword(_) => RegistryValue::Qword(next),
        _ => RegistryValue::Text(next.to_string()),
    })
}

/// The target's bits of a stored value, or of the one Windows assumes; `None` when it isn't a number.
fn bits(target: &Target, stored: &RegistryValue) -> Option<i64> {
    or_implied(stored, target.implied.as_ref()).number().map(|number| number & i64::from(target.mask))
}

fn or_implied<'a>(stored: &'a RegistryValue, implied: Option<&'a RegistryValue>) -> &'a RegistryValue {
    implied.filter(|_| !stored.exists()).unwrap_or(stored)
}

#[cfg(test)]
mod tests;
