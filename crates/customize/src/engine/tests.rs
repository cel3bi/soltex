use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::catalog::Choice;
use crate::testing::{MemoryRegistry, TempFolder, find, ticking_clock};

struct Fixture {
    folder: TempFolder,
    registry: Arc<MemoryRegistry>,
    notified: Arc<AtomicU32>,
    build: u32,
}

impl Fixture {
    fn new() -> Self {
        Self { folder: TempFolder::new(), registry: Arc::default(), notified: Arc::default(), build: 26300 }
    }

    fn journal(&self) -> ChangeJournal {
        ChangeJournal::open(self.folder.join("journal-v1.jsonl")).unwrap()
    }

    /// Each engine starts from the file, as after a restart of the app.
    fn engine(&self) -> ChangeEngine {
        let notified = self.notified.clone();
        let notify = Arc::new(move || {
            notified.fetch_add(1, Ordering::Relaxed);
        });
        ChangeEngine::with_clock(self.registry.clone(), self.journal(), self.build, notify, ticking_clock())
    }

    fn get(&self, setting: &Setting) -> RegistryValue {
        self.registry.get(&setting.targets[0])
    }

    fn set(&self, setting: &Setting, value: RegistryValue) {
        self.registry.set(&setting.targets[0], value);
    }
}

fn apply_profile(engine: &ChangeEngine, setting: &'static Setting) -> ChangeResult {
    engine.apply_profile(&[setting]).remove(0)
}

fn kinds(engine: &ChangeEngine) -> Vec<JournalKind> {
    engine.journal().records().iter().map(|r| r.kind).collect()
}

fn ids(settings: &[&Setting]) -> Vec<&'static str> {
    settings.iter().map(|s| s.id).collect()
}

fn text(value: &str) -> RegistryValue {
    RegistryValue::text(value)
}

use RegistryValue::{Absent, Dword};

#[test]
fn applying_twice_writes_once() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let widgets = find("taskbar.widgets");
    let first = apply_profile(&engine, widgets);
    assert_eq!((first.outcome, first.message.as_str()), (ChangeOutcome::Applied, "Changed. Right away."));
    assert_eq!(fixture.get(widgets), Dword(0));
    assert!(engine.inspect(widgets).in_place);
    assert_eq!(kinds(&engine), [JournalKind::Intent, JournalKind::Applied]);
    assert_eq!(apply_profile(&engine, widgets).outcome, ChangeOutcome::AlreadyInPlace);
    assert_eq!(engine.journal().records().len(), 2);
    assert_eq!(fixture.notified.load(Ordering::Relaxed), 1);
}

#[test]
fn handing_a_value_back_removes_it() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let tips = find("start.recommendations");
    fixture.set(tips, Dword(0));
    assert_eq!(engine.apply_choice(tips, 1).outcome, ChangeOutcome::Applied);
    assert_eq!(fixture.get(tips), Absent);
    // A default that has to be written is written.
    let extensions = find("explorer.extensions");
    fixture.set(extensions, Dword(0));
    engine.apply_choice(extensions, 0);
    assert_eq!(fixture.get(extensions), Dword(1));

    let search = find("taskbar.search");
    assert_eq!(engine.inspect(search).choice, Some(0));
    engine.apply_choice(search, 2);
    assert_eq!((fixture.get(search), engine.inspect(search).choice), (Dword(1), Some(2)));
    engine.apply_choice(search, 0);
    assert_eq!((fixture.get(search), engine.inspect(search).choice), (Absent, Some(0)));

    let classic = find("explorer.classicmenu");
    assert_eq!(engine.inspect(classic).choice, Some(0));
    engine.apply_choice(classic, 1);
    assert_eq!((fixture.get(classic), engine.inspect(classic).choice), (text(""), Some(1)));
    engine.apply_choice(classic, 0);
    assert_eq!(fixture.get(classic), Absent);
}

