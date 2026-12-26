//! Remote help through the RustDesk that is already on this PC. It is only ever read and started, never installed, changed
//! or stopped. Who may connect, and what they may do, stays between RustDesk and the people using it.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use soltex_win::paths;
use soltex_win::registry::{self, Hive};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::crypto::{hex, sha256_of};
use crate::outcome::{Cancel, Error, sentence};
use crate::paths::{file_name, plain_file};
use crate::signature::{self, Signature};

const PROGRAM: &str = "RustDesk.exe";

/// A copy of RustDesk as it was when it was found or chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RustDesk {
    path: PathBuf,
    sha256: String,
    signature: Signature,
}

/// The other person's RustDesk ID: letters, digits, hyphens and underscores.
#[derive(Clone, PartialEq, Eq)]
pub struct PeerId(String);

/// The ID stays out of logs.
impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PeerId(…)")
    }
}

impl PeerId {
    const SHORTEST: usize = 3;
    const LONGEST: usize = 64;

    /// Says what is wrong with it, for the hint under the field.
    pub fn new(text: &str) -> Result<Self, &'static str> {
        let id = text.trim();
        if !(Self::SHORTEST..=Self::LONGEST).contains(&id.chars().count()) {
            Err("Peer IDs must contain 3 to 64 characters.")
        } else if !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
            Err("Peer IDs may contain only ASCII letters, numbers, hyphens, and underscores.")
        } else if !id.contains(|c: char| c.is_ascii_alphanumeric()) {
            Err("Peer IDs must contain at least one letter or number.")
        } else {
            Ok(Self(id.to_owned()))
        }
    }
}

impl RustDesk {
    /// The installed one. Slow: call from a worker thread, as the whole program is read to check it.
    pub fn find() -> Option<Self> {
        candidates().iter().find_map(|path| Self::choose(path).ok())
    }

