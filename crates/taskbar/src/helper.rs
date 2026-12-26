//! Loads the taskbar helper (SoltexTaskbar.dll) into Explorer and tells it what to draw.
//!
//! Settings go through `HKCU\<key>` and the named event `<event>-<build>.<pid>`, where `build` identifies the helper's
//! exact bytes. A loaded helper stays in Explorer until Explorer restarts, so each build has its own event: before a new
//! build loads, older ones still there are set back to Windows' look with no rules ([`Helper::retire_others`]).
//!
//! The helper also follows the app that wrote the settings: when that process ends, even by a crash, it shows the
//! resting look on every taskbar.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use soltex_win::registry::{self, Hive, Value};
use soltex_win::{files, wide};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, FILETIME, FreeLibrary, GetLastError, HINSTANCE, HMODULE, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile};
use windows::Win32::System::SystemInformation::{IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentProcess, GetProcessTimes, IsWow64Process2, OpenEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    SetEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{HHOOK, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_GETMESSAGE, WM_NULL};
use windows::core::{Owned, PCWSTR, s};

use crate::catalog::StyleRule;
use crate::states::Drawn;

pub const EXPLORER_KEY: &str = r"Software\Soltex\Taskbar";
pub const EXPLORER_EVENT: &str = r"Local\SoltexTaskbar2";
/// The first helper used one event name for every build.
const FIRST_HELPER_EVENT: &str = r"Local\SoltexTaskbar";

type HookProcedure = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

/// Waits that long and says whether to go on; `false` means the app is quitting.
pub type Pause<'a> = &'a dyn Fn(Duration) -> bool;

/// Why a step with the helper did not finish.
#[derive(Debug, PartialEq, Eq)]
pub enum Failed {
    /// The app is quitting.
    Stopped,
    /// A plain sentence for the page.
    Problem(String),
}

impl From<io::Error> for Failed {
    fn from(error: io::Error) -> Self {
        Self::Problem(format!("The taskbar could not be changed: {error}"))
    }
}

/// The helper's own report, written after every pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HelperStatus {
    /// Background rectangles found, and how many of them show what was asked.
    pub targets: u32,
    pub applied: u32,
    pub look: u32,
    pub result: i32,
    /// Elements matched by style rules, and how many of them were changed.
    pub styled: u32,
    pub style_applied: u32,
    pub style_result: i32,
    /// The request number of the settings this pass applied.
    pub request: Option<u32>,
    /// Background rectangles that showed their own taskbar's look.
    pub mapped: Option<u32>,
    /// Taskbar windows that showed their own look.
    pub windows: Option<u32>,
    /// It showed the resting look because the app that wrote the settings has ended.
    pub resting: bool,
}

impl HelperStatus {
    fn parse(text: &str) -> Option<Self> {
        if text.trim().is_empty() {
            return None;
        }
        let field =
            |name: &str| text.split(' ').find_map(|part| part.split_once('=').filter(|(key, _)| *key == name).map(|(_, value)| value));
        let number = |name: &str| field(name).and_then(|value| value.parse().ok());
        let code = |name: &str| field(name).and_then(|value| u32::from_str_radix(value.strip_prefix("0x")?, 16).ok()).unwrap_or(0) as i32;
        Some(Self {
            targets: number("targets").unwrap_or(0),
            applied: number("applied").unwrap_or(0),
            look: number("look").unwrap_or(0),
            result: code("hr"),
            styled: number("styled").unwrap_or(0),
            style_applied: number("styleApplied").unwrap_or(0),
            style_result: code("styleHr"),
            request: number("request"),
            mapped: number("mapped"),
            windows: number("windows"),
            resting: number("resting") == Some(1),
        })
    }

    /// Whether the helper told the taskbars apart, for a report on looks for `taskbars` windows. `None` when the report
    /// does not say. Explorer also draws a taskbar background outside the taskbars (the hidden icons), so not every
    /// rectangle has to belong to one.
    pub fn tells_apart(&self, taskbars: usize) -> Option<bool> {
        self.windows.filter(|_| self.targets > 0).map(|windows| windows as usize >= taskbars)
    }
}

/// What the helper's report says about the last change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Confirmed {
    /// A problem with the background, or with the helper itself.
    pub look: Option<String>,
    /// A problem with the taskbar details.
    pub details: Option<String>,
    /// There was no report in time. It may still come: Explorer can be held up.
    pub late: bool,
}