#[test]
fn switches_read_what_windows_assumes() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let task_view = find("taskbar.taskview");
    assert_eq!(engine.inspect(task_view).choice, Some(1));
    assert_eq!(engine.apply_choice(task_view, 0).outcome, ChangeOutcome::Applied);
    assert_eq!((fixture.get(task_view), engine.inspect(task_view).choice), (Dword(0), Some(0)));
    assert_eq!(engine.apply_choice(task_view, 0).outcome, ChangeOutcome::AlreadyInPlace);
    assert_eq!(engine.apply_choice(task_view, 1).outcome, ChangeOutcome::Applied);
    let extensions = find("explorer.extensions");
    assert_eq!(engine.inspect(extensions).choice, Some(0));
    engine.apply_choice(extensions, 1);
    assert_eq!(fixture.get(extensions), Dword(0));
    assert_eq!(engine.apply_choice(extensions, 9).outcome, ChangeOutcome::Refused, "an option that isn't there");
}

#[test]
fn a_write_that_does_not_stick_is_a_failure() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let widgets = find("taskbar.widgets");
    fixture.registry.faults().ignored.insert("TaskbarDa".into());
    let result = apply_profile(&engine, widgets);
    assert_eq!(result.outcome, ChangeOutcome::Failed);
    assert_eq!(result.message, "Windows did not keep the new value (it read back as (not set)).");
    assert!(!result.blocked_by_windows, "it may work another time");
    assert_eq!(kinds(&engine), [JournalKind::Intent, JournalKind::Failed]);
    let state = engine.inspect(widgets);
    assert!(!state.can_undo && !state.blocked_by_windows);
}

#[test]
fn a_refused_write_says_so_until_the_value_changes_elsewhere() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let widgets = find("taskbar.widgets");
    fixture.registry.faults().denied.insert("TaskbarDa".into());
    let result = engine.apply_choice(widgets, 0);
    assert!(result.failed() && result.blocked_by_windows);
    assert_eq!(result.message, BLOCKED_BY_WINDOWS);
    let state = engine.inspect(widgets);
    assert!(!state.can_undo);
    assert_eq!(state.row_note(false).unwrap(), BLOCKED_BY_WINDOWS);
    assert!(engine.inspect(widgets).blocked_by_windows, "it stays until something changes");
    let history = engine.history(200);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].summary, format!("Could not change: {BLOCKED_BY_WINDOWS}"));
    // The user turned it off in Windows Settings.
    fixture.set(widgets, Dword(0));
    assert!(!engine.inspect(widgets).blocked_by_windows);
    fixture.set(widgets, Dword(1));
    assert!(!engine.inspect(widgets).blocked_by_windows, "once gone, the note stays gone");

    // The value written first goes back when the second one is refused.
    fixture.registry.faults().denied.insert("AppCaptureEnabled".into());
    let clips = find("gaming.captures");
    assert!(engine.apply_choice(clips, 0).blocked_by_windows);
    assert_eq!(fixture.get(clips), Absent);

    let seconds = find("taskbar.seconds");
    assert_eq!(engine.apply_choice(seconds, 1).outcome, ChangeOutcome::Applied);
    fixture.registry.faults().denied.insert("ShowSecondsInSystemClock".into());
    let undo = engine.undo(seconds);
    assert_eq!((undo.outcome, undo.message), (UndoOutcome::Failed, format!("Could not undo: {BLOCKED_BY_WINDOWS}")));
}

#[test]
fn several_values_change_together_or_not_at_all() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let tips = find("tips.settings");
    fixture.registry.faults().ignored.insert(tips.targets[2].name.into());
    assert_eq!(apply_profile(&engine, tips).outcome, ChangeOutcome::Failed);
    assert!(tips.targets.iter().all(|t| fixture.registry.get(t) == Absent));
    assert_eq!(kinds(&engine).iter().filter(|k| **k == JournalKind::RolledBack).count(), 2);
    assert!(!engine.inspect(tips).can_undo);
    // The attempt is listed once, as not changed.
    let history = engine.history(200);
    assert_eq!(history.len(), 1);
    assert!(history[0].summary.starts_with("Could not change") && !history[0].can_undo);
}

