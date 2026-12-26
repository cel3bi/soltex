//! Everything about protection that the app shows or can ask for, in one place.

use std::io;
use std::path::{Path, PathBuf, absolute};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::assess::{AllowList, Antivirus, FileCheck, Scanner, Verdict, assess};
use crate::audit::{Audit, Record};
use crate::defender::{Defender, Request, ThisDefender};
use crate::events::DefenderEvent;
use crate::imports::ImportWatch;
use crate::outcome::{Cancel, Error, Notice, Report, Severity, is_in_use, sentence};
use crate::paths::{file_name, own_folder};
use crate::protection::{ProtectionMonitor, ProtectionSnapshot};
use crate::quarantine::{ItemId, Quarantine, QuarantineEntry};
use crate::remote_help::{PeerId, RustDesk, Starter, Windows};
use crate::store::{Key, Store};

/// Watches this PC's protection and the imports folder from its start until it is dropped.
///
/// Everything marked slow belongs on a worker thread, so keep it in an [`Arc`]. What those calls give back, in success
/// and in failure, is a full sentence to show as it is.
pub struct Security {
    // Dropped in this order: the watchers first.
    _imports: Option<ImportWatch>,
    protection: ProtectionMonitor,
    parts: Arc<Parts>,
}

/// What the imports folder's thread needs as well.
struct Parts {
    /// Or why there are none.
    files: Result<Files, Error>,
    defender: Arc<dyn Defender>,
    scanner: Box<dyn Scanner>,
    starter: Box<dyn Starter>,
    report: Report,
    /// The activity log couldn't be written, and the person knows.
    unrecorded: AtomicBool,
}

struct Files {
    imports: PathBuf,
    audit: Audit,
    quarantine: Quarantine,
    allowed: Store<AllowList>,
}

impl Files {
    /// `data` is the app's data folder. One that isn't the usual keeps its imports inside, apart from everybody else's.
    fn open(data: &Path, separate: bool) -> io::Result<Self> {
        let root = own_folder(&data.join("Security"))?;
        let state = own_folder(&root.join("state"))?;
        let quarantine = own_folder(&root.join("quarantine"))?;
        let imports = own_folder(&if separate { root.join("imports") } else { data.join("Imports") })?;
        let key = Key::new(&state);
        Ok(Self {
            imports,
            audit: Audit::new(root.join("events.jsonl"), key.clone()),
            quarantine: Quarantine::new(&quarantine, &state, key.clone()),
            allowed: Store::new(&state, "allow-list", key),
        })
    }
}

impl Security {
    /// `data` is the app's data folder; `separate` when it isn't the usual one (a test or second profile).
    ///
    /// Always starts. When the folder can't be used, `report` says why, and whatever needs it says so again. `changed` is
    /// called on another thread after every check of the protection, `report` after something happened in the background.
    pub fn start(data: &Path, separate: bool, changed: Arc<dyn Fn() + Send + Sync>, report: Report) -> Self {
        Self::with(data, separate, Arc::new(ThisDefender), Box::new(Antivirus), Box::new(Windows), changed, report)
    }

    fn with(
        data: &Path,
        separate: bool,
        defender: Arc<dyn Defender>,
        scanner: Box<dyn Scanner>,
        starter: Box<dyn Starter>,
        changed: Arc<dyn Fn() + Send + Sync>,
        report: Report,
    ) -> Self {
        let files = Files::open(data, separate).map_err(|error| {
            let problem = format!("Quarantine, protected imports and the activity log can't be used. {}", sentence(&error));
            report(Notice { severity: Severity::Caution, area: "Protected imports", text: problem.clone() });
            Error::Problem(problem)
        });
        let unrecorded = AtomicBool::new(files.is_err());
        let parts = Arc::new(Parts { files, defender: defender.clone(), scanner, starter, report, unrecorded });
        let imports = parts.files.as_ref().ok().and_then(|files| {
            let parts = parts.clone();
            ImportWatch::start(files.imports.clone(), Box::new(move |path, cancel| parts.imported(path, cancel)))
        });
        Self { _imports: imports, protection: ProtectionMonitor::start(defender, changed), parts }
    }

    pub fn protection(&self) -> ProtectionSnapshot {
        self.protection.snapshot()
    }

