//! Other programs that set the coolers. While one is found Soltex only reads them, so two programs never fight over the
//! pump and fans.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use soltex_win::from_wide;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::board::lock;
use crate::overlapped::Event;
use crate::xml;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    /// Can be turned off from Soltex.
    ScheduledTask,
    /// Has to be closed by the user.
    RunningApp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoolingConflict {
    pub kind: ConflictKind,
    /// A task's path in Task Scheduler, or a fixed name for an app.
    pub id: String,
    pub name: String,
    pub detail: String,
}

impl CoolingConflict {
    pub fn can_turn_off(&self) -> bool {
        self.kind == ConflictKind::ScheduledTask
    }
}

pub trait CoolingConflicts: Send + Sync {
    /// Slow: call from a worker thread. Returns early, with what it has, once `stop` is set.
    fn find(&self, stop: &Event) -> Vec<CoolingConflict>;

    /// Turns a scheduled task off (not deleted, so it can be turned on again). Slow: call from a worker thread.
    fn turn_off(&self, conflict: &CoolingConflict) -> Result<(), String>;
}

/// Enabled scheduled tasks that run liquidctl (directly or through a script of theirs that mentions it), and a running
/// NZXT CAM. Soltex never starts or calls NZXT software.
#[derive(Default)]
pub struct WindowsConflicts {
    /// The tasks found last, kept when Task Scheduler can't be asked, so a failed check never counts as "no conflict".
    tasks: Mutex<Vec<CoolingConflict>>,
}

const TOOL_TIMEOUT: Duration = Duration::from_secs(20);
const SCRIPTS: [&str; 6] = [".ps1", ".cmd", ".bat", ".py", ".vbs", ".js"];
const LARGEST_SCRIPT: u64 = 256 * 1024;

impl CoolingConflicts for WindowsConflicts {
    fn find(&self, stop: &Event) -> Vec<CoolingConflict> {
        let mut found = Vec::new();
        if process_names().iter().any(|name| is_cam(name)) {
            found.push(CoolingConflict {
                kind: ConflictKind::RunningApp,
                id: "app:nzxt-cam".into(),
                name: "NZXT CAM".into(),
                detail: "NZXT CAM is running and sets the same devices. Close it to let Soltex control them.".into(),
            });
        }
        let listed = schtasks(&["/Query", "/XML"], Some(stop));
        let mut tasks = lock(&self.tasks);
        if let Ok(listing) = listed {
            *tasks = parse_tasks(&listing, &read_script);
        }
        found.extend(tasks.iter().cloned());
        found
    }

    fn turn_off(&self, conflict: &CoolingConflict) -> Result<(), String> {
        let name = &conflict.name;
        if !conflict.can_turn_off() {
            return Err(format!("Close {name} to let Soltex control the coolers."));
        }
        schtasks(&["/Change", "/TN", &conflict.id, "/DISABLE"], None).map_err(|reason| {
            let reason = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
            format!("Windows didn't turn off {name}{reason}. You can turn it off in Task Scheduler.")
        })?;
        lock(&self.tasks).retain(|task| task.id != conflict.id);
        Ok(())
    }
}

fn is_cam(process: &str) -> bool {
    let name = process.to_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    name.starts_with("nzxt cam") || name == "nzxtcam"
}

/// The file names of every running program.
fn process_names() -> Vec<String> {
    let mut names = Vec::new();
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: the snapshot is closed below, and the entry carries its size.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return names };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            names.push(from_wide(&entry.szExeFile));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    names
}

