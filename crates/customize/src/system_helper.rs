//! The elevated side of Full De-Windows: `Soltex.exe --system <request>`.
//!
//! It runs only catalogue items named by id. Its journal is in `%ProgramData%\Soltex\System`, which only administrators
//! can change. In the user's own folder it only reads the request and writes the result, both as plain files at exactly
//! that place, so a program without administrator rights can't redirect it with links.

use std::any::Any;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use soltex_win::paths;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::journal::ChangeJournal;
use crate::protected;
use crate::registry::plain;
use crate::system_catalog::{SystemItem, system_item};
use crate::system_engine::{SystemEngine, SystemHost, SystemResult};
use crate::system_host::WindowsSystemHost;

/// The argument that makes the app run as the administrator helper.
pub const SYSTEM_ARGUMENT: &str = "--system";

pub(crate) const REQUEST_FILE: &str = "system-request.json";
pub(crate) const RESULT_FILE: &str = "system-result.json";
pub(crate) const JOURNAL_FILE: &str = "system-journal-v1.jsonl";

pub(crate) const FILE_LIMIT: u64 = 1024 * 1024;
const JOURNAL_LIMIT: u64 = 64 * 1024 * 1024;

/// Catalogue ids only, never actions.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct Request {
    pub action: String,
    #[serde(default)]
    pub items: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct Response {
    #[serde(default)]
    pub results: Option<Vec<SystemResult>>,
    #[serde(default)]
    pub error: Option<String>,
}

/// These command-line arguments (without the program) ask for the administrator helper.
pub fn is_system_request<S: AsRef<str>>(arguments: &[S]) -> bool {
    matches!(arguments, [first, _] if first.as_ref() == SYSTEM_ARGUMENT)
}

/// Runs a request and returns the exit code: 0 when it ran, 1 when it was refused or stopped, 2 when the result could not
/// be written. Shows no window. Call it before anything else the app does, and exit with the code.
pub fn run_system_request<S: AsRef<str>>(arguments: &[S]) -> i32 {
    let (true, Some(data), Some(base)) = (is_system_request(arguments), paths::soltex_data(), paths::program_data()) else { return 1 };
    let folder = state_folder(&base);
    let state = || protected::administrator_folder(&base, &folder);
    run(Path::new(arguments[1].as_ref()), &data, &state, Arc::new(WindowsSystemHost::default()))
}

/// `%ProgramData%\Soltex\System`
pub(crate) fn state_folder(program_data: &Path) -> PathBuf {
    program_data.join(r"Soltex\System")
}

/// `state` makes and checks the folder of the helper's own journal.
pub(crate) fn run(request: &Path, data: &Path, state: &dyn Fn() -> io::Result<PathBuf>, host: Arc<dyn SystemHost>) -> i32 {
    let Ok(folder) = trusted_folder(request, data) else { return 1 };
    // Anything unexpected still leaves a result, so the app shows the reason instead of "no result".
    let outcome = catch_unwind(AssertUnwindSafe(|| handle(&folder, data, state, host)))
        .unwrap_or_else(|panic| Err(format!("The administrator helper stopped: {}", reason(&*panic))));
    let (response, code) = match outcome {
        Ok(results) => (Response { results: Some(results), error: None }, 0),
        Err(error) => (Response { results: Some(Vec::new()), error: Some(error) }, 1),
    };
    let written = serde_json::to_vec(&response).map_err(io::Error::from);
    match written.and_then(|bytes| protected::write_new(data, &folder.join(RESULT_FILE), &bytes)) {
        Ok(()) => code,
        Err(_) => 2,
    }
}