    /// Checks the protection again; [`ProtectionSnapshot::checking`] is true until that is done.
    pub fn refresh_protection(&self) {
        self.protection.refresh();
    }

    /// For when the page is shown: checks again if the last check is more than fifteen minutes old.
    pub fn refresh_protection_if_stale(&self) {
        self.protection.refresh_if_stale();
    }

    /// Slow, up to an hour. Stopping only ends the waiting.
    pub fn quick_scan(&self, cancel: &Cancel) -> Result<String, Error> {
        let done = "Quick scan finished. Any threats found are handled by Microsoft Defender and listed in Windows Security.";
        self.ask_defender(&Request::QuickScan, "Quick scan", cancel).map(|()| done.into())
    }

    /// Slow, up to four hours. Stopping only ends the waiting.
    pub fn scan_folder(&self, folder: &Path, cancel: &Cancel) -> Result<String, Error> {
        let folder = absolute(folder).map_err(did_not_work)?;
        if !folder.is_dir() {
            return Err(did_not_work(io::Error::from_raw_os_error(3)));
        }
        let done = format!("Scan of {} finished. Any threats found are handled by Microsoft Defender.", folder.display());
        self.ask_defender(&Request::Scan(folder), "Custom scan", cancel).map(|()| done)
    }

    /// Slow, up to twenty minutes. Stopping only ends the waiting.
    pub fn update_definitions(&self, cancel: &Cancel) -> Result<String, Error> {
        self.ask_defender(&Request::Update, "Security intelligence update", cancel).map(|()| "Security intelligence is up to date.".into())
    }

    /// Slow. The first half of checking a file: if it [should be blocked](FileCheck::should_block), offer
    /// [`quarantine`](Self::quarantine); if not, or if that is turned down, go on with [`finish_check`](Self::finish_check).
    pub fn check_file(&self, path: &Path, cancel: &Cancel) -> Result<FileCheck, Error> {
        let files = self.parts.files()?;
        let check = assess(path, self.parts.scanner.as_ref(), &files.allowed, cancel).map_err(did_not_work)?;
        self.parts.record_check("file.assessment", &check);
        Ok(check)
    }

    /// Slow. Has Microsoft Defender scan the file as well.
    pub fn finish_check(&self, check: &FileCheck, cancel: &Cancel) -> Result<String, Error> {
        let mut text = format!("{}: {}.", check.name(), check.verdict.text());
        if !check.path.exists() {
            return Ok(text);
        }
        let scanned = self.parts.defender.run(&Request::Scan(check.path.clone()), cancel);
        if scanned == Err(Error::Stopped) {
            return Err(Error::Stopped);
        }
        if !check.path.exists() {
            return Ok(format!("{}: Microsoft Defender removed this file. Windows Security says why.", check.name()));
        }
        // Defender doesn't scan while another antivirus is in charge, and that one was asked already.
        let other = self.protection().health().is_some_and(crate::Health::other_antivirus);
        if let Err(problem) = scanned
            && !other
        {
            text += &format!(" Microsoft Defender could not scan it as well. {problem}");
        }
        Ok(text)
    }

    /// Slow. Moves a checked file to quarantine.
    pub fn quarantine(&self, check: &FileCheck, cancel: &Cancel) -> Result<String, Error> {
        let entry = self.parts.files()?.quarantine.add(&check.path, &check.detail, cancel).map_err(did_not_work)?;
        self.parts.record(&Record {
            kind: "quarantine.add",
            severity: Severity::Critical,
            message: "A file was moved into quarantine.",
            path: Some(&entry.original_path),
            detail: &entry.detection,
        });
        Ok(format!("{} was moved to quarantine.", entry.name()))
    }

    /// The files in quarantine, the newest first. Slow.
    pub fn quarantined(&self) -> Result<Vec<QuarantineEntry>, Error> {
        let list = self.parts.files()?.quarantine.list();
        list.map_err(|error| Error::Problem(format!("The quarantine list could not be read: {}", sentence(&error))))
    }