#[test]
fn undo_restores_values_and_their_absence() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let lock_screen = find("tips.lockscreen");
    fixture.set(lock_screen, Dword(1));
    apply_profile(&engine, lock_screen);
    let undo = engine.undo(lock_screen);
    assert_eq!((undo.outcome, undo.message.as_str()), (UndoOutcome::Restored, "Undone."));
    assert_eq!(fixture.get(lock_screen), Dword(1));
    assert_eq!(fixture.registry.get(&lock_screen.targets[1]), Absent);
    assert_eq!(engine.undo(lock_screen).outcome, UndoOutcome::NothingToUndo);

    let combine = find("taskbar.combine");
    fixture.set(combine, Dword(1));
    engine.apply_choice(combine, 2);
    assert_eq!(engine.undo(combine).outcome, UndoOutcome::Restored);
    assert_eq!(fixture.get(combine), Dword(1));

    let pointer = find("multitasking.pointerprecision");
    assert_eq!(engine.inspect(pointer).choice, Some(1));
    engine.apply_choice(pointer, 0);
    assert!(pointer.targets.iter().all(|t| fixture.registry.get(t) == text("0")));
    engine.undo(pointer);
    assert!(pointer.targets.iter().all(|t| fixture.registry.get(t) == Absent));
}

#[test]
fn undo_keeps_a_newer_change() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let search = find("taskbar.search");
    fixture.set(search, Dword(2));
    apply_profile(&engine, search);
    fixture.set(search, Dword(3));
    assert_eq!(engine.undo(search).outcome, UndoOutcome::ChangedSince);
    assert_eq!(fixture.get(search), Dword(3));
    assert!(!engine.inspect(search).can_undo);
    let skipped = engine.journal().records().pop().unwrap();
    assert_eq!((skipped.kind, skipped.before, skipped.after), (JournalKind::UndoSkipped, Dword(1), Dword(3)));

    let tips = find("tips.lockscreen");
    apply_profile(&engine, tips);
    fixture.set(tips, Dword(5));
    let undo = engine.undo(tips);
    assert_eq!((undo.outcome, undo.message.as_str()), (UndoOutcome::Restored, "Partly undone; a value changed since was kept."));
}

#[test]
fn undo_many_tells_windows_once() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let chosen = [find("privacy.inking"), find("privacy.language"), find("taskbar.widgets")];
    assert!(engine.apply_profile(&chosen).iter().all(|r| r.outcome == ChangeOutcome::Applied));
    engine.apply_choice(find("taskbar.seconds"), 1);
    assert_eq!(fixture.notified.load(Ordering::Relaxed), 2);
    let profile = engine.profile();
    assert_eq!(profile.done, 3);
    assert_eq!(profile.summary(), format!("3 of {} already in place", profile.total));
    assert_eq!(profile.pending.len(), profile.total - 3);
    let mut undoable = ids(&profile.undoable);
    undoable.sort_unstable();
    assert_eq!(undoable, ["privacy.inking", "privacy.language", "taskbar.widgets"], "other changes are not the profile's");
    assert_eq!(engine.undoable().len(), 4);
    assert!(engine.undo_many(&profile.undoable).iter().all(|r| r.outcome == UndoOutcome::Restored));
    assert_eq!(fixture.notified.load(Ordering::Relaxed), 3);
    let whole = engine.profile().pending;
    engine.apply_profile(&whole);
    assert_eq!(engine.profile().summary(), format!("All {} already in place", whole.len()));
}