/// One helper DLL and the settings it reads.
pub struct Helper {
    key: String,
    event: String,
    staging: PathBuf,
    log: Option<PathBuf>,
    dll: Option<PathBuf>,
    build: String,
    request: u32,
    owner: u32,
    owner_start: u64,
    /// The look every taskbar falls back to once this app has ended (the Desktop look). Written with every change.
    pub resting: Drawn,
    /// Extra `|name=value` options passed to the helper when it loads.
    pub options: String,
}

impl Helper {
    /// `dll` is the helper shipped with the app, `None` when this copy has none; `staging` is where it is copied to
    /// before Explorer loads it. Slow: reads the DLL.
    pub fn new(key: &str, event: &str, staging: &Path, log: Option<&Path>, dll: Option<&Path>) -> Self {
        let owner = std::process::id();
        // A DLL that cannot be read keeps an empty build and is reported when it has to load.
        let build = dll.and_then(|path| fs::read(path).ok()).map(|bytes| build_of(&bytes)).unwrap_or_default();
        Self {
            key: key.to_owned(),
            event: event.to_owned(),
            staging: staging.to_owned(),
            log: log.map(Path::to_owned),
            dll: dll.map(Path::to_owned),
            build,
            request: 0,
            owner,
            owner_start: start_time(owner),
            resting: Drawn::WINDOWS,
            options: String::new(),
        }
    }

    /// The helper for Explorer, with its files in `<data root>\Taskbar`.
    pub fn for_explorer(data_root: &Path, dll: Option<&Path>) -> Self {
        let folder = data_root.join("Taskbar");
        Self::new(EXPLORER_KEY, EXPLORER_EVENT, &folder, Some(&folder.join("helper.log")), dll)
    }

    /// Follow another process instead of this one.
    #[must_use]
    pub fn owned_by(mut self, process: u32) -> Self {
        self.owner = process;
        self.owner_start = start_time(process);
        self
    }

    fn event_base(&self) -> String {
        format!("{}-{}", self.event, self.build)
    }

    fn event_name(&self, process: u32) -> String {
        format!("{}.{process}", self.event_base())
    }

    /// Whether this build is at work in the process.
    pub fn is_loaded(&self, process: u32) -> bool {
        !self.build.is_empty() && open_event(&self.event_name(process)).is_some()
    }

    /// Tells this build to read its settings again.
    pub fn signal(&self, process: u32) {
        set_event(&self.event_name(process));
    }

