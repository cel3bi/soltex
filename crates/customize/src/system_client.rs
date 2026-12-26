//! The app's side of Full De-Windows: reads the state freely, and asks Windows for administrator rights to change it.

use std::fs;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use soltex_win::{files, paths, wide};
use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, GetTokenInformation, PSID, SECURITY_MAX_SID_SIZE, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
    TokenElevationType, TokenElevationTypeLimited, WinBuiltinAdministratorsSid,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{BOOL, PCWSTR, w};

use crate::com::Com;
use crate::journal::ChangeJournal;
use crate::registry::plain;
use crate::system_catalog::system_item;
use crate::system_engine::{SystemEngine, SystemHost, SystemItemStatus, SystemResult, SystemState};
use crate::system_helper::{FILE_LIMIT, JOURNAL_FILE, REQUEST_FILE, RESULT_FILE, Request, Response, SYSTEM_ARGUMENT, state_folder};
use crate::system_host::WindowsSystemHost;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemAct {
    Apply,
    Undo,
}

impl SystemAct {
    fn name(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Undo => "undo",
        }
    }
}

/// What the helper did, or why it did nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemResponse {
    pub results: Vec<SystemResult>,
    pub error: Option<String>,
}

impl SystemResponse {
    fn failed(error: impl Into<String>) -> Self {
        Self { results: Vec::new(), error: Some(error.into()) }
    }

    /// The outcome for people: how many items finished, anything worth knowing, and what was not done.
    pub fn message(&self, act: SystemAct) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        let title = |r: &SystemResult| system_item(&r.item_id).map_or(r.item_id.clone(), |item| item.title.into());
        let mut parts = Vec::new();
        let plain = self.results.iter().filter(|r| r.is_plain()).count();
        if plain > 0 {
            let items = if plain == 1 { "item" } else { "items" };
            parts.push(match act {
                SystemAct::Apply => format!("Done. {plain} {items}. Some changes finish after a restart."),
                SystemAct::Undo => format!("Undone. {plain} {items}."),
            });
        }
        let noted = self.results.iter().filter(|r| r.ok && !r.is_plain());
        parts.extend(noted.map(|r| format!("{}: {}.", title(r), r.message.trim_end_matches('.'))));
        let failed: Vec<_> =
            self.results.iter().filter(|r| !r.ok).map(|r| format!("{}: {}", title(r), r.message.trim_end_matches('.'))).collect();
        if !failed.is_empty() {
            parts.push(format!("Not done: {}.", failed.join("; ")));
        }
        if parts.is_empty() { "Nothing was changed.".into() } else { parts.join(" ") }
    }
}

/// "3 of 32 already in place · needs administrator". What isn't on this PC doesn't count.
pub fn state_summary(states: &[SystemItemStatus]) -> String {
    let relevant = states.iter().filter(|s| s.state != SystemState::NotPresent).count();
    let done = states.iter().filter(|s| s.state == SystemState::Applied).count();
    let count = if done == relevant { format!("All {relevant}") } else { format!("{done} of {relevant}") };
    format!("{count} already in place · needs administrator")
}

/// What asking for administrator rights needs from Windows.
pub(crate) trait Elevation: Send + Sync {
    /// This account can approve the administrator prompt itself.
    fn is_administrator(&self) -> bool;
    /// Starts the helper as administrator, waits for it and returns its exit code. An error is a sentence for people.
    fn run(&self, request: &Path) -> Result<i32, String>;
    /// The folder of the helper's own journal.
    fn state_folder(&self) -> Option<PathBuf>;
    fn host(&self) -> Arc<dyn SystemHost>;
}

pub struct SystemChanges {
    folder: PathBuf,
    explicit_profile: bool,
    ran: Arc<dyn Fn() + Send + Sync>,
    elevation: Arc<dyn Elevation>,
    /// One request at a time: they share their files.
    running: Mutex<()>,
}

impl SystemChanges {
    /// `data` is Soltex's data folder. `explicit_profile` says another folder than the usual one was asked for; the
    /// helper only takes requests from the usual one. `ran` is called, on the thread that asked, after the helper ran.
    pub fn new(data: &Path, explicit_profile: bool, ran: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_elevation(data, explicit_profile, ran, Arc::new(Windows))
    }