#[test]
fn an_interrupted_change_is_settled_from_what_is_there() {
    let fixture = Fixture::new();
    let (widgets, task_view) = (find("taskbar.widgets"), find("taskbar.taskview"));
    let journal = fixture.journal();
    for setting in [widgets, task_view] {
        let target = &setting.targets[0];
        let intent = JournalRecord {
            kind: JournalKind::Intent,
            operation_id: OperationId::new().unwrap(),
            setting_id: setting.id.into(),
            path: target.path.into(),
            name: target.name.into(),
            before: Absent,
            after: Dword(0),
            at: SystemTime::now(),
            note: None,
        };
        journal.append(intent).unwrap();
    }
    fixture.set(widgets, Dword(0));
    fixture.registry.faults().unreadable.insert("ShowTaskViewButton".into());
    assert_eq!(fixture.engine().recovered_on_start(), 1, "one that can't be read waits");
    fixture.registry.faults().unreadable.clear();
    let engine = fixture.engine();
    assert_eq!(engine.recovered_on_start(), 1);
    assert!(engine.inspect(widgets).can_undo && !engine.inspect(task_view).can_undo);
    assert_eq!(engine.undo(widgets).outcome, UndoOutcome::Restored);
    assert_eq!(fixture.get(widgets), Absent);
    assert_eq!(fixture.engine().recovered_on_start(), 0);
}

#[test]
fn history_survives_a_torn_line() {
    let fixture = Fixture::new();
    apply_profile(&fixture.engine(), find("privacy.inking"));
    let path = fixture.folder.join("journal-v1.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"Kind\":\"App");
    fs::write(&path, bytes).unwrap();
    let engine = fixture.engine();
    assert_eq!(engine.journal().skipped_lines(), 1);
    apply_profile(&engine, find("privacy.language"));
    let engine = fixture.engine();
    assert!(engine.inspect(find("privacy.inking")).can_undo && engine.inspect(find("privacy.language")).can_undo);
}

#[test]
fn nothing_changes_that_can_not_be_recorded() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    // A folder where the journal file should be.
    fs::create_dir_all(engine.journal().path()).unwrap();
    let result = engine.apply_choice(find("taskbar.taskview"), 0);
    assert_eq!(result.outcome, ChangeOutcome::Failed);
    assert!(result.message.starts_with("The change history could not be saved, so this was not changed: "), "{}", result.message);
    assert_eq!(fixture.registry.writes.load(Ordering::Relaxed), 0);
}

#[test]
fn unreadable_values_are_reported_not_changed() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let widgets = find("taskbar.widgets");
    apply_profile(&engine, widgets);
    fixture.registry.faults().unreadable.insert("TaskbarDa".into());
    let state = engine.inspect(widgets);
    assert_eq!((state.choice, state.in_place), (None, false));
    assert!(state.row_note(false).unwrap().starts_with("Could not read this setting: "));
    assert_eq!(engine.apply_choice(widgets, 1).outcome, ChangeOutcome::Failed);
    assert_eq!(engine.undo(widgets).outcome, UndoOutcome::Failed);
    assert!(engine.drifted().is_empty());
}

#[test]
fn policies_and_old_builds_are_reported() {
    let highlights = find("search.highlights");
    let hint = &highlights.policies[0];
    let edition = |name: &str, build| {
        let fixture = Fixture { build, ..Fixture::new() };
        fixture.registry.set_at(hint.hive, hint.path, hint.name, Dword(0));
        fixture.registry.set_at(Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "EditionID", text(name));
        fixture
    };
    let home = edition("Core", 19045);
    let engine = home.engine();
    let state = engine.inspect(highlights);
    assert_eq!(state.notes, ["A policy for this is also set; Windows Home may ignore it."]);
    assert_eq!(state.not_applicable, Some("Needs a newer version of Windows 11."));
    assert!(!state.enabled(false));
    assert_eq!(apply_profile(&engine, highlights).outcome, ChangeOutcome::NotApplicable);
    assert_eq!(home.registry.writes.load(Ordering::Relaxed), 0);
    assert!(!engine.profile().pending.iter().any(|s| s.id == highlights.id), "settings this Windows lacks don't count");

    let state = edition("Professional", 26300).engine().inspect(highlights);
    assert_eq!(state.notes, ["A policy on this PC controls this, so a change here may not take effect."]);
}