/// Runs Windows' own schtasks.exe without a window. The error is what it said.
fn schtasks(arguments: &[&str], stop: Option<&Event>) -> Result<String, String> {
    let mut child = Command::new(soltex_win::paths::system32().join("schtasks.exe"))
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|error| error.to_string())?;
    // Both ends are read as they fill up; a full pipe would hold the tool forever.
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let output = read(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let error = read(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < TOOL_TIMEOUT && !stop.is_some_and(Event::is_set) => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let (output, error) = (output.join().unwrap_or_default(), error.join().unwrap_or_default());
    match status {
        None => Err("schtasks.exe did not answer.".into()),
        Some(status) if status.success() => Ok(decode(&output)),
        Some(_) => Err((decode(&output) + &decode(&error)).trim().to_owned()),
    }
}

/// A console tool's output: UTF-8 when it is, else the console's code page.
fn decode(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    // SAFETY: the first call asks for the length the second one's buffer gets.
    unsafe {
        let length = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        let mut text = vec![0; usize::try_from(length).unwrap_or(0)];
        MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut text));
        String::from_utf16_lossy(&text)
    }
}

/// Enabled tasks in schtasks' XML listing (each task follows a comment with its path) whose command, arguments or script
/// mention liquidctl.
fn parse_tasks(listing: &str, read_script: &dyn Fn(&str) -> Option<String>) -> Vec<CoolingConflict> {
    let mut found = Vec::new();
    let mut rest = listing;
    while let Some((path, after)) = rest.split_once("<!--").and_then(|(_, comment)| comment.split_once("-->")) {
        rest = after;
        let path = path.trim();
        let Some(start) = after.find("<Task") else { break };
        let Some(end) = after[start..].find("</Task>") else { break };
        if !path.starts_with('\\') {
            continue;
        }
        let end = start + end + "</Task>".len();
        if runs_liquidctl(&after[start..end], read_script) {
            let name = path.trim_start_matches('\\');
            found.push(CoolingConflict {
                kind: ConflictKind::ScheduledTask,
                id: path.to_owned(),
                name: name.to_owned(),
                detail: format!(
                    "The scheduled task “{name}” runs liquidctl, which sets the same devices. Turn it off to let Soltex control them; it is \
                     only turned off, not deleted."
                ),
            });
        }
        rest = &after[end..];
    }
    found
}

fn runs_liquidctl(task: &str, read_script: &dyn Fn(&str) -> Option<String>) -> bool {
    let mut enabled = true;
    let mut commands: Vec<String> = Vec::new();
    let readable = xml::texts(task, |path, text| match path {
        ["Task", "Settings", "Enabled"] => enabled = !text.trim().eq_ignore_ascii_case("false"),
        ["Task", "Actions", "Exec", "Command" | "Arguments"] => commands.push(text.to_owned()),
        _ => {}
    });
    if !readable || !enabled {
        return false;
    }
    // A command can sit in one element and its script in the next, so the script search sees them as one line.
    commands.iter().any(|text| mentions(text))
        || scripts_in(&commands.join(" ")).iter().any(|script| read_script(script).is_some_and(|text| mentions(&text)))
}

fn mentions(text: &str) -> bool {
    text.to_ascii_lowercase().contains("liquidctl")
}

/// Script files (full paths) named in a command line, quoted or not.
fn scripts_in(command_line: &str) -> Vec<String> {
    let mut tokens = vec![String::new()];
    let mut quoted = false;
    for c in command_line.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => tokens.push(String::new()),
            c => tokens.last_mut().expect("starts with one token").push(c),
        }
    }
    let is_script = |path: &String| {
        let lower = path.to_lowercase();
        SCRIPTS.iter().any(|extension| lower.ends_with(extension)) && Path::new(path).is_absolute()
    };
    tokens.iter().map(|token| expand(token)).filter(is_script).collect()
}

