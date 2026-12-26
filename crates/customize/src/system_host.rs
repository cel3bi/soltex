//! The real Windows behind the administrator items.
//!
//! Reading works for any account and starts no program, so a page or a check can do it often: the registry has policies and
//! services, and Task Scheduler, the firewall and the package manager answer for the rest. Changing needs administrator
//! rights and happens only in the elevated helper, with Windows' own tools: `sc` for services, `schtasks` for tasks,
//! `netsh` for firewall rules, and the products' uninstallers for OneDrive and Edge.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use soltex_win::paths;
use soltex_win::registry::{self as win_registry, Hive};
use windows::Management::Deployment::PackageManager;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::NetworkManagement::WindowsFirewall::{INetFwPolicy2, NetFwPolicy2};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{FOLDERID_ProgramFilesX86, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{BSTR, HSTRING};

use crate::com::Com;
use crate::guard::contains;
use crate::registry::{self, plain};
use crate::system_catalog::{App, Blocked};
use crate::system_engine::{HostResult, SystemHost};
use crate::value::RegistryValue;

const TOOL_LIMIT: Duration = Duration::from_secs(60);
const UNINSTALL_LIMIT: Duration = Duration::from_secs(4 * 60);

#[derive(Default)]
pub struct WindowsSystemHost {
    /// Store apps of this account, in lower case, once asked for.
    packages: Mutex<Option<HashSet<String>>>,
}

impl WindowsSystemHost {
    fn uninstall(&self, app: App, program: &Path, arguments: &[&str]) -> HostResult<()> {
        let mut child = command(program, arguments).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(start_error(program))?;
        wait(&mut child, program, UNINSTALL_LIMIT)?;
        // Uninstallers hand over to a copy of themselves, which finishes a little later.
        let until = Instant::now() + TOOL_LIMIT;
        while self.app_installed(app)? == Some(true) && Instant::now() < until {
            thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    }

    fn remove_one_drive(&self) -> HostResult<()> {
        let mut found = false;
        tool("taskkill.exe", &["/F", "/IM", "OneDrive.exe"])?;
        for folder in one_drive_machine_folders().filter(|f| f.join("OneDrive.exe").is_file()) {
            if let Some(setup) = newest_version(&folder, "OneDriveSetup.exe") {
                self.uninstall(App::OneDrive, &setup, &["/uninstall", "/allusers"])?;
                found = true;
            }
        }
        // Setup copies inside the user's own folder are never run here: any program could have replaced them.
        if one_drive_user_program().is_some_and(|program| program.is_file()) {
            let windows = [paths::system32(), paths::windows().join("SysWOW64")];
            let Some(setup) = windows.iter().map(|f| f.join("OneDriveSetup.exe")).find(|f| f.is_file()) else {
                return Err("Windows has no uninstaller for it. Remove OneDrive in Windows Settings, under Apps.".into());
            };
            self.uninstall(App::OneDrive, &setup, &["/uninstall"])?;
            found = true;
        }
        if found { Ok(()) } else { Err("The OneDrive uninstaller was not found.".into()) }
    }

    fn remove_edge(&self) -> HostResult<()> {
        let folder = edge_program().and_then(|program| program.parent().map(Path::to_path_buf));
        let Some(setup) = folder.and_then(|folder| newest_version(&folder, r"Installer\setup.exe")) else {
            return Err("The Edge uninstaller was not found.".into());
        };
        tool("taskkill.exe", &["/F", "/IM", "msedge.exe"])?;
        self.uninstall(App::Edge, &setup, &["--uninstall", "--system-level", "--verbose-logging", "--force-uninstall"])
    }
}

impl SystemHost for WindowsSystemHost {
    fn read(&self, hive: Hive, path: &str, name: &str) -> HostResult<RegistryValue> {
        registry::read(hive, path, name).map_err(|error| plain(&error))
    }

    fn write(&self, hive: Hive, path: &str, name: &str, value: &RegistryValue) -> HostResult<()> {
        registry::write(hive, path, name, value).map_err(|error| plain(&error))
    }

    fn service_start(&self, service: &str) -> HostResult<Option<i32>> {
        let start = self.read(Hive::LocalMachine, &format!(r"SYSTEM\CurrentControlSet\Services\{service}"), "Start")?;
        Ok(if let RegistryValue::Dword(start) = start { Some(start) } else { None })
    }

    fn set_service_start(&self, service: &str, start: i32) -> HostResult<()> {
        let mode = match start {
            2 => "auto",
            3 => "demand",
            4 => "disabled",
            _ => return Err("This is not a way to start a service.".into()),
        };
        checked("sc.exe", &["config", service, "start=", mode])?;
        if start == 4 {
            tool("sc.exe", &["stop", service])?;
        }
        Ok(())
    }

    fn start_service(&self, service: &str) -> HostResult<()> {
        match tool("sc.exe", &["start", service])? {
            // 1056: already running.
            (0 | 1056, _) => Ok(()),
            (code, output) => Err(format!("sc.exe failed ({code}): {}", output.trim())),
        }
    }

    fn task_enabled(&self, path: &str) -> HostResult<Option<bool>> {
        found(task_enabled(path)).map_err(|error| format!("Task Scheduler did not answer ({}).", code(&error)))
    }

    fn set_task_enabled(&self, path: &str, enabled: bool) -> HostResult<()> {
        checked("schtasks.exe", &["/Change", "/TN", path, if enabled { "/ENABLE" } else { "/DISABLE" }])
    }

    fn firewall_rule_exists(&self, rule: &str) -> HostResult<bool> {
        let rule = found(firewall_rule(rule)).map_err(|error| format!("Windows Firewall did not answer ({}).", code(&error)))?;
        Ok(rule.is_some())
    }

    fn add_firewall_block(&self, rule: &str, blocked: Blocked) -> HostResult<()> {
        let what = match blocked {
            Blocked::Service(service) => format!("service={service}"),
            Blocked::Program(program) => format!("program={}", paths::system32().join(program).display()),
        };
        let name = format!("name={rule}");
        let arguments = ["advfirewall", "firewall", "add", "rule", &name, "dir=out", "action=block", "enable=yes", "profile=any", &what];
        checked("netsh.exe", &arguments)
    }

    fn remove_firewall_rule(&self, rule: &str) -> HostResult<()> {
        checked("netsh.exe", &["advfirewall", "firewall", "delete", "rule", &format!("name={rule}")])
    }

    fn app_installed(&self, app: App) -> HostResult<Option<bool>> {
        match app {
            App::OneDrive => {
                let machine = one_drive_machine_folders().map(|folder| folder.join("OneDrive.exe"));
                Ok(Some(one_drive_user_program().into_iter().chain(machine).any(|program| program.is_file())))
            }
            App::Edge => Ok(Some(edge_program().is_some_and(|program| program.is_file()))),
            App::Store(package) => {
                let mut packages = self.packages.lock().unwrap_or_else(PoisonError::into_inner);
                if packages.is_none() {
                    *packages = Some(store_packages().map_err(|error| format!("Windows did not list the Store apps ({}).", code(&error)))?);
                }
                Ok(packages.as_ref().is_some_and(|all| all.contains(&package.to_ascii_lowercase())).then_some(true))
            }
        }
    }

    fn remove_app(&self, app: App, name: &str) -> HostResult<()> {
        match app {
            App::OneDrive => self.remove_one_drive(),
            App::Edge => self.remove_edge(),
            App::Store(package) => {
                let removed = remove_store_app(package);
                *self.packages.lock().unwrap_or_else(PoisonError::into_inner) = None;
                match removed {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(format!("Removing {name} did not finish.")),
                    Err(error) => Err(format!("Windows could not remove {name} ({}).", code(&error))),
                }
            }
        }
    }

    fn other_browser_installed(&self) -> HostResult<bool> {
        let mut browsers = Vec::new();
        for hive in [Hive::LocalMachine, Hive::CurrentUser] {
            browsers.extend(win_registry::subkeys(hive, r"SOFTWARE\Clients\StartMenuInternet").unwrap_or_default());
        }
        Ok(browsers.iter().any(|name| !contains(name, "Edge") && !name.eq_ignore_ascii_case("IEXPLORE.EXE")))
    }
}

fn program_files_x86() -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(&FOLDERID_ProgramFilesX86, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(text.0.cast()));
        path
    }
}