    pub(crate) fn with_elevation(
        data: &Path,
        explicit_profile: bool,
        ran: Arc<dyn Fn() + Send + Sync>,
        elevation: Arc<dyn Elevation>,
    ) -> Self {
        Self { folder: data.join("System"), explicit_profile, ran, elevation, running: Mutex::new(()) }
    }

    /// Reads the state of the items and what Soltex changed; needs no administrator rights. The engine keeps the journal
    /// it read, so take a new one after the helper ran. Never apply or undo with it: use [`run`](Self::run).
    pub fn inspector(&self) -> io::Result<SystemEngine> {
        // Before the helper first uses its own folder, the journal of the first versions counts.
        let helpers = self.elevation.state_folder().map(|folder| folder.join(JOURNAL_FILE));
        let journal = helpers.filter(|path| !self.explicit_profile && path.exists()).unwrap_or_else(|| self.folder.join(JOURNAL_FILE));
        Ok(SystemEngine::new(self.elevation.host(), ChangeJournal::open(journal)?))
    }

    /// Why nothing can be changed from here, or `None` when it can.
    pub fn unavailable_reason(&self) -> Option<&'static str> {
        if self.explicit_profile {
            Some("Full De-Windows is not available while running with a separate profile folder.")
        } else if !self.elevation.is_administrator() {
            Some("Full De-Windows needs a Windows administrator account. Sign in as an administrator to use it.")
        } else {
            None
        }
    }

    /// Asks for administrator rights and applies or undoes the items. Slow (it waits for the prompt and the helper): call
    /// from a worker thread.
    pub fn run(&self, act: SystemAct, ids: &[&str]) -> SystemResponse {
        if let Some(reason) = self.unavailable_reason() {
            return SystemResponse::failed(reason);
        }
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let (request, result) = (self.folder.join(REQUEST_FILE), self.folder.join(RESULT_FILE));
        if let Err(error) = save_request(&request, &result, act, ids) {
            return SystemResponse::failed(format!("The request could not be saved: {}", plain(&error)));
        }
        let code = match self.elevation.run(&request) {
            Ok(code) => code,
            Err(reason) => return SystemResponse::failed(reason),
        };
        let response = read_result(&result, code);
        drop(running);
        (self.ran)();
        response
    }
}

fn save_request(request: &Path, result: &Path, act: SystemAct, ids: &[&str]) -> io::Result<()> {
    fs::create_dir_all(request.parent().unwrap_or(request))?;
    match fs::remove_file(result) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let contents = Request { action: act.name().into(), items: Some(ids.iter().map(|&id| id.to_owned()).collect()) };
    files::write_atomic(request, &serde_json::to_vec(&contents)?)
}

fn read_result(path: &Path, exit_code: i32) -> SystemResponse {
    match files::read_limited(path, FILE_LIMIT) {
        Ok(bytes) => match serde_json::from_slice::<Response>(&bytes) {
            Ok(response) => SystemResponse { results: response.results.unwrap_or_default(), error: response.error },
            Err(_) => SystemResponse::failed("The result could not be read."),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => SystemResponse::failed(if exit_code == 1 {
            "The administrator helper refused the request. Nothing was changed."
        } else {
            "The administrator helper ended without a result."
        }),
        Err(error) => SystemResponse::failed(format!("The result could not be read: {}", plain(&error))),
    }
}

struct Windows;

impl Elevation for Windows {
    fn is_administrator(&self) -> bool {
        static ADMINISTRATOR: OnceLock<bool> = OnceLock::new();
        *ADMINISTRATOR.get_or_init(|| is_member_of_administrators() || has_filtered_token())
    }

    fn run(&self, request: &Path) -> Result<i32, String> {
        let program = std::env::current_exe().map_err(|_| "The app's location is unknown.")?;
        run_elevated(&program, &format!("{SYSTEM_ARGUMENT} \"{}\"", request.display()))
    }

    fn state_folder(&self) -> Option<PathBuf> {
        paths::program_data().map(|base| state_folder(&base))
    }

    fn host(&self) -> Arc<dyn SystemHost> {
        Arc::new(WindowsSystemHost::default())
    }
}

/// Elevated, or User Account Control is off.
fn is_member_of_administrators() -> bool {
    let mut sid = [0_u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut member = BOOL::default();
    let sid = PSID(sid.as_mut_ptr().cast());
    unsafe {
        CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(sid), &mut size).is_ok()
            && CheckTokenMembership(None, sid, &mut member).is_ok()
            && member.as_bool()
    }
}

/// An administrator running without administrator rights. A standard account would need someone else's password, and the
/// helper would then run as that other account, outside this user's profile.
fn has_filtered_token() -> bool {
    let (mut token, mut kind, mut returned) = (HANDLE::default(), TOKEN_ELEVATION_TYPE::default(), 0);
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token.0);
        let (into, size) = ((&raw mut kind).cast(), size_of::<TOKEN_ELEVATION_TYPE>() as u32);
        let read = GetTokenInformation(HANDLE(token.as_raw_handle()), TokenElevationType, Some(into), size, &mut returned);
        read.is_ok() && kind == TokenElevationTypeLimited
    }
}