#[test]
fn row_notes_come_in_a_fixed_order() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let apps = find("appearance.apps");
    assert_eq!(engine.inspect(apps).row_note(false), None);
    fixture.set(apps, Dword(7));
    let state = engine.inspect(apps);
    assert_eq!(state.row_note(false).unwrap(), "Set to a value not listed here.");
    assert_eq!(state.row_note(true).unwrap(), "Set by automatic dark mode.");
    assert!(state.enabled(false) && !state.enabled(true));
    let layout = find("start.layout");
    fixture.set(layout, Dword(7));
    assert_eq!(
        engine.inspect(layout).row_note(false).unwrap(),
        "Only the classic Start menu uses this; the redesigned Start menu ignores it. Set to a value not listed here."
    );
}

#[test]
fn history_is_newest_first() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let (inking, widgets) = (find("privacy.inking"), find("taskbar.widgets"));
    apply_profile(&engine, inking);
    apply_profile(&engine, widgets);
    engine.undo(inking);
    let history = engine.history(200);
    let listed: Vec<_> = history.iter().map(|h| (h.id.as_str(), h.summary.as_str(), h.can_undo)).collect();
    assert_eq!(listed, [(inking.id, "Undone", false), (widgets.id, "Changed", true), (inking.id, "Changed", false)]);
    assert_eq!(history[1].title, widgets.title);
    assert_eq!(engine.history(1).len(), 1);
}

#[test]
fn a_setting_changed_back_is_found_and_put_back() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let (widgets, search) = (find("taskbar.widgets"), find("taskbar.search"));
    engine.apply_choice(widgets, 0);
    engine.apply_choice(search, 1);
    assert!(engine.drifted().is_empty());
    fixture.set(widgets, Dword(1));
    assert_eq!(ids(&engine.drifted()), [widgets.id]);
    let back = engine.reapply(widgets);
    assert_eq!((back.outcome, back.message.as_str()), (ChangeOutcome::Applied, "Put back."));
    assert_eq!(engine.inspect(widgets).choice, Some(0));
    assert!(engine.drifted().is_empty());
    // One the user undid is theirs, whatever happens to it later.
    engine.undo(search);
    fixture.set(search, Dword(1));
    assert!(engine.drifted().is_empty());
    assert_eq!(engine.reapply(search).outcome, ChangeOutcome::AlreadyInPlace);
}

#[test]
fn drift_and_undo_count_a_missing_value_as_what_windows_assumes() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let task_view = find("taskbar.taskview");
    fixture.set(task_view, Dword(0));
    engine.apply_choice(task_view, 1);
    assert_eq!(fixture.get(task_view), Dword(1));
    fixture.set(task_view, Absent);
    assert!(engine.drifted().is_empty(), "Windows reads the missing value as 1");
    assert_eq!(engine.undo(task_view).outcome, UndoOutcome::Restored);
    assert_eq!(fixture.get(task_view), Dword(0));

    // The other way round: handed back to Windows, then written as 1 by the Settings app.
    let ads = find("privacy.advertisingid");
    engine.apply_choice(ads, 0);
    engine.apply_choice(ads, 1);
    assert_eq!(fixture.get(ads), Absent);
    fixture.set(ads, Dword(1));
    assert!(engine.drifted().is_empty());
    fixture.set(ads, Dword(0));
    assert_eq!(ids(&engine.drifted()), [ads.id]);
    fixture.set(ads, Dword(1));
    assert_eq!(engine.undo(ads).outcome, UndoOutcome::Restored);
    assert_eq!(fixture.get(ads), Dword(0));
}