fn edge_program() -> Option<PathBuf> {
    Some(program_files_x86()?.join(r"Microsoft\Edge\Application\msedge.exe"))
}

fn one_drive_user_program() -> Option<PathBuf> {
    Some(paths::local_app_data()?.join(r"Microsoft\OneDrive\OneDrive.exe"))
}

fn one_drive_machine_folders() -> impl Iterator<Item = PathBuf> {
    [paths::program_files(), program_files_x86()].into_iter().flatten().map(|root| root.join("Microsoft OneDrive"))
}

/// `file` in the newest of the folders named after a version, such as `26.189.0928.0002`.
fn newest_version(folder: &Path, file: &str) -> Option<PathBuf> {
    let version = |name: &str| name.split('.').map(|part| part.parse().ok()).collect::<Option<Vec<u32>>>();
    let folders = fs::read_dir(folder).ok()?.flatten();
    let found = folders.filter_map(|entry| Some((version(entry.file_name().to_str()?)?, entry.path().join(file))));
    found.filter(|(_, path)| path.is_file()).max().map(|(_, path)| path)
}

fn task_enabled(path: &str) -> windows::core::Result<bool> {
    let _com = Com::start(COINIT_MULTITHREADED);
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let this_pc = VARIANT::default();
        service.Connect(&this_pc, &this_pc, &this_pc, &this_pc)?;
        Ok(service.GetFolder(&BSTR::from(r"\"))?.GetTask(&BSTR::from(path))?.Enabled()?.as_bool())
    }
}

/// Fails with "file not found" when there is no such rule.
fn firewall_rule(name: &str) -> windows::core::Result<()> {
    let _com = Com::start(COINIT_MULTITHREADED);
    unsafe {
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        policy.Rules()?.Item(&BSTR::from(name)).map(drop)
    }
}

/// `None` for something that isn't on this PC.
fn found<T>(result: windows::core::Result<T>) -> windows::core::Result<Option<T>> {
    let missing = [ERROR_FILE_NOT_FOUND.to_hresult(), ERROR_PATH_NOT_FOUND.to_hresult()];
    match result {
        Err(error) if missing.contains(&error.code()) => Ok(None),
        result => result.map(Some),
    }
}

fn store_packages() -> windows::core::Result<HashSet<String>> {
    let packages = PackageManager::new()?.FindPackagesByUserSecurityId(&HSTRING::new())?;
    packages.into_iter().map(|package| Ok(package.Id()?.Name()?.to_string_lossy().to_ascii_lowercase())).collect()
}

/// Removes the app for this account. `false` when Windows didn't finish in time.
fn remove_store_app(name: &str) -> windows::core::Result<bool> {
    let manager = PackageManager::new()?;
    let packages: Vec<_> = manager.FindPackagesByUserSecurityId(&HSTRING::new())?.into_iter().collect();
    for package in packages {
        let id = package.Id()?;
        if !id.Name()?.to_string_lossy().eq_ignore_ascii_case(name) {
            continue;
        }
        let removal = manager.RemovePackageAsync(&id.FullName()?)?;
        let until = Instant::now() + UNINSTALL_LIMIT;
        while removal.Status()? == windows::Foundation::AsyncStatus::Started {
            if Instant::now() > until {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(50));
        }
        removal.GetResults()?.ExtendedErrorCode()?.ok()?;
    }
    Ok(true)
}

fn code(error: &windows::core::Error) -> String {
    format!("0x{:08X}", error.code().0)
}

fn command(program: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.args(arguments).current_dir(paths::system32()).stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0);
    command
}

fn name_of(program: &Path) -> String {
    program.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn start_error(program: &Path) -> impl Fn(std::io::Error) -> String {
    let name = name_of(program);
    move |error| format!("{name} could not start: {}", plain(&error))
}

/// Runs one of Windows' console tools.
fn tool(name: &str, arguments: &[&str]) -> HostResult<(i32, String)> {
    run(&paths::system32().join(name), arguments, TOOL_LIMIT)
}

fn checked(name: &str, arguments: &[&str]) -> HostResult<()> {
    match tool(name, arguments)? {
        (0, _) => Ok(()),
        (code, output) => Err(format!("{name} failed ({code}): {}", output.trim())),
    }
}

/// Runs a console program to its end and returns its exit code and what it printed.
fn run(program: &Path, arguments: &[&str], limit: Duration) -> HostResult<(i32, String)> {
    let mut child = command(program, arguments).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(start_error(program))?;
    let (sender, printed) = mpsc::channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] =
        [child.stdout.take().map(|pipe| Box::new(pipe) as _), child.stderr.take().map(|pipe| Box::new(pipe) as _)];
    for (index, mut pipe) in pipes.into_iter().flatten().enumerate() {
        let sender = sender.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = sender.send((index, bytes));
        });
    }
    drop(sender);
    let code = wait(&mut child, program, limit)?;
    // A process the tool left behind may keep the pipe open, so this doesn't wait for long.
    let mut parts: Vec<_> = (0..2).map_while(|_| printed.recv_timeout(Duration::from_secs(2)).ok()).collect();
    parts.sort_unstable();
    Ok((code, parts.iter().map(|(_, bytes)| from_console(bytes)).collect()))
}