/// Starts `program` as administrator, which shows Windows' prompt, and waits for it to end.
fn run_elevated(program: &Path, arguments: &str) -> Result<i32, String> {
    let (program, arguments) = (wide(program), wide(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    let _com = Com::start(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    let started = unsafe { ShellExecuteExW(&mut info) };
    match started {
        Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => return Err("Cancelled at the administrator prompt.".into()),
        Err(error) => return Err(format!("The administrator helper did not start: {}", error.message())),
        Ok(()) if info.hProcess.is_invalid() => return Err("The administrator helper did not start.".into()),
        Ok(()) => {}
    }
    let mut code = 0;
    unsafe {
        let process = OwnedHandle::from_raw_handle(info.hProcess.0);
        let handle = HANDLE(process.as_raw_handle());
        if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0 || GetExitCodeProcess(handle, &mut code).is_err() {
            return Err("The administrator helper could not be followed, so its result is unknown.".into());
        }
    }
    Ok(code.cast_signed())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::system_engine::tests::FakeHost;
    use crate::system_helper;
    use crate::testing::TempFolder;

    /// Runs the helper in this process, against a PC in memory.
    pub(crate) struct FakeElevation {
        pub folder: TempFolder,
        pub host: Arc<FakeHost>,
        pub standard_account: bool,
        /// What happens instead of running the helper.
        pub instead: Mutex<Option<Result<i32, String>>>,
    }

    impl FakeElevation {
        pub(crate) fn new() -> Self {
            Self { folder: TempFolder::new(), host: Arc::default(), standard_account: false, instead: Mutex::default() }
        }

        pub(crate) fn data(&self) -> PathBuf {
            self.folder.join("data")
        }
    }

    impl Elevation for FakeElevation {
        fn is_administrator(&self) -> bool {
            !self.standard_account
        }

        fn run(&self, request: &Path) -> Result<i32, String> {
            if let Some(answer) = self.instead.lock().unwrap().clone() {
                return answer;
            }
            let state = || {
                fs::create_dir_all(self.folder.join("state"))?;
                Ok(self.folder.join("state"))
            };
            Ok(system_helper::run(request, &self.data(), &state, self.host.clone()))
        }

        fn state_folder(&self) -> Option<PathBuf> {
            Some(self.folder.join("state"))
        }

        fn host(&self) -> Arc<dyn SystemHost> {
            self.host.clone()
        }
    }

    fn changes(elevation: &Arc<FakeElevation>, explicit_profile: bool) -> (SystemChanges, Arc<AtomicU32>) {
        let count = Arc::new(AtomicU32::new(0));
        let ran = count.clone();
        let ran = Arc::new(move || _ = ran.fetch_add(1, Ordering::Relaxed));
        (SystemChanges::with_elevation(&elevation.data(), explicit_profile, ran, elevation.clone()), count)
    }

    const SERVICES: &str = "system.telemetry.services";

    #[test]
    fn a_request_goes_through_the_helper_and_back() {
        let elevation = Arc::new(FakeElevation::new());
        elevation.host.set_service("DiagTrack", 2);
        let (changes, ran) = changes(&elevation, false);
        let state = || changes.inspector().unwrap().inspect(system_item(SERVICES).unwrap());
        assert_eq!(state().state, SystemState::NotApplied);
        let response = changes.run(SystemAct::Apply, &[SERVICES]);
        assert_eq!(response.message(SystemAct::Apply), "Done. 1 item. Some changes finish after a restart.");
        assert_eq!((elevation.host.service("DiagTrack"), ran.load(Ordering::Relaxed)), (Some(4), 1));
        assert!(state().state == SystemState::Applied && state().can_undo, "read from the helper's own journal");
        assert_eq!(changes.run(SystemAct::Undo, &[SERVICES]).message(SystemAct::Undo), "Undone. 1 item.");
        assert_eq!(changes.run(SystemAct::Apply, &["nope"]).message(SystemAct::Apply), "Unknown change: nope");
    }

    #[test]
    fn a_run_that_did_not_happen_says_why() {
        let elevation = Arc::new(FakeElevation::new());
        let (changes, ran) = changes(&elevation, false);
        fs::create_dir_all(elevation.data().join("System")).unwrap();
        // The answer to an earlier request must not be taken for this one's.
        fs::write(elevation.data().join("System").join(RESULT_FILE), r#"{"Results":[],"Error":null}"#).unwrap();
        for (answer, message) in [
            (Err("Cancelled at the administrator prompt.".into()), "Cancelled at the administrator prompt."),
            (Ok(1), "The administrator helper refused the request. Nothing was changed."),
            (Ok(2), "The administrator helper ended without a result."),
        ] {
            *elevation.instead.lock().unwrap() = Some(answer);
            assert_eq!(changes.run(SystemAct::Apply, &[SERVICES]), SystemResponse::failed(message));
        }
        assert_eq!(ran.load(Ordering::Relaxed), 2, "a cancelled prompt changed nothing");
        assert!(elevation.host.is_untouched());
    }

    #[test]
    fn a_separate_profile_or_a_standard_account_can_only_look() {
        let elevation = Arc::new(FakeElevation::new());
        let (separate, _) = changes(&elevation, true);
        let reason = "Full De-Windows is not available while running with a separate profile folder.";
        assert_eq!(separate.run(SystemAct::Apply, &[SERVICES]), SystemResponse::failed(reason));
        assert!(!elevation.data().exists(), "no request is written");
        // It never reads the usual profile's journal either.
        fs::create_dir_all(elevation.folder.join("state").join(JOURNAL_FILE)).unwrap();
        assert!(separate.inspector().is_ok());
        let standard = Arc::new(FakeElevation { standard_account: true, ..FakeElevation::new() });
        assert!(changes(&standard, false).0.unavailable_reason().unwrap().contains("needs a Windows administrator account"));
    }

    #[test]
    fn results_read_as_one_message() {
        let result = |id: &str, ok, message: &str| SystemResult { item_id: id.into(), ok, message: message.into() };
        let message = |results: Vec<_>, act| SystemResponse { results, error: None }.message(act);
        assert_eq!(message(vec![], SystemAct::Apply), "Nothing was changed.");
        let title = |id| system_item(id).unwrap().title;
        let news = "system.apps.news";
        assert_eq!(
            message(vec![result(SERVICES, true, "Undone"), result("x", true, "Undone"), result(news, false, "Broken.")], SystemAct::Undo),
            format!("Undone. 2 items. Not done: {}: Broken.", title(news))
        );
        assert_eq!(
            message(vec![result(SERVICES, true, "Nothing left to undo")], SystemAct::Undo),
            format!("{}: Nothing left to undo.", title(SERVICES))
        );
    }

    #[test]
    fn the_summary_skips_what_is_not_on_this_pc() {
        let item = system_item(SERVICES).unwrap();
        let states = |all: &[SystemState]| all.iter().map(|&state| SystemItemStatus { item, state, can_undo: false }).collect::<Vec<_>>();
        use SystemState::{Applied, NotApplied, NotPresent, Partial};
        assert_eq!(state_summary(&states(&[Applied, Partial, NotApplied, NotPresent])), "1 of 3 already in place · needs administrator");
        assert_eq!(state_summary(&states(&[Applied, Applied, NotPresent])), "All 2 already in place · needs administrator");
    }

    #[test]
    fn this_account_can_be_asked_about() {
        assert_eq!(Windows.is_administrator(), Windows.is_administrator());
        assert!(Windows.state_folder().unwrap().ends_with(r"Soltex\System"));
    }
}
