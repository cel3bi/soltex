//! Where the installed helper and its settings live. Only Windows and administrators can change the settings folder.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use soltex_cooling::BoardConfig;
use soltex_win::{files, paths, wide};
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetSecurityInfo,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};
use windows::Win32::System::SystemInformation::GetSystemTime;
use windows::core::{BOOL, PCWSTR, PWSTR};

pub const EXECUTABLE: &str = "SoltexCoolingHelper.exe";
pub const NOTICES: &str = "THIRD-PARTY-NOTICES.txt";
const LOG_LIMIT: u64 = 256 * 1024;
/// Far more than a config needs.
const FILE_LIMIT: u64 = 1024 * 1024;

/// Windows and administrators have full control, nobody else has any.
const OWN_FOLDER: &str = "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
/// The folder Soltex's administrator parts share: everyone reads, only Windows and administrators change it.
const SHARED_FOLDER: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;OW)";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct InstallRecord {
    app_path: String,
}

#[derive(Clone)]
pub struct Files {
    /// `%ProgramFiles%\Soltex\CoolingHelper`
    pub program: PathBuf,
    /// `%ProgramData%\Soltex\CoolingHelper`
    pub data: PathBuf,
    log: Arc<Mutex<()>>,
}

impl Files {
    pub fn installed() -> Result<Self, String> {
        let (Some(program), Some(data)) = (paths::program_files(), paths::program_data()) else {
            return Err("Windows doesn't say where programs are installed.".into());
        };
        Ok(Self::under(&program, &data))
    }

    pub fn under(program_files: &Path, program_data: &Path) -> Self {
        let own = |base: &Path| base.join("Soltex").join("CoolingHelper");
        Self { program: own(program_files), data: own(program_data), log: Arc::default() }
    }

    pub fn executable(&self) -> PathBuf {
        self.program.join(EXECUTABLE)
    }

    pub fn journal(&self) -> PathBuf {
        self.data.join("headers.json")
    }

    /// Control is off when there is no config, or none that can be read.
    pub fn load_config(&self) -> BoardConfig {
        let read = files::read_limited(&self.data.join("config.json"), FILE_LIMIT).ok();
        read.and_then(|bytes| serde_json::from_slice::<BoardConfig>(&bytes).ok()).unwrap_or_default().normalize()
    }

    pub fn save_config(&self, config: &BoardConfig) -> io::Result<()> {
        files::write_atomic(existing_folder(&self.data.join("config.json"))?, &serde_json::to_vec(config)?)
    }

    pub fn save_install(&self, app: &Path) -> io::Result<()> {
        let record = InstallRecord { app_path: app.to_string_lossy().into_owned() };
        files::write_atomic(existing_folder(&self.data.join("install.json"))?, &serde_json::to_vec(&record)?)
    }

    /// True while the Soltex.exe that installed the helper is still there, or when that can't be told: nothing readable
    /// was saved, or its drive isn't there now (locked, unplugged).
    pub fn soltex_installed(&self) -> bool {
        let read = files::read_limited(&self.data.join("install.json"), FILE_LIMIT).ok();
        let Some(record) = read.and_then(|bytes| serde_json::from_slice::<InstallRecord>(&bytes).ok()) else { return true };
        let path = Path::new(&record.app_path);
        if record.app_path.trim().is_empty() || path.is_file() {
            return true;
        }
        let root: PathBuf = path.components().take_while(|part| matches!(part, Component::Prefix(_) | Component::RootDir)).collect();
        fs::read_dir(root).is_err()
    }