fn wait(child: &mut Child, program: &Path, limit: Duration) -> HostResult<i32> {
    let until = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().map_err(|error| plain(&error))? {
            return Ok(status.code().unwrap_or(-1));
        }
        if Instant::now() > until {
            // With everything it started.
            let _ = command(&paths::system32().join("taskkill.exe"), &["/F", "/T", "/PID", &child.id().to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{} did not finish.", name_of(program)));
        }
        thread::sleep(Duration::from_millis(15));
    }
}

/// Console tools print in the PC's OEM code page.
fn from_console(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let length = unsafe { MultiByteToWideChar(CP_OEMCP, flags, bytes, None) };
    let mut wide = vec![0; usize::try_from(length).unwrap_or(0)];
    unsafe { MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut wide)) };
    String::from_utf16_lossy(&wide)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempFolder;

    #[test]
    fn picks_the_newest_version_by_number() {
        let folder = TempFolder::new();
        for version in ["99.0.1.0", "100.0.0.9", "100.0.0.10", "101.0.0.0", "SetupMetrics"] {
            fs::create_dir_all(folder.join(version)).unwrap();
            if version != "101.0.0.0" {
                fs::write(folder.join(version).join("setup.exe"), "").unwrap();
            }
        }
        assert_eq!(newest_version(&folder.join(""), "setup.exe").unwrap(), folder.join(r"100.0.0.10\setup.exe"));
        assert_eq!(newest_version(&folder.join("missing"), "setup.exe"), None);
    }

    #[test]
    fn runs_tools_and_gives_up_on_ones_that_hang() {
        let cmd = paths::system32().join("cmd.exe");
        let (code, output) = run(&cmd, &["/d", "/c", "echo out& echo err 1>&2& exit 3"], TOOL_LIMIT).unwrap();
        assert_eq!((code, output.replace(['\r', ' '], "").as_str()), (3, "out\nerr\n"));
        let missing = run(&paths::system32().join("not-a-tool.exe"), &[], TOOL_LIMIT).unwrap_err();
        assert!(missing.starts_with("not-a-tool.exe could not start: "), "{missing}");
        let started = Instant::now();
        let stopped = run(&cmd, &["/d", "/c", "ping -n 120 127.0.0.1"], Duration::from_millis(300));
        assert_eq!(stopped.unwrap_err(), "cmd.exe did not finish.");
        assert!(started.elapsed() < Duration::from_secs(100), "{:?}", started.elapsed());
    }

    #[test]
    fn reads_this_pc_without_administrator_rights() {
        let host = WindowsSystemHost::default();
        assert_eq!(host.service_start("soltex-no-such-service").unwrap(), None);
        assert!(host.service_start("Schedule").unwrap().is_some());
        assert_eq!(host.task_enabled(r"\Soltex\no such task").unwrap(), None);
        assert!(!host.firewall_rule_exists("Soltex - no such rule").unwrap());
        assert!(host.app_installed(App::Edge).unwrap().is_some());
        assert!(host.other_browser_installed().is_ok());
    }
}