fn handle(
    folder: &Path,
    data: &Path,
    state: &dyn Fn() -> io::Result<PathBuf>,
    host: Arc<dyn SystemHost>,
) -> Result<Vec<SystemResult>, String> {
    let text = |error: io::Error| plain(&error);
    let bytes = protected::read(data, &folder.join(REQUEST_FILE), FILE_LIMIT).map_err(text)?;
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| "The request could not be read.")?;
    let ids = request.items.unwrap_or_default();
    let items: Vec<&'static SystemItem> =
        ids.iter().map(|id| system_item(id).ok_or_else(|| format!("Unknown change: {id}"))).collect::<Result<_, _>>()?;
    let apply = match request.action.as_str() {
        "apply" => true,
        "undo" => false,
        _ => return Err("Unknown action.".into()),
    };
    let journal = ChangeJournal::open(state().map_err(text)?.join(JOURNAL_FILE)).map_err(text)?;
    // The first versions kept the journal next to the request. It is carried over once, so their changes stay undoable.
    let earlier = folder.join(JOURNAL_FILE);
    if !journal.path().exists() && earlier.exists() {
        let lines = protected::read(data, &earlier, JOURNAL_LIMIT).map_err(text)?;
        journal.import(&lines).map_err(text)?;
    }
    let engine = SystemEngine::new(host, journal);
    engine.reconcile();
    Ok(if apply { engine.apply(&items) } else { engine.undo(&items) })
}

/// The request must have its fixed name and sit in a real folder inside Soltex's own data folder.
fn trusted_folder(request: &Path, data: &Path) -> io::Result<PathBuf> {
    let refused = |message| io::Error::new(io::ErrorKind::PermissionDenied, message);
    let (full, root) = (std::path::absolute(request)?, std::path::absolute(data)?);
    if !full.file_name().is_some_and(|name| name.eq_ignore_ascii_case(REQUEST_FILE)) {
        return Err(refused("Unexpected request file."));
    }
    let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_ascii_lowercase());
    let folder = full.parent().unwrap_or(&full);
    if lower(folder) == lower(&root) || !lower(folder).starts_with(lower(&root)) {
        return Err(refused("The request is outside this app's data folder."));
    }
    let depth = root.components().count();
    for level in folder.ancestors().take_while(|level| level.components().count() > depth) {
        if level.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(refused("The request folder is redirected."));
        }
    }
    Ok(folder.to_path_buf())
}