/// `%NAME%` replaced by the environment variable, when there is one.
fn expand(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        match after.split_once('%').and_then(|(name, after)| Some((std::env::var(name).ok()?, after))) {
            Some((value, after)) => {
                out.push_str(&value);
                rest = after;
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

fn read_script(path: &str) -> Option<String> {
    let bytes = soltex_win::files::read_limited(Path::new(path), LARGEST_SCRIPT).ok()?;
    if let [0xFF, 0xFE, text @ ..] = bytes.as_slice() {
        let units: Vec<u16> = text.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        return Some(String::from_utf16_lossy(&units));
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = r#"
<!-- \Fans - Quiet curves -->
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger></Triggers>
  <Settings><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries></Settings>
  <Actions Context="Author"><Exec><Command>powershell.exe</Command>
  <Arguments>-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "C:\Users\me\fan-curves\apply-fan-curves.ps1"</Arguments></Exec></Actions>
</Task>

<!-- \Direct -->
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Actions><Exec><Command>C:\Tools\LiquidCtl.exe</Command><Arguments>--match kraken set pump speed 60</Arguments></Exec></Actions>
</Task>

<!-- \Turned off -->
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Settings><Enabled>false</Enabled></Settings>
  <Actions><Exec><Command>liquidctl</Command></Exec></Actions>
</Task>

<!-- \Broken -->
<Task><Actions><Exec><Command>liquidctl</Exec></Actions></Task>

<!-- \Microsoft\Other -->
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Actions><Exec><Command>C:\Windows\System32\cleanmgr.exe</Command><Arguments>"C:\Scripts\clean.ps1"</Arguments></Exec></Actions>
</Task>

<!-- \Lüfter & Co -->
<Task xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Actions><Exec><Command>cmd.exe</Command><Arguments>/c &quot;C:\s p\fans.cmd&quot; &amp;&amp; exit</Arguments></Exec></Actions>
</Task>
"#;

    #[test]
    fn tasks_that_run_liquidctl_are_found_directly_or_through_a_script() {
        let found = parse_tasks(LISTING, &|path| match path {
            r"C:\Users\me\fan-curves\apply-fan-curves.ps1" => Some("& $py -m liquidctl --match kraken initialize".into()),
            r"C:\Scripts\clean.ps1" => Some("Remove-Item temp".into()),
            r"C:\s p\fans.cmd" => Some("LIQUIDCTL set fan1 speed 40".into()),
            _ => None,
        });
        let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, [r"\Fans - Quiet curves", r"\Direct", r"\Lüfter & Co"]);
        assert!(found.iter().all(CoolingConflict::can_turn_off));
        assert_eq!(found[0].name, "Fans - Quiet curves");
        assert!(
            found[0]
                .detail
                .starts_with("The scheduled task “Fans - Quiet curves” runs liquidctl, which sets the same devices. Turn it off")
        );
    }

    #[test]
    fn script_paths_are_read_from_command_lines() {
        assert_eq!(scripts_in(r#"-File "C:\Users\me\a b\run.ps1" -X"#), [r"C:\Users\me\a b\run.ps1"]);
        assert_eq!(scripts_in(r"/c C:\s\x.cmd D:\y.py relative.ps1"), [r"C:\s\x.cmd", r"D:\y.py"]);
        assert!(scripts_in("-NoProfile").is_empty());
        let windows = std::env::var("SystemRoot").unwrap();
        assert_eq!(scripts_in(r"%SystemRoot%\a.bat %nothing_like_this%\b.bat"), [format!(r"{windows}\a.bat")]);
    }

    #[test]
    fn cam_is_known_by_its_process_name() {
        assert!(["NZXT CAM.exe", "NZXT CAM Helper.exe", "nzxtcam.exe"].iter().all(|name| is_cam(name)));
        assert!(!["CAM.exe", "NZXT.exe", "soltex.exe"].iter().any(|name| is_cam(name)));
        assert!(!process_names().is_empty());
    }

    #[test]
    fn an_app_has_to_be_closed_by_hand() {
        let cam =
            CoolingConflict { kind: ConflictKind::RunningApp, id: "app:nzxt-cam".into(), name: "NZXT CAM".into(), detail: String::new() };
        assert_eq!(WindowsConflicts::default().turn_off(&cam).unwrap_err(), "Close NZXT CAM to let Soltex control the coolers.");
    }

    #[test]
    fn output_that_is_not_utf8_is_read_in_the_console_code_page() {
        assert_eq!(decode("Lüfter".as_bytes()), "Lüfter");
        let decoded = decode(b"L\x81fter");
        assert!(decoded.starts_with('L') && decoded.ends_with("fter"));
    }
}