    /// Puts a file back where it was, or next to a new file that has its name by now. Slow.
    pub fn restore(&self, id: &ItemId) -> Result<String, Error> {
        let (entry, path) = self.parts.files()?.quarantine.restore(id).map_err(did_not_work)?;
        self.parts.record(&Record {
            kind: "quarantine.restore",
            severity: Severity::Caution,
            message: "A quarantine item was restored by the user.",
            path: Some(&path),
            detail: "",
        });
        Ok(format!("{} was restored to {}.", entry.name(), path.display()))
    }

    /// Deletes a file in quarantine for good; ask first. Slow.
    pub fn delete(&self, id: &ItemId) -> Result<String, Error> {
        let entry = self.parts.files()?.quarantine.delete(id).map_err(did_not_work)?;
        self.parts.record(&Record {
            kind: "quarantine.delete",
            severity: Severity::Caution,
            message: "A quarantine item was permanently deleted by the user.",
            path: None,
            detail: "",
        });
        Ok(format!("{} was deleted.", entry.name()))
    }

    /// What Microsoft Defender did in the last seven days, newest first, at most 24 lines. No file paths. Slow.
    pub fn recent_events(&self) -> Result<Vec<DefenderEvent>, Error> {
        self.parts.defender.events()
    }

    /// The folder whose new files are checked, made again if somebody removed it.
    pub fn imports_folder(&self) -> Result<PathBuf, Error> {
        own_folder(&self.parts.files()?.imports).map_err(did_not_work)
    }

    /// Opens RustDesk so that somebody can help here. Ask first. Slow: the program is checked once more.
    pub fn share_screen(&self, copy: &RustDesk) -> Result<String, Error> {
        self.start_rustdesk(copy, None, "sharing")
    }

    /// Opens RustDesk to help somebody else. Ask first. Slow: the program is checked once more.
    pub fn connect(&self, copy: &RustDesk, peer: &PeerId) -> Result<String, Error> {
        self.start_rustdesk(copy, Some(peer), "connection")
    }

    fn start_rustdesk(&self, copy: &RustDesk, peer: Option<&PeerId>, what: &str) -> Result<String, Error> {
        let result = copy.start(peer, self.parts.starter.as_ref());
        // The other person's ID is nobody's business, so it isn't recorded.
        let (severity, outcome, detail) = match &result {
            Ok(()) => {
                (Severity::Information, "started", "RustDesk was started. It handles the connection and asks for consent itself.".into())
            }
            Err(error) => (Severity::Caution, "failed", error.to_string()),
        };
        let message = format!("External RustDesk {what} launch {outcome}.");
        self.parts.record(&Record { kind: "remote_assist.launch", severity, message: &message, path: None, detail: &detail });
        result.map(|()| "RustDesk opened. Follow its prompts to finish.".into())
    }

    fn ask_defender(&self, request: &Request, name: &str, cancel: &Cancel) -> Result<(), Error> {
        let result = self.parts.defender.run(request, cancel);
        self.protection.refresh();
        let (severity, detail) = match &result {
            Ok(()) => (Severity::Information, "Windows Defender completed the requested operation.".into()),
            Err(Error::Stopped) => return result,
            Err(error) => (Severity::Caution, error.to_string()),
        };
        self.parts.record(&Record { kind: "defender.command", severity, message: name, path: None, detail: &detail });
        result.map_err(|error| Error::Problem(format!("Microsoft Defender reported a problem: {error}")))
    }
}

impl Parts {
    fn files(&self) -> Result<&Files, Error> {
        self.files.as_ref().map_err(Clone::clone)
    }

    fn record(&self, record: &Record) {
        let Ok(files) = &self.files else { return };
        match files.audit.add(record) {
            Ok(()) => self.unrecorded.store(false, Ordering::Relaxed),
            // Said once, not after every file.
            Err(error) => {
                if !self.unrecorded.swap(true, Ordering::Relaxed) {
                    let text = format!("An activity record could not be saved: {}", sentence(&error));
                    (self.report)(Notice { severity: Severity::Caution, area: "Activity log", text });
                }
            }
        }
    }

    fn record_check(&self, kind: &str, check: &FileCheck) {
        let severity = check.verdict.severity();
        self.record(&Record { kind, severity, message: check.verdict.key(), path: Some(&check.path), detail: &check.detail });
    }