#[test]
fn accessibility_shortcuts_change_only_their_bit() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let sticky = find("input.stickykeys");
    let choose = |choice, expected: &str| {
        assert_eq!(engine.apply_choice(sticky, choice).outcome, ChangeOutcome::Applied);
        assert_eq!(fixture.get(sticky), text(expected));
    };
    // Nothing stored: Windows assumes 510, with the shortcut on.
    assert_eq!(engine.inspect(sticky).choice, Some(1));
    choose(0, "506");
    assert_eq!(engine.undo(sticky).outcome, UndoOutcome::Restored);
    assert_eq!(fixture.get(sticky), Absent);

    // Sticky Keys itself is on (bit 0) and stays on.
    fixture.set(sticky, text("511"));
    choose(0, "507");
    assert_eq!(engine.inspect(sticky).choice, Some(0));
    choose(1, "511");
    engine.undo(sticky);
    assert_eq!(fixture.get(sticky), text("507"));
    assert_eq!(engine.undo(sticky).outcome, UndoOutcome::NothingToUndo);

    // Another bit changing since is not drift, and undo keeps it.
    fixture.set(sticky, text("506"));
    choose(1, "510");
    fixture.set(sticky, text("511"));
    assert!(engine.drifted().is_empty());
    assert_eq!(engine.undo(sticky).outcome, UndoOutcome::Restored);
    assert_eq!(fixture.get(sticky), text("507"));

    // The bit itself changing back is drift, and undo keeps the newer value.
    choose(1, "511");
    fixture.set(sticky, text("507"));
    assert_eq!(ids(&engine.drifted()), [sticky.id]);
    engine.reapply(sticky);
    assert_eq!(fixture.get(sticky), text("511"));
    fixture.set(sticky, text("507"));
    assert_eq!(engine.undo(sticky).outcome, UndoOutcome::ChangedSince);
    assert_eq!(fixture.get(sticky), text("507"));

    // A number stays a number; text that isn't one is left alone.
    fixture.set(sticky, Dword(510));
    engine.apply_choice(sticky, 0);
    assert_eq!(fixture.get(sticky), Dword(506));
    fixture.set(sticky, text("not a number"));
    let records = engine.journal().records().len();
    let refused = engine.apply_choice(sticky, 1);
    assert_eq!((refused.outcome, refused.message.as_str()), (ChangeOutcome::Refused, UNCHANGEABLE));
    assert_eq!(engine.journal().records().len(), records);

    for (id, stored, expected) in
        [("input.filterkeys", Absent, "122"), ("input.togglekeys", Absent, "58"), ("input.togglekeys", text("63"), "59")]
    {
        fixture.set(find(id), stored);
        engine.apply_choice(find(id), 0);
        assert_eq!(fixture.get(find(id)), text(expected), "{id}");
    }
}

#[test]
fn values_keep_their_type_through_a_restart() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let (task_view, badges) = (find("taskbar.taskview"), find("taskbar.badges"));
    let (number, bytes) = (RegistryValue::Qword(1), RegistryValue::Binary(vec![1, 0, 0, 0]));
    fixture.set(task_view, number.clone());
    fixture.set(badges, bytes.clone());
    assert_eq!(engine.inspect(task_view).choice, None, "a 64-bit 1 is not the option's value");
    engine.apply_choice(task_view, 0);
    engine.apply_choice(badges, 0);
    let engine = fixture.engine();
    engine.undo(task_view);
    engine.undo(badges);
    assert_eq!((fixture.get(task_view), fixture.get(badges)), (number, bytes));

    let unknown = RegistryValue::Unsupported("AAAA".into());
    fixture.set(badges, unknown.clone());
    assert_eq!(engine.apply_choice(badges, 1).outcome, ChangeOutcome::Refused);
    assert_eq!(fixture.get(badges), unknown);
}

#[test]
fn protected_values_are_refused_even_from_a_catalogue() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let mut forged = find("taskbar.widgets").clone();
    forged.targets[0].path = r"Software\Policies\Microsoft\Windows Defender";
    let forged: &'static Setting = Box::leak(Box::new(forged));
    assert_eq!(engine.apply_choice(forged, 0).outcome, ChangeOutcome::Refused);
    assert!(engine.journal().records().is_empty());
}