    /// Adds a line to the log. There is none before the helper is installed or after it is removed.
    pub fn log(&self, message: &str) {
        let _one = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.data.is_dir() {
            return;
        }
        let path = self.data.join("helper.log");
        if fs::metadata(&path).is_ok_and(|file| file.len() > LOG_LIMIT) {
            let _ = files::replace(&path, &self.data.join("helper.log.old"));
        }
        // SAFETY: a plain call.
        let now = unsafe { GetSystemTime() };
        let line = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}Z  {message}\r\n",
            now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
        );
        // Logging never stops the helper.
        let _ = OpenOptions::new().create(true).append(true).open(path).and_then(|mut file| file.write_all(line.as_bytes()));
    }

    /// Makes the settings folder, or keeps the one there is, so that only Windows and administrators can change it.
    pub fn protect_data(&self) -> io::Result<()> {
        let shared = self.data.parent().ok_or(io::ErrorKind::InvalidInput)?;
        // Anyone may make folders in ProgramData, so this one could be somebody else's.
        make_folder(shared)?;
        let folder = open_folder(shared)?;
        if is_link(&folder)? {
            return Err(io::Error::other(format!(
                "{} leads somewhere else, so it can't be used. Delete it and try again.",
                shared.display()
            )));
        }
        secure(&folder, SHARED_FOLDER)?;
        // What someone without administrator rights left there isn't the helper's.
        if let Ok(folder) = open_folder(&self.data)
            && (is_link(&folder)? || !is_trusted_owner(&owner(&folder)?))
        {
            drop(folder);
            remove_tree(&self.data)?;
        }
        make_folder(&self.data)?;
        let folder = open_folder(&self.data)?;
        if is_link(&folder)? {
            return Err(io::Error::other(format!("{} leads somewhere else, so it can't be used.", self.data.display())));
        }
        secure(&folder, OWN_FOLDER)
    }
}

/// `path`, when its folder is there. Writing the file would make a missing folder with the access ProgramData gives
/// everyone; only [`Files::protect_data`] makes it.
pub fn existing_folder(path: &Path) -> io::Result<&Path> {
    if path.parent().is_some_and(Path::is_dir) { Ok(path) } else { Err(io::Error::other("The settings folder is missing.")) }
}

fn make_folder(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// The folder itself, even when it is a link.
fn open_folder(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode((FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC | WRITE_OWNER).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)
}

fn is_link(folder: &File) -> io::Result<bool> {
    Ok(folder.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0)
}

/// Memory Windows allocated with `LocalAlloc`.
struct Local(*mut std::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows for the caller, freed once.
        unsafe {
            LocalFree(Some(HLOCAL(self.0)));
        }
    }
}

/// Gives the folder the owner (if `sddl` names one) and the access list of `sddl`, and nothing inherited.
fn secure(folder: &File, sddl: &str) -> io::Result<()> {
    let sddl = wide(sddl);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let (mut owner, mut list) = (PSID::default(), std::ptr::null_mut::<ACL>());
    let (mut present, mut defaulted) = (BOOL::default(), BOOL::default());
    // SAFETY: the owner and the list point into the descriptor, which is freed at the end.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut descriptor, None)?;
        let _memory = Local(descriptor.0);
        GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted)?;
        GetSecurityDescriptorDacl(descriptor, &mut present, &mut list, &mut defaulted)?;
        let mut what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        if !owner.is_invalid() {
            what |= OWNER_SECURITY_INFORMATION;
        }
        let owner = (!owner.is_invalid()).then_some(owner);
        SetSecurityInfo(HANDLE(folder.as_raw_handle()), SE_FILE_OBJECT, what, owner, None, Some(list), None).ok()?;
    }
    Ok(())
}

fn owner(folder: &File) -> io::Result<String> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let (mut owner, mut text) = (PSID::default(), PWSTR::null());
    // SAFETY: the owner points into the descriptor, and both allocations are freed at the end.
    unsafe {
        let handle = HANDLE(folder.as_raw_handle());
        GetSecurityInfo(handle, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut descriptor))
            .ok()?;
        let _descriptor = Local(descriptor.0);
        ConvertSidToStringSidW(owner, &mut text)?;
        let _text = Local(text.0.cast());
        text.to_string().map_err(io::Error::other)
    }
}

/// Administrators, Windows or its installer.
fn is_trusted_owner(sid: &str) -> bool {
    ["S-1-5-32-544", "S-1-5-18", "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"].contains(&sid)
}