    /// The events of other builds at work in the process.
    fn others(&self, process: u32) -> Vec<String> {
        let staged = fs::read_dir(&self.staging)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| staged_build(&entry.file_name().to_string_lossy()));
        std::iter::once(format!("{FIRST_HELPER_EVENT}.{process}"))
            .chain(staged.filter(|build| *build != self.build).map(|build| format!("{}-{build}.{process}", self.event)))
            .filter(|name| open_event(name).is_some())
            .collect()
    }

    /// Whether another build is at work in the process.
    pub fn others_loaded(&self, process: u32) -> bool {
        !self.others(process).is_empty()
    }

    /// Sets any other build still loaded back to Windows' look with no rules and waits for its report, so it never
    /// fights the build about to load. Leaves the settings at Windows' look. Slow.
    pub fn retire_others(&mut self, process: u32, pause: Pause) -> Result<(), Failed> {
        for name in self.others(process) {
            self.write(Drawn::WINDOWS, &[], &[])?;
            set_event(&name);
            self.wait_for_report(true, pause)?;
        }
        Ok(())
    }

    /// Saves what the helper should draw, the look of each taskbar window that has its own, the style rules, the process
    /// it follows and the look to rest at without it, and clears its last report.
    pub fn write(&mut self, global: Drawn, rules: &[StyleRule], per_taskbar: &[(isize, Drawn)]) -> io::Result<()> {
        let set = |name: &str, value: Value| registry::write(Hive::CurrentUser, &self.key, name, &value);
        let list = |name: &str, values: Vec<String>| {
            if values.is_empty() { registry::delete(Hive::CurrentUser, &self.key, name) } else { set(name, Value::Multi(values)) }
        };
        list("Taskbars", per_taskbar.iter().filter(|(window, _)| *window != 0).map(|(window, look)| encode(*window, *look)).collect())?;
        set("Owner", Value::Dword(self.owner))?;
        // Tells the helper whether the process number still belongs to this app (0: not checked).
        set("OwnerStart", Value::Qword(self.owner_start))?;
        set("RestLook", Value::Dword(self.resting.kind as u32))?;
        set("RestColor", Value::Dword(self.resting.color))?;
        set("RestLine", Value::Dword(self.resting.line.into()))?;
        set("Look", Value::Dword(global.kind as u32))?;
        set("Color", Value::Dword(global.color))?;
        set("Line", Value::Dword(global.line.into()))?;
        list("Styles", rules.iter().filter_map(StyleRule::encode).collect())?;
        // A new number per change; the helper echoes it in the report that covers this change.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() % i32::MAX as u128;
        let request = (self.request % i32::MAX as u32 + 1).max(now as u32);
        set("Request", Value::Dword(request))?;
        registry::delete(Hive::CurrentUser, &self.key, "Status")?;
        self.request = request;
        Ok(())
    }

    pub fn status(&self) -> Option<HelperStatus> {
        registry::read_text(Hive::CurrentUser, &self.key, "Status").as_deref().and_then(HelperStatus::parse)
    }

    /// Loads the helper into `process` and waits until it is at work. Slow.
    ///
    /// A message hook on the taskbar's thread brings the DLL in for a moment; on that thread the DLL asks the process's
    /// own XAML to attach it, then the hook is removed. The DLL keeps itself loaded.
    pub fn load(&self, process: u32, thread: u32, pause: Pause) -> Result<(), Failed> {
        if self.is_loaded(process) {
            return Ok(());
        }
        let Some(dll) = &self.dll else { return Err(Failed::Problem("The taskbar helper is missing from this copy of the app.".into())) };
        let staged = self.stage(dll)?;
        let options = [self.log.as_ref().map(|log| format!("|log={}", log.display())).unwrap_or_default(), self.options.clone()].concat();
        let _settings = Startup::new(process, &format!("key={}|event={}{options}", self.key, self.event_base()))?;
        let module = Module::load(&staged)?;
        let hook = unsafe { GetProcAddress(module.0, s!("SoltexTaskbarHook")) }
            .ok_or_else(|| Failed::Problem("The taskbar helper in this copy of the app is damaged.".into()))?;
        // SAFETY: the export has the signature of a hook procedure.
        let hook = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, HookProcedure>(hook) };

        let mut problem = "The taskbar helper did not start.".to_owned();
        // Right after Explorer starts its XAML is not ready yet; the DLL reports that and the next attempt retries.
        for _ in 0..20 {
            registry::delete(Hive::CurrentUser, &self.key, "Status")?;
            // SAFETY: the module outlives the hook.
            let installed = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(hook), Some(HINSTANCE(module.0.0)), thread) };
            let installed = match installed {
                Ok(hook) => Hook(hook),
                Err(error) => {
                    return Err(Failed::Problem(format!(
                        "Windows did not let the taskbar helper start (error {}).",
                        error.code().0 & 0xFFFF
                    )));
                }
            };
            unsafe {
                let _ = PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0));
            }
            for _ in 0..20 {
                if self.is_loaded(process) {
                    return Ok(());
                }
                if let Some(status) = self.status().filter(|status| status.result < 0) {
                    problem = format!("Windows did not let the taskbar helper start (0x{:08X}).", status.result);
                    break;
                }
                go_on(pause, 100)?;
            }
            drop(installed);
            go_on(pause, 500)?;
        }
        Err(Failed::Problem(problem))
    }

    /// Waits for the report on the last change. `shows_something` says whether any taskbar should look different from
    /// Windows' own. Slow: up to 6 s, because a change of style rules first puts every old style back, and the helper
    /// gives each taskbar thread up to 5 s for that.
    pub fn confirm(&self, shows_something: bool, pause: Pause) -> Result<Confirmed, Failed> {
        let Some(status) = self.wait_for_report(false, pause)? else {
            return Ok(Confirmed { look: Some("The taskbar helper did not answer.".into()), details: None, late: true });
        };
        let look = if status.result < 0 {
            Some(format!("The taskbar could not be changed (0x{:08X}).", status.result))
        } else {
            (status.targets == 0 && shows_something).then(|| "This version of the Windows taskbar was not recognised.".into())
        };
        let details = (status.style_result < 0)
            .then(|| format!("Some taskbar options could not be applied on this version of Windows (0x{:08X}).", status.style_result));
        Ok(Confirmed { look, details, late: false })
    }

    /// Whether the report on the last change is there by now.
    pub fn answered(&self) -> bool {
        self.status().is_some_and(|status| status.request == Some(self.request))
    }

    /// `unnumbered` accepts a report without a change's number: the first helper had none.
    fn wait_for_report(&self, unnumbered: bool, pause: Pause) -> Result<Option<HelperStatus>, Failed> {
        for _ in 0..120 {
            if let Some(status) =
                self.status().filter(|status| status.request == Some(self.request) || (unnumbered && status.request.is_none()))
            {
                return Ok(Some(status));
            }
            go_on(pause, 50)?;
        }
        Ok(None)
    }

    /// Copies the helper to a file named after its content. Explorer keeps the file it loaded until it restarts, so an
    /// update never has to overwrite a file in use.
    fn stage(&self, source: &Path) -> io::Result<PathBuf> {
        let bytes = fs::read(source)?;
        let build = &self.build;
        if build_of(&bytes) != *build {
            return Err(io::Error::other("the taskbar helper changed while the app was running. Start the app again."));
        }
        let target = self.staging.join(format!("SoltexTaskbar-{build}.dll"));
        if fs::read(&target).ok().as_ref() != Some(&bytes) {
            files::write_atomic(&target, &bytes)?;
        }
        for entry in fs::read_dir(&self.staging)?.flatten() {
            // One still loaded by Explorer cannot be deleted; it goes after the next restart.
            if staged_build(&entry.file_name().to_string_lossy()).is_some_and(|other| other != *build) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(target)
    }
}