#[test]
fn the_catalogue_is_well_formed_and_safe() {
    let all = settings();
    assert_eq!(all.iter().map(|s| s.id).collect::<HashSet<_>>().len(), all.len());
    assert!(all.len() >= 80 && all.iter().filter(|s| s.in_profile).count() >= 20);
    for setting in all {
        let id = setting.id;
        assert!(!setting.targets.is_empty() && !setting.title.is_empty() && setting.choices.len() >= 2, "{id}");
        assert!(setting.choices.iter().all(|c| !c.label.is_empty() && c.values.len() == setting.targets.len()), "{id}");
        let labels: Vec<&str> = setting.choices.iter().map(|c| c.label).collect();
        assert_eq!(setting.is_switch, labels == ["Off", "On"], "{id}");
        let distinct: HashSet<&Vec<RegistryValue>> = setting.choices.iter().map(|c| &c.values).collect();
        assert_eq!(distinct.len(), setting.choices.len(), "{id}: two options with the same values");
        for target in &setting.targets {
            assert!(!target.is_protected(), "{id}");
            assert!(!crate::guard::starts_with(target.path, r"Software\Policies"), "{id} writes a policy");
        }
        if setting.in_profile {
            let picks = |c: &Choice| c.values.iter().eq(setting.targets.iter().map(|t| &t.profile));
            assert!(setting.choices.iter().any(picks), "{id}: the profile's value is not an option");
        }
    }
}

#[test]
fn a_fresh_pc_shows_an_option_for_every_setting() {
    let engine = Fixture::new().engine();
    for state in engine.inspect_all(settings()) {
        assert!(state.choice.is_some(), "{}: what Windows assumes is not an option", state.setting.id);
    }
    let choice = |id| engine.inspect(find(id)).choice;
    assert_eq!((choice("desktop.recyclebin"), choice("desktop.thispc")), (Some(1), Some(0)));
    assert_eq!((choice("explorer.onedrive"), choice("appearance.windows"), choice("appearance.apps")), (Some(0), Some(1), Some(0)));
}

#[test]
fn feature_switches_are_named_after_the_feature() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    for setting in settings().iter().filter(|s| s.swapped_in_profile_format_2()) {
        assert!(setting.in_profile && setting.choices[0].values.iter().eq(setting.targets.iter().map(|t| &t.profile)), "{}", setting.id);
        assert!(!["No ", "Don't ", "Hide ", "Turn off "].iter().any(|start| setting.title.starts_with(start)), "{}", setting.id);
        let state = engine.inspect(setting);
        assert!(state.choice == Some(1) && !state.in_place, "{}: an unset value means the feature is on", setting.id);
        assert!(setting.profile_title().ends_with(" off"), "{}", setting.profile_title());
    }
    let ads = find("privacy.advertisingid");
    fixture.set(ads, Dword(1));
    assert_eq!(engine.inspect(ads).choice, Some(1));
}

#[test]
fn the_profile_says_what_it_does() {
    let title = |id| find(id).profile_title();
    assert_eq!(title("taskbar.widgets"), "Taskbar: Widgets off");
    assert_eq!(title("explorer.extensions"), "File Explorer: File name extensions on");
    assert_eq!(title("taskbar.search"), "Taskbar: Search: Icon only");
    let words: Vec<&str> = find("start.recommendations").search_words().collect();
    assert_eq!(words, ["Start and search", "Off", "On", "Start", "stops", "recommending", "tips."]);
}

#[test]
fn the_real_registry_is_only_read() {
    let mut unreadable = Vec::new();
    for target in settings().iter().flat_map(|s| &s.targets) {
        if WindowsRegistry.read(Hive::CurrentUser, target.path, target.name).is_err() {
            unreadable.push(target.name);
        }
    }
    assert!(unreadable.is_empty(), "{unreadable:?}");
}