fn reason(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<&str>().copied();
    text.or_else(|| panic.downcast_ref::<String>().map(String::as_str)).unwrap_or("something unexpected happened")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::system_engine::tests::FakeHost;
    use crate::testing::TempFolder;

    struct Fixture {
        folder: TempFolder,
        host: Arc<FakeHost>,
    }

    impl Fixture {
        fn new() -> Self {
            let folder = TempFolder::new();
            fs::create_dir_all(folder.join(r"data\System")).unwrap();
            Self { folder, host: Arc::default() }
        }

        fn request(&self) -> PathBuf {
            self.folder.join(r"data\System").join(REQUEST_FILE)
        }

        fn run(&self, request: &str) -> (i32, String) {
            fs::write(self.request(), request).unwrap();
            let state = || {
                fs::create_dir_all(self.folder.join("state"))?;
                Ok(self.folder.join("state"))
            };
            let code = run(&self.request(), &self.folder.join("data"), &state, self.host.clone());
            (code, fs::read_to_string(self.folder.join(r"data\System").join(RESULT_FILE)).unwrap_or_default())
        }
    }

    #[test]
    fn takes_only_its_own_arguments() {
        assert!(is_system_request(&["--system", r"C:\x"]));
        for other in [vec![], vec!["--system"], vec!["--system", "a", "b"], vec!["--SYSTEM", "a"], vec!["a", "--system"]] {
            assert!(!is_system_request(&other));
            assert_eq!(run_system_request(&other), 1);
        }
    }

    #[test]
    fn a_request_outside_the_data_folder_is_refused() {
        let fixture = Fixture::new();
        let data = fixture.folder.join("data");
        assert_eq!(trusted_folder(&fixture.request(), &data).unwrap(), data.join("System"));
        for path in [
            fixture.folder.join(REQUEST_FILE),
            data.join(REQUEST_FILE),
            data.join(r"System\other.json"),
            data.join(r"System\..\..").join(REQUEST_FILE),
            fixture.folder.join(r"data-other\System").join(REQUEST_FILE),
        ] {
            assert!(trusted_folder(&path, &data).is_err(), "{}", path.display());
        }
        let nowhere = || panic!("no folder may be made for a refused request");
        assert_eq!(run(&fixture.folder.join(REQUEST_FILE), &data, &nowhere, fixture.host.clone()), 1);
        assert_eq!(fs::read_dir(fixture.folder.join("")).unwrap().count(), 1, "no result is written there either");
    }

    #[test]
    fn anything_but_a_known_request_changes_nothing() {
        let fixture = Fixture::new();
        for (request, reason) in [
            (r#"{"Action":"apply","Items":["system.not.real"]}"#, "Unknown change: system.not.real"),
            (r#"{"Action":"apply","Items":["system.telemetry.services","x"]}"#, "Unknown change: x"),
            (r#"{"Action":"format","Items":["system.telemetry.services"]}"#, "Unknown action."),
            ("null", "The request could not be read."),
            ("", "The request could not be read."),
        ] {
            assert_eq!(fixture.run(request), (1, format!(r#"{{"Results":[],"Error":"{reason}"}}"#)));
        }
        assert!(!fixture.folder.join("state").exists(), "nothing is journalled");
        assert!(fixture.host.is_untouched());
    }

    #[test]
    fn a_request_runs_and_its_journal_stays_with_the_administrator() {
        let fixture = Fixture::new();
        fixture.host.set_service("DiagTrack", 2);
        let done = r#"{"Results":[{"ItemId":"system.telemetry.services","Ok":true,"Message":"Done"}],"Error":null}"#;
        assert_eq!(fixture.run(r#"{"Action":"apply","Items":["system.telemetry.services"],"Later":1}"#), (0, done.into()));
        assert_eq!(fixture.host.service("DiagTrack"), Some(4));
        assert!(fixture.folder.join("state").join(JOURNAL_FILE).exists());
        assert!(!fixture.folder.join(r"data\System").join(JOURNAL_FILE).exists());
        assert_eq!(fixture.run(r#"{"Action":"undo","Items":["system.telemetry.services"]}"#).0, 0);
        assert_eq!(fixture.host.service("DiagTrack"), Some(2));
        assert_eq!(fixture.run(r#"{"Action":"undo"}"#), (0, r#"{"Results":[],"Error":null}"#.into()));
    }

    #[test]
    fn the_first_versions_journal_is_carried_over_once() {
        let fixture = Fixture::new();
        fixture.host.set_service("DiagTrack", 4);
        let earlier = fixture.folder.join(r"data\System").join(JOURNAL_FILE);
        let line = concat!(
            r#"{"Kind":"Applied","OperationId":"6f9619ff-8b86-d011-b42d-00cf4fc964ff","SettingId":"system.telemetry.services","#,
            r#""Path":"service:DiagTrack","Name":"Start","Before":{"Exists":true,"Kind":"DWord","Text":"2"},"#,
            r#""After":{"Exists":true,"Kind":"DWord","Text":"4"},"At":"2026-11-13T12:00:00+00:00","Note":null}"#
        );
        fs::write(&earlier, line).unwrap();
        assert_eq!(fixture.run(r#"{"Action":"undo","Items":["system.telemetry.services"]}"#).0, 0);
        assert_eq!(fixture.host.service("DiagTrack"), Some(2));
        assert_eq!(fs::read_to_string(&earlier).unwrap(), line, "the old file stays as it was");
        let journal = ChangeJournal::open(fixture.folder.join("state").join(JOURNAL_FILE)).unwrap();
        assert_eq!(journal.records().len(), 2);
    }

    #[test]
    fn a_crash_inside_still_leaves_a_reason() {
        let fixture = Fixture::new();
        fixture.host.panic_on_service("DiagTrack");
        let (code, result) = fixture.run(r#"{"Action":"apply","Items":["system.telemetry.services"]}"#);
        assert_eq!((code, result.as_str()), (1, r#"{"Results":[],"Error":"The administrator helper stopped: broken service"}"#));
    }
}