/// The helper shipped with the app for this PC, or `None` when it is missing or cannot be used here.
pub fn bundled() -> Option<PathBuf> {
    if !architecture_supported() {
        return None;
    }
    beside(&std::env::current_exe().ok()?)
}

/// Only the file right next to the program: a `TaskbarHelper` folder there is left over from an earlier installation.
fn beside(program: &Path) -> Option<PathBuf> {
    Some(program.with_file_name("SoltexTaskbar.dll")).filter(|path| path.is_file())
}

/// Whether this app can load a helper that also runs inside Explorer. The app loads the helper into itself to find its
/// hook, so the helper must match both the app and Explorer: an x64 app on an ARM64 PC can do neither.
pub fn architecture_supported() -> bool {
    let own = if cfg!(target_arch = "x86_64") {
        IMAGE_FILE_MACHINE_AMD64
    } else if cfg!(target_arch = "aarch64") {
        IMAGE_FILE_MACHINE_ARM64
    } else {
        return false;
    };
    let (mut process, mut native) = (IMAGE_FILE_MACHINE::default(), IMAGE_FILE_MACHINE::default());
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native)) }.is_ok() && native == own
}

/// One `Taskbars` entry. The handle is a signed decimal number; the helper compares its low 32 bits.
fn encode(window: isize, look: Drawn) -> String {
    format!("hwnd={window};look={};color={};line={}", look.kind as u32, look.color, u32::from(look.line))
}

/// The first 16 hex digits of the SHA-256: the staged file's name and the event's suffix.
fn build_of(bytes: &[u8]) -> String {
    let mut hash = [0_u8; 32];
    if unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut hash) }.is_err() {
        return String::new();
    }
    hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

fn staged_build(file: &str) -> Option<String> {
    Some(file.strip_prefix("SoltexTaskbar-")?.strip_suffix(".dll")?.to_owned())
}

/// A process's creation time as a FILETIME, or 0 when it cannot be read.
fn start_time(process: u32) -> u64 {
    let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process) else { return 0 };
        let handle = Owned::new(handle);
        let [exit, kernel, user] = &mut other;
        if GetProcessTimes(*handle, &mut created, exit, kernel, user).is_err() {
            return 0;
        }
    }
    u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime)
}

fn open_event(name: &str) -> Option<Owned<windows::Win32::Foundation::HANDLE>> {
    unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide(name).as_ptr())).ok().map(|handle| Owned::new(handle)) }
}

fn set_event(name: &str) {
    if let Some(event) = open_event(name) {
        unsafe {
            let _ = SetEvent(*event);
        }
    }
}