    /// The one the person picked. Slow: call from a worker thread.
    pub fn choose(path: &Path) -> Result<Self, Error> {
        if !file_name(path).eq_ignore_ascii_case(PROGRAM) {
            return Err(Error::problem("That file can't be used: only a program named RustDesk.exe can be."));
        }
        let look = || {
            let path = plain_file(path)?;
            let (file, sha256) = open(&path)?;
            let signature = signature::verify(&path, &file);
            Ok(Self { path, sha256, signature })
        };
        look().map_err(|error: io::Error| Error::Problem(format!("That file can't be used: {}", sentence(&error))))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Only a trusted copy is ever started.
    pub fn trusted(&self) -> bool {
        self.signature.trusted()
    }

    /// Path, fingerprint and signature, one a line.
    pub fn technical(&self) -> String {
        format!("Path: {}\nSHA-256: {}\nSignature: {}", self.path.display(), self.sha256, self.signature.text())
    }

    /// Checks again that it is still the same trusted program, and keeps it that way until it runs.
    pub(crate) fn start(&self, peer: Option<&PeerId>, starter: &dyn Starter) -> Result<(), Error> {
        let changed = || Error::problem("RustDesk changed since it was checked, so it was not started. Choose it again.");
        let path = plain_file(&self.path).map_err(|_| changed())?;
        let (held, sha256) = open(&path).map_err(|_| changed())?;
        if sha256 != self.sha256 {
            return Err(changed());
        }
        if !signature::verify(&path, &held).trusted() {
            return Err(Error::problem("RustDesk did not open: its digital signature did not check out."));
        }
        let arguments = peer.map(|peer| ["--connect", &peer.0]);
        let started = starter.start(&path, arguments.as_ref().map_or(&[], |arguments| arguments.as_slice()));
        started.map_err(|error| Error::Problem(format!("RustDesk did not open: {}", sentence(&error))))
    }
}

/// What the page says about it: a headline and a line below.
pub fn remote_help_status(found: Option<&RustDesk>) -> (&'static str, String) {
    match found {
        None => ("RustDesk is not installed", "Install RustDesk from rustdesk.com, then choose it here.".into()),
        Some(copy) if copy.trusted() => ("Ready to use RustDesk", format!("Found at {}", copy.path.display())),
        Some(_) => (
            "This RustDesk copy could not be trusted",
            "Its digital signature did not check out, so it will not be started. Reinstall RustDesk from rustdesk.com.".into(),
        ),
    }
}

fn candidates() -> Vec<PathBuf> {
    // The folder for 32-bit programs, where older versions were installed.
    let older = registry::read_text(Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows\CurrentVersion", "ProgramFilesDir (x86)");
    let folders = paths::program_files().into_iter().chain(older.map(PathBuf::from));
    folders.map(|folder| folder.join("RustDesk").join(PROGRAM)).collect()
}

/// Nobody can write to it or replace it while the file is held.
fn open(path: &Path) -> io::Result<(File, String)> {
    let mut file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(path)?;
    let sha256 = hex(&sha256_of(&mut file, &Cancel::new())?);
    Ok((file, sha256))
}

pub(crate) trait Starter: Send + Sync {
    fn start(&self, program: &Path, arguments: &[&str]) -> io::Result<()>;
}

pub(crate) struct Windows;

impl Starter for Windows {
    fn start(&self, program: &Path, arguments: &[&str]) -> io::Result<()> {
        let mut command = Command::new(program);
        command.args(arguments).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(folder) = program.parent() {
            command.current_dir(folder);
        }
        // It goes on by itself; letting go of the handle doesn't end it.
        command.spawn().map(drop)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::testing::Folder;

    /// Writes down what would have been started.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub(crate) started: Mutex<Vec<(PathBuf, Vec<String>)>>,
        pub(crate) fails: bool,
    }

    impl Starter for Fake {
        fn start(&self, program: &Path, arguments: &[&str]) -> io::Result<()> {
            // Nobody may be able to swap it at this moment.
            assert!(OpenOptions::new().write(true).open(program).is_err() && std::fs::remove_file(program).is_err());
            if self.fails {
                return Err(io::Error::from_raw_os_error(5));
            }
            self.started.lock().unwrap().push((program.to_owned(), arguments.iter().map(|a| (*a).to_owned()).collect()));
            Ok(())
        }
    }

    /// Something signed that carries the right name. It is never run.
    pub(crate) fn signed(folder: &Folder) -> PathBuf {
        let path = folder.0.join("rustdesk.exe");
        std::fs::copy(soltex_win::paths::windows().join("explorer.exe"), &path).unwrap();
        path
    }

    #[test]
    fn peer_ids() {
        for id in ["123", "123456789", "a-b_c", " 12345 ", &"9".repeat(64)] {
            assert_eq!(PeerId::new(id).unwrap().0, id.trim());
        }
        for id in [
            "",
            "12",
            "  1  ",
            &"9".repeat(65),
            "1234 5678",
            "--connect x",
            "123;calc",
            "\"123\"",
            "123\n456",
            "١٢٣٤",
            "---",
            "a/b",
            "id@server",
        ] {
            assert!(PeerId::new(id).is_err(), "{id}");
        }
        assert!(!format!("{:?}", PeerId::new("123456789").unwrap()).contains('1'));
    }

    #[test]
    fn only_a_file_with_the_right_name_is_taken() {
        let folder = Folder::new();
        let other = folder.write("other.exe", b"MZ");
        assert!(RustDesk::choose(&other).unwrap_err().to_string().contains("RustDesk.exe"));
        let missing = RustDesk::choose(&folder.0.join("RustDesk.exe")).unwrap_err();
        assert_eq!(missing.to_string(), "That file can't be used: The file or folder isn't there any more.");
        std::fs::create_dir(folder.0.join("RustDesk.exe")).unwrap();
        assert!(RustDesk::choose(&folder.0.join("RustDesk.exe")).is_err());
    }

    #[test]
    fn an_unsigned_copy_is_shown_but_never_started() {
        let folder = Folder::new();
        let copy = RustDesk::choose(&folder.write("RustDesk.exe", b"MZ")).unwrap();
        assert!(!copy.trusted());
        assert_eq!(remote_help_status(Some(&copy)).0, "This RustDesk copy could not be trusted");
        let fake = Fake::default();
        assert!(copy.start(None, &fake).unwrap_err().to_string().contains("signature"));
        assert!(fake.started.lock().unwrap().is_empty());
    }

    #[test]
    fn a_trusted_copy_gets_exactly_these_arguments() {
        let folder = Folder::new();
        let path = signed(&folder);
        let copy = RustDesk::choose(&path).unwrap();
        assert_eq!(remote_help_status(Some(&copy)), ("Ready to use RustDesk", format!("Found at {}", path.display())));
        assert!(copy.technical().contains("Signature: Trusted"));
        let fake = Fake::default();
        copy.start(None, &fake).unwrap();
        copy.start(Some(&PeerId::new(" 123456789 ").unwrap()), &fake).unwrap();
        let expected = [(path.clone(), vec![]), (path, vec!["--connect".to_owned(), "123456789".to_owned()])];
        assert_eq!(*fake.started.lock().unwrap(), expected);
        let refused = copy.start(None, &Fake { fails: true, ..Default::default() }).unwrap_err();
        assert_eq!(refused.to_string(), "RustDesk did not open: Windows denied access.");
    }

    #[test]
    fn a_copy_that_changed_is_not_started() {
        let folder = Folder::new();
        let path = signed(&folder);
        let copy = RustDesk::choose(&path).unwrap();
        let fake = Fake::default();
        // Another program, signed as well.
        let mut content = std::fs::read(&path).unwrap();
        content.push(0);
        std::fs::write(&path, content).unwrap();
        assert!(copy.start(None, &fake).unwrap_err().to_string().contains("changed since it was checked"));
        std::fs::remove_file(&path).unwrap();
        assert!(copy.start(None, &fake).unwrap_err().to_string().contains("changed since it was checked"));
        assert!(fake.started.lock().unwrap().is_empty());
    }

    #[test]
    fn looks_only_where_programs_are_installed() {
        let candidates = candidates();
        assert!(!candidates.is_empty() && candidates.len() <= 2);
        assert!(candidates.iter().all(|path| path.is_absolute() && path.ends_with(r"RustDesk\RustDesk.exe")));
        assert_eq!(remote_help_status(None).0, "RustDesk is not installed");
    }

    /// Only looks at it: `cargo test -p soltex-system -- --ignored --nocapture real_`
    #[test]
    #[ignore = "reads the RustDesk on this PC"]
    fn real_rustdesk() {
        let started = std::time::Instant::now();
        let found = RustDesk::find();
        println!("{:?} in {:?}", remote_help_status(found.as_ref()), started.elapsed());
        println!("{}", found.map_or(String::new(), |copy| copy.signature.text()));
    }
}
