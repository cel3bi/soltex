//! The Soltex cooling helper. As a Windows service (`--service`) it drives the motherboard's fan headers from the
//! processor temperature and answers Soltex on a local pipe; it gives every header back to the BIOS whenever it stops,
//! and removes itself when Soltex is no longer installed. Soltex runs it as administrator for `--install` and
//! `--uninstall`; `--read` prints one reading, for checks.

mod chip;
mod cpu;
mod files;
mod hardware;
mod helper;
mod installer;
mod journal;
mod names;
mod pawnio;
mod ports;
mod service;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use soltex_cooling::{BoardHardware, SystemClock};
use windows::Win32::UI::Shell::IsUserAnAdmin;

use crate::files::Files;
use crate::service::ServiceManager;

const USAGE: &str = "SoltexCoolingHelper --install <path to Soltex.exe> | --uninstall | --read   (run by Soltex, as administrator)";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Service,
    Install(PathBuf),
    Uninstall,
    Read,
}

fn command(arguments: &[OsString]) -> Option<Command> {
    match arguments {
        [one] if one == "--service" => Some(Command::Service),
        [one, app] if one == "--install" => Some(Command::Install(app.into())),
        [one] if one == "--uninstall" => Some(Command::Uninstall),
        [one] if one == "--read" => Some(Command::Read),
        _ => None,
    }
}

/// A message for whoever started the helper, with the exit code that goes with it.
struct Failure(u8, String);

impl From<String> for Failure {
    fn from(problem: String) -> Self {
        Self(1, problem)
    }
}

fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let result = match command(&arguments) {
        Some(Command::Service) => service::run(helper::serve).map_err(Failure::from),
        Some(Command::Install(app)) => as_administrator(|files| install(files, &app)),
        Some(Command::Uninstall) => as_administrator(|files| Ok(installer::uninstall(files, &ServiceManager)?)),
        Some(Command::Read) => read().map_err(Failure::from),
        None => Err(Failure(2, USAGE.into())),
    };
    let Err(Failure(code, problem)) = result else { return ExitCode::SUCCESS };
    eprintln!("{problem}");
    if code == 1
        && let Ok(files) = Files::installed()
    {
        files.log(&format!("Failed: {problem}"));
    }
    ExitCode::from(code)
}

fn as_administrator(work: impl FnOnce(&Files) -> Result<(), Failure>) -> Result<(), Failure> {
    // SAFETY: a plain call.
    if !unsafe { IsUserAnAdmin() }.as_bool() {
        return Err(Failure(5, "Run as administrator.".into()));
    }
    work(&Files::installed()?)
}

fn install(files: &Files, app: &Path) -> Result<(), Failure> {
    if !installer::is_soltex(app) {
        return Err(Failure(2, "The path must name an installed Soltex.exe.".into()));
    }
    let source = std::env::current_exe().ok().filter(|path| installer::is_helper(path));
    let source = source.ok_or_else(|| "The helper's own path is unknown.".to_owned())?;
    Ok(installer::install(files, &ServiceManager, &source, app)?)
}

/// One reading as JSON. It drives nothing, and leaves headers another helper drives alone.
fn read() -> Result<(), String> {
    let mut board =
        hardware::Board::new(Box::new(hardware::ThisPc), Arc::new(SystemClock::default()), None, Arc::new(|line| eprintln!("{line}")));
    board.read()?;
    // The first reading after a while can be an old one.
    std::thread::sleep(Duration::from_millis(1200));
    let sample = board.read()?;
    println!("{}", serde_json::to_string_pretty(&sample).map_err(|error| error.to_string())?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_taken_exactly() {
        let parse = |text: &[&str]| command(&text.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(parse(&["--service"]), Some(Command::Service));
        assert_eq!(parse(&["--install", r"C:\Soltex\Soltex.exe"]), Some(Command::Install(r"C:\Soltex\Soltex.exe".into())));
        assert_eq!((parse(&["--uninstall"]), parse(&["--read"])), (Some(Command::Uninstall), Some(Command::Read)));
        for wrong in [&[][..], &["--install"], &["--install", "a", "b"], &["--SERVICE"], &["--read", "--uninstall"], &["/?"]] {
            assert_eq!(parse(wrong), None, "{wrong:?}");
        }
    }
}