fn go_on(pause: Pause, milliseconds: u64) -> Result<(), Failed> {
    if pause(Duration::from_millis(milliseconds)) { Ok(()) } else { Err(Failed::Stopped) }
}

/// The shared memory the helper reads its key and event name from while it starts.
struct Startup {
    _mapping: Owned<windows::Win32::Foundation::HANDLE>,
}

impl Startup {
    /// What the helper reads of it, its closing zero included.
    const MOST: usize = 1023;

    fn new(process: u32, text: &str) -> Result<Self, Failed> {
        let units = wide(text);
        if units.len() > Self::MOST {
            return Err(Failed::Problem("The taskbar helper cannot start from this folder: its path is too long.".into()));
        }
        let bytes = Self::MOST * 2;
        unsafe {
            let name = wide(format!(r"Local\SoltexTaskbarInit.{process}"));
            let mapping = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, bytes as u32, PCWSTR(name.as_ptr()))
                .map_err(io::Error::from)?;
            let taken = GetLastError() == ERROR_ALREADY_EXISTS;
            let mapping = Owned::new(mapping);
            if taken {
                return Err(Failed::Problem("Another copy of Soltex is changing the taskbar right now. Try again in a moment.".into()));
            }
            let view = MapViewOfFile(*mapping, FILE_MAP_WRITE, 0, 0, bytes);
            if view.Value.is_null() {
                return Err(io::Error::last_os_error().into());
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), view.Value.cast::<u16>(), units.len());
            let _ = UnmapViewOfFile(view);
            Ok(Self { _mapping: mapping })
        }
    }
}

/// This app's own copy of the DLL, only to find its hook; Explorer keeps its own.
struct Module(HMODULE);