/// Deletes a folder with everything in it, or just the link when it is one. Files in use go when Windows restarts.
pub fn remove_tree(folder: &Path) -> io::Result<()> {
    let Ok(found) = fs::symlink_metadata(folder) else { return Ok(()) };
    if found.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return fs::remove_dir(folder);
    }
    for entry in fs::read_dir(folder)?.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_tree(&path)?;
        } else if fs::remove_file(&path).or_else(|_| fs::remove_dir(&path)).is_err() {
            remove_later(&path);
        }
    }
    if fs::remove_dir(folder).is_err() && folder.exists() {
        at_restart(folder);
    }
    Ok(())
}

/// A running program can't be deleted, but it can be renamed. Its old name is free again at once, so a helper installed
/// before the restart isn't deleted by it.
fn remove_later(path: &Path) {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.old", std::process::id()));
    let aside = path.with_file_name(name);
    at_restart(if fs::rename(path, &aside).is_ok() { &aside } else { path });
}

/// A folder that isn't empty by then stays.
fn at_restart(path: &Path) {
    let path = wide(path);
    // SAFETY: `path` is terminated and outlives the call.
    unsafe {
        let _ = MoveFileExW(PCWSTR(path.as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
    }
}

#[cfg(test)]
pub mod tests {
    use soltex_cooling::FanCurve;

    use super::*;

    pub struct Temporary(pub PathBuf, pub Files);

    impl Temporary {
        pub fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("soltex-helper-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let files = Files::under(&root.join("Program Files"), &root.join("ProgramData"));
            fs::create_dir_all(&files.data).unwrap();
            Self(root, files)
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_config_the_last_version_saved_still_counts() {
        let Temporary(_, files) = &Temporary::new("config");
        assert_eq!(files.load_config(), BoardConfig::default().normalize());
        let saved = r#"{"Enabled":true,"Curve":{"Points":[{"Temperature":20,"Duty":25},{"Temperature":90,"Duty":100}]},"Headers":[],"IncludeSilent":true}"#;
        fs::write(files.data.join("config.json"), saved).unwrap();
        let config = files.load_config();
        assert!(config.enabled && config.include_silent);
        files.save_config(&config).unwrap();
        assert_eq!(fs::read_to_string(files.data.join("config.json")).unwrap(), saved, "it can't go back to the last version");
        let low = BoardConfig { enabled: true, curve: FanCurve::new(&[(20, 0), (80, 10)]), ..BoardConfig::default() };
        files.save_config(&low).unwrap();
        assert_eq!(files.load_config().curve.to_string(), "20 °C 25%, 80 °C 25%, 90 °C 100%");
        fs::write(files.data.join("config.json"), "not json").unwrap();
        assert!(!files.load_config().enabled);
        fs::remove_dir_all(files.data.parent().unwrap()).unwrap();
        assert!(files.save_config(&config).is_err() && files.save_install(Path::new("a")).is_err());
        assert!(!files.data.parent().unwrap().exists(), "it made a folder anyone can change");
    }

    #[test]
    fn soltex_counts_as_gone_only_when_that_is_certain() {
        let Temporary(root, files) = &Temporary::new("installed");
        assert!(files.soltex_installed(), "nothing was saved");
        let app = root.join("Soltex.exe");
        files.save_install(&app).unwrap();
        assert!(!files.soltex_installed());
        fs::write(&app, "").unwrap();
        assert!(files.soltex_installed());
        let escaped = app.to_string_lossy().replace('\\', "\\\\");
        assert_eq!(fs::read_to_string(files.data.join("install.json")).unwrap(), format!(r#"{{"AppPath":"{escaped}"}}"#));
        for text in ["", "{", "{}", r#"{"AppPath":" "}"#, r#"{"AppPath":"\\\\?\\Volume{0}\\Soltex\\Soltex.exe"}"#] {
            fs::write(files.data.join("install.json"), text).unwrap();
            assert!(files.soltex_installed(), "{text}");
        }
    }

    #[test]
    fn the_log_stays_small() {
        let Temporary(_, files) = &Temporary::new("log");
        files.log("Started 2.0.0.");
        let path = files.data.join("helper.log");
        let line = fs::read_to_string(&path).unwrap();
        assert!(line.ends_with("Z  Started 2.0.0.\r\n") && line.len() == "2026-01-02 03:04:05Z  Started 2.0.0.\r\n".len(), "{line}");
        fs::write(&path, vec![b'x'; LOG_LIMIT as usize + 1]).unwrap();
        files.log("Next.");
        assert!(fs::metadata(&path).unwrap().len() < 100);
        assert!(files.data.join("helper.log.old").exists());
        fs::remove_dir_all(&files.data).unwrap();
        files.log("Nobody hears this.");
        assert!(!files.data.exists());
    }

    /// Runs as an ordinary user, who can't make Administrators the owner: the list is what is checked here.
    #[test]
    fn a_folder_gets_exactly_the_access_it_is_given() {
        let Temporary(root, _) = &Temporary::new("access");
        let folder = open_folder(root).unwrap();
        secure(&folder, "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)").unwrap();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let mut list = std::ptr::null_mut::<ACL>();
        // SAFETY: the list points into the descriptor, which is freed at the end.
        let entries = unsafe {
            let handle = HANDLE(folder.as_raw_handle());
            GetSecurityInfo(handle, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(&mut list), None, Some(&mut descriptor))
                .ok()
                .unwrap();
            let _memory = Local(descriptor.0);
            (*list).AceCount
        };
        assert_eq!(entries, 3, "something inherited is left");
        let owner = owner(&folder).unwrap();
        assert!(owner.starts_with("S-1-5-"));
        assert!(is_trusted_owner("S-1-5-18") && !is_trusted_owner("S-1-5-21-1-2-3-1001"));
    }

    /// Only an administrator (such as a build server) may do the whole thing; for anyone else it has to fail.
    #[test]
    fn a_settings_folder_the_helper_made_is_kept() {
        let Temporary(root, files) = &Temporary::new("protect");
        fs::write(files.data.join("config.json"), "{}").unwrap();
        let trusted = is_trusted_owner(&owner(&open_folder(&files.data).unwrap()).unwrap());
        // SAFETY: a plain call.
        if !unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool() {
            assert!(files.protect_data().is_err());
            assert!(files.data.join("config.json").exists());
            return;
        }
        files.protect_data().unwrap();
        assert_eq!(files.data.join("config.json").exists(), trusted, "only what an administrator made is kept");
        fs::write(files.data.join("config.json"), "{}").unwrap();
        files.protect_data().unwrap();
        assert!(files.data.join("config.json").exists());
        for folder in [&files.data, files.data.parent().unwrap()] {
            assert_eq!(owner(&open_folder(folder).unwrap()).unwrap(), "S-1-5-32-544");
        }
        // A link someone left in its place is removed, not followed.
        let elsewhere = root.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("keep.txt"), "").unwrap();
        fs::remove_dir_all(&files.data).unwrap();
        link(&files.data, &elsewhere);
        files.protect_data().unwrap();
        assert!(!is_link(&open_folder(&files.data).unwrap()).unwrap() && elsewhere.join("keep.txt").exists());
    }

    fn link(at: &Path, to: &Path) {
        let made = std::process::Command::new("cmd.exe").args(["/d", "/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(made.status.success());
    }

    #[test]
    fn the_real_access_lists_are_valid() {
        for sddl in [OWN_FOLDER, SHARED_FOLDER] {
            let text = wide(sddl);
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            // SAFETY: the text outlives the call, and the descriptor is freed once.
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(text.as_ptr()), SDDL_REVISION_1, &mut descriptor, None)
                    .unwrap();
            }
            drop(Local(descriptor.0));
        }
    }

    #[test]
    fn deleting_a_folder_never_follows_a_link() {
        let Temporary(root, files) = &Temporary::new("links");
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(elsewhere.join("inner")).unwrap();
        fs::write(elsewhere.join("keep.txt"), "").unwrap();
        fs::create_dir_all(files.data.join("folder")).unwrap();
        fs::write(files.data.join("folder").join("a.txt"), "").unwrap();
        let junction = files.data.join("link");
        link(&junction, &elsewhere);
        assert!(is_link(&open_folder(&junction).unwrap()).unwrap());
        remove_tree(&files.data).unwrap();
        assert!(!files.data.exists() && elsewhere.join("keep.txt").exists() && elsewhere.join("inner").exists());
        remove_tree(&files.data).unwrap(); // nothing left to do
    }
}