    /// Checks a file that turned up in the imports folder. `false` to try again later.
    fn imported(&self, path: &Path, cancel: &Cancel) -> bool {
        let Ok(files) = &self.files else { return true };
        let check = match assess(path, self.scanner.as_ref(), &files.allowed, cancel) {
            Ok(check) => check,
            Err(error) if is_in_use(&error) => return false,
            // Stopping, or taken away again.
            Err(error) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::NotFound) => return true,
            Err(error) => FileCheck { path: path.to_owned(), verdict: Verdict::Error, detail: sentence(&error) },
        };
        self.record_check("import.assessment", &check);
        let severity = if check.should_block() { Severity::Critical } else { Severity::Information };
        let text = format!("{}: {}", file_name(path), check.verdict.text());
        (self.report)(Notice { severity, area: "Protected imports", text });
        true
    }
}

fn did_not_work(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::Interrupted {
        Error::Stopped
    } else {
        Error::Problem(format!("That did not work: {}", sentence(&error)))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::*;
    use crate::assess::tests::Fake as FakeScanner;
    use crate::audit::tests::kinds;
    use crate::defender::tests::{health, healthy};
    use crate::remote_help::tests::{Fake as FakeStarter, signed};
    use crate::security_center::WindowsHealth;
    use crate::testing::Folder;

    /// Notes what it is asked, and answers with the same every time.
    struct FakeDefender {
        asked: Mutex<Vec<Request>>,
        answer: Result<(), Error>,
        other_antivirus: bool,
        removes: bool,
    }

    impl Defender for FakeDefender {
        fn health(&self, _: &Cancel) -> crate::Health {
            health(WindowsHealth::Good, (!self.other_antivirus).then(healthy))
        }
        fn run(&self, request: &Request, _: &Cancel) -> Result<(), Error> {
            self.asked.lock().unwrap().push(request.clone());
            if let (true, Request::Scan(path)) = (self.removes, request) {
                fs::remove_file(path).unwrap();
            }
            self.answer.clone()
        }
        fn events(&self) -> Result<Vec<DefenderEvent>, Error> {
            Ok(Vec::new())
        }
        fn listen(&self, _: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn std::any::Any>> {
            None
        }
    }

    struct Stage {
        security: Security,
        defender: Arc<FakeDefender>,
        notices: Receiver<Notice>,
        checks: Receiver<()>,
        folder: Folder,
    }

    fn stage_with(answer: Result<(), Error>, change: impl FnOnce(&mut FakeDefender)) -> Stage {
        let folder = Folder::new();
        let mut defender = FakeDefender { asked: Mutex::default(), answer, other_antivirus: false, removes: false };
        change(&mut defender);
        let defender = Arc::new(defender);
        let ((notice, notices), (check, checks)) = (channel(), channel());
        let (notice, check) = (Mutex::new(notice), Mutex::new(check));
        let changed = Arc::new(move || {
            let _ = check.lock().unwrap().send(());
        });
        let report: Report = Arc::new(move |n| {
            let _ = notice.lock().unwrap().send(n);
        });
        let data = folder.0.join("data");
        let security =
            Security::with(&data, true, defender.clone(), Box::new(FakeScanner), Box::new(FakeStarter::default()), changed, report);
        let stage = Stage { security, defender, notices, checks, folder };
        stage.checks.recv_timeout(LONG).unwrap();
        stage
    }

    fn stage(answer: Result<(), Error>) -> Stage {
        stage_with(answer, |_| {})
    }

    const LONG: Duration = Duration::from_secs(20);

    impl Stage {
        fn log(&self) -> Vec<(String, u8, String)> {
            kinds(&self.folder.0.join("data/Security/events.jsonl"))
        }
        fn logged(&self, kind: &str, severity: u8, message: &str) {
            assert_eq!(self.log().last().unwrap(), &(kind.to_owned(), severity, message.to_owned()));
        }
        fn asked(&self) -> Vec<Request> {
            self.defender.asked.lock().unwrap().clone()
        }
    }

    #[test]
    fn a_bad_file_goes_to_quarantine_and_back() {
        let stage = stage(Ok(()));
        let (security, cancel) = (&stage.security, Cancel::new());
        let file = stage.folder.write("a.exe", b"a bad one");
        let check = security.check_file(&file, &cancel).unwrap();
        assert!(check.should_block());
        stage.logged("file.assessment", 2, "Malware");
        assert_eq!(security.quarantine(&check, &cancel).unwrap(), "a.exe was moved to quarantine.");
        stage.logged("quarantine.add", 2, "A file was moved into quarantine.");
        assert!(!file.exists() && stage.asked().is_empty());

        let entry = security.quarantined().unwrap().remove(0);
        assert_eq!(security.restore(&entry.id).unwrap(), format!("a.exe was restored to {}.", file.display()));
        stage.logged("quarantine.restore", 1, "A quarantine item was restored by the user.");
        assert!(file.exists() && security.quarantined().unwrap().is_empty());

        security.quarantine(&check, &cancel).unwrap();
        let entry = security.quarantined().unwrap().remove(0);
        assert_eq!(security.delete(&entry.id).unwrap(), "a.exe was deleted.");
        stage.logged("quarantine.delete", 1, "A quarantine item was permanently deleted by the user.");
        assert_eq!(security.delete(&entry.id).unwrap_err().to_string(), "That did not work: That file is no longer on the list.");
        assert!(!file.exists());
    }

    #[test]
    fn a_harmless_file_is_scanned_by_defender_too() {
        let harmless = Stage::check;
        let done = harmless(&stage(Ok(())));
        assert_eq!(done.0.unwrap(), "a.txt: no threat found.");
        assert_eq!(done.1.len(), 1);

        let failed = || Err(Error::problem("Windows took too long to answer."));
        assert_eq!(
            harmless(&stage(failed())).0.unwrap(),
            "a.txt: no threat found. Microsoft Defender could not scan it as well. Windows took too long to answer."
        );
        assert_eq!(harmless(&stage_with(failed(), |d| d.other_antivirus = true)).0.unwrap(), "a.txt: no threat found.");
        assert_eq!(harmless(&stage(Err(Error::Stopped))).0, Err(Error::Stopped));
        assert_eq!(
            harmless(&stage_with(Ok(()), |d| d.removes = true)).0.unwrap(),
            "a.txt: Microsoft Defender removed this file. Windows Security says why."
        );
    }

    impl Stage {
        fn check(&self) -> (Result<String, Error>, Vec<Request>) {
            let file = self.folder.write("a.txt", b"good");
            let check = self.security.check_file(&file, &Cancel::new()).unwrap();
            self.logged("file.assessment", 0, "Clean");
            (self.security.finish_check(&check, &Cancel::new()), self.asked())
        }
    }

    #[test]
    fn scans_are_recorded_and_checked_afterwards() {
        let stage = stage(Ok(()));
        let cancel = Cancel::new();
        assert!(stage.security.quick_scan(&cancel).unwrap().starts_with("Quick scan finished."));
        stage.logged("defender.command", 0, "Quick scan");
        stage.checks.recv_timeout(LONG).unwrap();
        assert_eq!(stage.security.update_definitions(&cancel).unwrap(), "Security intelligence is up to date.");
        stage.logged("defender.command", 0, "Security intelligence update");
        let done = stage.security.scan_folder(&stage.folder.0, &cancel).unwrap();
        assert_eq!(done, format!("Scan of {} finished. Any threats found are handled by Microsoft Defender.", stage.folder.0.display()));
        assert_eq!(stage.asked(), [Request::QuickScan, Request::Update, Request::Scan(stage.folder.0.clone())]);
        assert!(stage.security.scan_folder(&stage.folder.0.join("none"), &cancel).is_err());
        assert_eq!(stage.asked().len(), 3);
    }

    #[test]
    fn a_failed_scan_says_why_and_a_stopped_one_is_no_failure() {
        let failed = stage(Err(Error::problem("Windows denied access.")));
        let error = failed.security.quick_scan(&Cancel::new()).unwrap_err();
        assert_eq!(error.to_string(), "Microsoft Defender reported a problem: Windows denied access.");
        failed.logged("defender.command", 1, "Quick scan");
        let stopped = stage(Err(Error::Stopped));
        assert_eq!(stopped.security.quick_scan(&Cancel::new()), Err(Error::Stopped));
        assert!(stopped.log().is_empty());
    }

    #[test]
    fn imports_are_checked_by_themselves() {
        let stage = stage(Ok(()));
        let imports = stage.security.imports_folder().unwrap();
        assert_eq!(imports, stage.folder.0.join("data").join("Security").join("imports"));
        for (name, content, severity, text, logged) in [
            ("bad.zip", b"a bad one".as_slice(), Severity::Critical, "bad.zip: Microsoft Defender identified a threat", "Malware"),
            ("good.exe", b"good", Severity::Information, "good.exe: worth a second look before you open it", "ReviewRecommended"),
            ("empty.json", b"", Severity::Information, "empty.json: no threat found", "Clean"),
        ] {
            fs::write(imports.join(name), content).unwrap();
            let notice = stage.notices.recv_timeout(LONG).unwrap();
            assert_eq!(notice, Notice { severity, area: "Protected imports", text: text.into() });
            assert!(stage.log().iter().any(|(kind, _, message)| kind == "import.assessment" && message == logged));
        }
        // It is only looked at; the person decides.
        assert!(imports.join("bad.zip").exists());
    }

    #[test]
    fn the_usual_profile_keeps_its_folders() {
        let folder = Folder::new();
        let files = Files::open(&folder.0, false).unwrap();
        assert_eq!(files.imports, folder.0.join("Imports"));
        for name in ["Security", "Security/state", "Security/quarantine", "Imports"] {
            assert!(folder.0.join(name).is_dir(), "{name}");
        }
        // Nothing is written before there is something to write.
        assert_eq!(fs::read_dir(folder.0.join("Security/state")).unwrap().count(), 0);
    }

    #[test]
    fn a_data_folder_that_cannot_be_used_does_not_stop_the_app() {
        let folder = Folder::new();
        let data = folder.write("data", b"a file, not a folder");
        let (send, notices) = channel();
        let send = Mutex::new(send);
        let report: Report = Arc::new(move |notice| send.lock().unwrap().send(notice).unwrap());
        let defender = FakeDefender { asked: Mutex::default(), answer: Ok(()), other_antivirus: false, removes: false };
        let security = Security::with(
            &data,
            true,
            Arc::new(defender),
            Box::new(FakeScanner),
            Box::new(FakeStarter::default()),
            Arc::new(|| {}),
            report,
        );
        let notice = notices.recv_timeout(LONG).unwrap();
        assert!(notice.text.starts_with("Quarantine, protected imports and the activity log can't be used."), "{}", notice.text);
        assert!(security.quarantined().is_err() && security.imports_folder().is_err());
        // Scans need no folder.
        assert!(security.quick_scan(&Cancel::new()).is_ok());
        drop(security);
        assert!(notices.recv().is_err());
    }

    #[test]
    fn a_log_that_cannot_be_written_is_mentioned_once() {
        let stage = stage(Ok(()));
        fs::create_dir(stage.folder.0.join("data/Security/events.jsonl")).unwrap();
        for _ in 0..3 {
            stage.security.quick_scan(&Cancel::new()).unwrap();
        }
        let notice = stage.notices.recv_timeout(LONG).unwrap();
        assert_eq!((notice.severity, notice.area), (Severity::Caution, "Activity log"));
        assert!(notice.text.starts_with("An activity record could not be saved: "));
        assert!(stage.notices.try_recv().is_err());
    }

    #[test]
    fn remote_help_is_recorded_without_the_id() {
        let stage = stage(Ok(()));
        let copy = RustDesk::choose(&signed(&stage.folder)).unwrap();
        let peer = PeerId::new("123456789").unwrap();
        assert_eq!(stage.security.share_screen(&copy).unwrap(), "RustDesk opened. Follow its prompts to finish.");
        stage.logged("remote_assist.launch", 0, "External RustDesk sharing launch started.");
        stage.security.connect(&copy, &peer).unwrap();
        stage.logged("remote_assist.launch", 0, "External RustDesk connection launch started.");
        fs::remove_file(copy.path()).unwrap();
        assert!(stage.security.connect(&copy, &peer).is_err());
        stage.logged("remote_assist.launch", 1, "External RustDesk connection launch failed.");
        let log = fs::read_to_string(stage.folder.0.join("data/Security/events.jsonl")).unwrap();
        assert!(!log.contains("123456789"));
    }
}