impl Module {
    fn load(path: &Path) -> io::Result<Self> {
        Ok(Self(unsafe { LoadLibraryW(PCWSTR(wide(path).as_ptr())) }.map_err(io::Error::from)?))
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TaskbarLookKind;

    fn scratch(name: &str) -> (String, PathBuf) {
        let id = std::process::id();
        (format!(r"Software\SoltexTests\{id}\{name}"), std::env::temp_dir().join(format!("soltex-{name}-{id}")))
    }

    #[test]
    fn a_report_is_read() {
        let status = HelperStatus::parse(
            "targets=8 applied=7 look=3 hr=0x00000000 styled=2 styleApplied=1 styleHr=0x80070057 request=1072043220 mapped=6 resting=1 windows=3",
        )
        .unwrap();
        assert_eq!((status.targets, status.applied, status.look, status.result), (8, 7, 3, 0));
        assert_eq!((status.styled, status.style_applied, status.style_result), (2, 1, 0x8007_0057_u32 as i32));
        assert_eq!((status.request, status.mapped, status.windows, status.resting), (Some(1_072_043_220), Some(6), Some(3), true));
        assert_eq!(HelperStatus::parse(""), None);
        assert_eq!(HelperStatus::parse("nonsense hr=0xZZ").unwrap(), HelperStatus::default());
    }

    #[test]
    fn a_background_outside_the_taskbars_does_not_confuse_them() {
        let report = |targets, mapped, windows| HelperStatus { targets, mapped, windows, ..Default::default() };
        // Three taskbars and the background of the hidden icons, which belongs to none of them.
        assert_eq!(report(8, Some(6), Some(3)).tells_apart(3), Some(true));
        assert_eq!(report(6, Some(4), Some(2)).tells_apart(3), Some(false));
        assert_eq!(report(0, Some(0), Some(0)).tells_apart(2), None);
        assert_eq!(report(4, Some(2), None).tells_apart(2), None, "a report of an earlier helper, which does not say");
    }

    #[test]
    fn settings_are_written_in_the_agreed_form() {
        let (key, folder) = scratch("helper-write");
        let mut helper = Helper::new(&key, r"Local\SoltexTests", &folder, None, None);
        helper.resting = Drawn { kind: TaskbarLookKind::Opaque, color: 0xFF33_6699, line: false };
        let read = |name: &str| registry::read(Hive::CurrentUser, &key, name).unwrap();
        registry::write(Hive::CurrentUser, &key, "Status", &Value::Text("targets=1".into())).unwrap();
        let red = Drawn { kind: TaskbarLookKind::Clear, color: 0x80FF_0000, line: true };
        let rule = StyleRule::new("A", "B", "", "C.D", "1");
        helper.write(red, &[rule], &[(65_744, red), (-5, Drawn { line: false, ..red }), (0, red)]).unwrap();
        assert_eq!(helper.status(), None, "a new request clears the last report");
        assert_eq!(
            read("Taskbars"),
            Some(Value::Multi(vec!["hwnd=65744;look=1;color=2164195328;line=1".into(), "hwnd=-5;look=1;color=2164195328;line=0".into()]))
        );
        assert_eq!(read("Styles"), Some(Value::Multi(vec!["A|B||C.D|1".into()])));
        for (name, value) in [
            ("Look", 1),
            ("Color", 0x80FF_0000),
            ("Line", 1),
            ("RestLook", 2),
            ("RestColor", 0xFF33_6699),
            ("RestLine", 0),
            ("Owner", std::process::id()),
        ] {
            assert_eq!(read(name), Some(Value::Dword(value)), "{name}");
        }
        assert!(matches!(read("OwnerStart"), Some(Value::Qword(start)) if start != 0));
        let first = read("Request").unwrap().as_u32().unwrap();
        helper.write(Drawn::WINDOWS, &[], &[]).unwrap();
        assert!(read("Request").unwrap().as_u32().unwrap() > first);
        assert_eq!((read("Taskbars"), read("Styles")), (None, None));
        registry::delete_tree(Hive::CurrentUser, key.trim_end_matches(r"\helper-write")).unwrap();
    }

    #[test]
    fn a_helper_left_over_from_an_earlier_installation_is_not_used() {
        let folder = std::env::temp_dir().join(format!("soltex-taskbar-bundled-{}", std::process::id()));
        let program = folder.join("Soltex.exe");
        files::write_atomic(&folder.join(r"TaskbarHelper\x64\SoltexTaskbar.dll"), b"old helper").unwrap();
        assert_eq!(beside(&program), None);
        files::write_atomic(&folder.join("SoltexTaskbar.dll"), b"new helper").unwrap();
        assert_eq!(beside(&program), Some(folder.join("SoltexTaskbar.dll")));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn staging_keeps_one_file_per_build() {
        let (key, folder) = scratch("helper-stage");
        let source = folder.join("source.dll");
        files::write_atomic(&source, b"new helper").unwrap();
        let staging = folder.join("Taskbar");
        files::write_atomic(&staging.join("SoltexTaskbar-0123456789abcdef.dll"), b"old helper").unwrap();
        files::write_atomic(&staging.join("helper.log"), b"log").unwrap();
        let helper = Helper::new(&key, r"Local\SoltexTests", &staging, None, Some(&source));
        assert_eq!(helper.build.len(), 16);
        let staged = helper.stage(&source).unwrap();
        let build = &helper.build;
        assert_eq!(staged.file_name().unwrap().to_string_lossy(), format!("SoltexTaskbar-{build}.dll"));
        assert_eq!(fs::read(&staged).unwrap(), b"new helper");
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 2, "the old build is gone, the log is not");
        // A damaged copy is replaced.
        fs::write(&staged, b"damaged").unwrap();
        helper.stage(&source).unwrap();
        assert_eq!(fs::read(&staged).unwrap(), b"new helper");
        assert!(!helper.is_loaded(std::process::id()) && !helper.others_loaded(std::process::id()));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn waiting_stops_when_the_app_quits() {
        let (key, folder) = scratch("helper-wait");
        let helper = Helper::new(&key, r"Local\SoltexTests", &folder, None, None);
        assert_eq!(helper.confirm(true, &|_| false), Err(Failed::Stopped));
        assert_eq!(helper.confirm(true, &|_| true).unwrap().look.as_deref(), Some("The taskbar helper did not answer."));
        assert_eq!(helper.load(1, 1, &|_| true), Err(Failed::Problem("The taskbar helper is missing from this copy of the app.".into())));
        assert!(matches!(Startup::new(1, &"x".repeat(1100)), Err(Failed::Problem(_))));
    }

    #[test]
    fn the_build_is_the_start_of_the_sha256() {
        assert_eq!(build_of(b"abc"), "ba7816bf8f01cfea");
        assert_eq!(staged_build("SoltexTaskbar-ba7816bf8f01cfea.dll").as_deref(), Some("ba7816bf8f01cfea"));
        assert_eq!(staged_build("helper.log"), None);
    }
}
