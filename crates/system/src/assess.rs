//! Asks the antivirus on this PC, whichever it is, about one file.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use soltex_win::wide;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::Antimalware::{
    AMSI_RESULT_BLOCKED_BY_ADMIN_END, AMSI_RESULT_BLOCKED_BY_ADMIN_START, AMSI_RESULT_DETECTED, AmsiInitialize, AmsiScanBuffer,
    AmsiUninitialize, HAMSICONTEXT,
};
use windows::core::{PCWSTR, w};

use crate::crypto::{hex, sha256_of};
use crate::outcome::{Cancel, Severity, is_infected, sentence};
use crate::paths::{file_name, plain_file};
use crate::store::Store;

/// Larger files aren't handed over in memory.
const LARGEST: u64 = 16 * 1024 * 1024;

/// Files that run, or make something run.
const RISKY: [&str; 20] = [
    "appx", "bat", "cmd", "com", "dll", "exe", "hta", "js", "jse", "lnk", "msi", "msix", "msp", "ps1", "reg", "scr", "sys", "url", "vbs",
    "wsf",
];
/// What else is worth a look in the imports folder.
const IMPORTED: [&str; 3] = ["json", "preset", "zip"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Clean,
    /// On the list of files allowed earlier.
    Allowed,
    ReviewRecommended,
    BlockedByPolicy,
    Malware,
    /// The antivirus couldn't be asked.
    Unavailable,
    Error,
}

impl Verdict {
    /// Fits after a file name: "setup.exe: no threat found".
    pub fn text(self) -> &'static str {
        match self {
            Self::Clean => "no threat found",
            Self::Allowed => "allowed by your earlier choice",
            Self::ReviewRecommended => "worth a second look before you open it",
            Self::BlockedByPolicy => "blocked by a policy on this PC",
            Self::Malware => "Microsoft Defender identified a threat",
            Self::Unavailable => "could not be checked right now",
            Self::Error => "the check failed",
        }
    }

    /// Its name in the activity log.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Clean => "Clean",
            Self::Allowed => "Allowed",
            Self::ReviewRecommended => "ReviewRecommended",
            Self::BlockedByPolicy => "BlockedByPolicy",
            Self::Malware => "Malware",
            Self::Unavailable => "Unavailable",
            Self::Error => "Error",
        }
    }

    pub(crate) fn severity(self) -> Severity {
        match self {
            Self::Malware | Self::BlockedByPolicy => Severity::Critical,
            Self::ReviewRecommended => Severity::Caution,
            _ => Severity::Information,
        }
    }
}

/// What a check of one file found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCheck {
    pub path: PathBuf,
    pub verdict: Verdict,
    /// The verdict in a full sentence.
    pub detail: String,
}

impl FileCheck {
    pub fn name(&self) -> String {
        file_name(&self.path)
    }

    /// A threat, or against a policy: offer to move it to quarantine.
    pub fn should_block(&self) -> bool {
        self.verdict.severity() == Severity::Critical
    }
}

/// Files the person allowed, by their contents.
#[derive(Default, Deserialize)]
pub(crate) struct AllowList {
    entries: Vec<AllowedFile>,
}

#[derive(Deserialize)]
struct AllowedFile {
    sha256: String,
}

pub(crate) trait Scanner: Send + Sync {
    /// `None` when there is nobody to ask.
    fn scan(&self, content: &[u8], name: &str) -> Option<Verdict>;
}

/// The antivirus Windows hands programs over to (AMSI).
pub(crate) struct Antivirus;

struct Session(HAMSICONTEXT);

impl Drop for Session {
    fn drop(&mut self) {
        unsafe { AmsiUninitialize(self.0) };
    }
}

impl Scanner for Antivirus {
    fn scan(&self, content: &[u8], name: &str) -> Option<Verdict> {
        // Checks are rare, so the antivirus isn't kept loaded between them.
        let session = Session(unsafe { AmsiInitialize(w!("Soltex.Security")) }.ok()?);
        let name = wide(name);
        let length = u32::try_from(content.len()).ok()?;
        let result = unsafe { AmsiScanBuffer(session.0, content.as_ptr().cast(), length, PCWSTR(name.as_ptr()), None) };
        Some(match result {
            Err(_) => Verdict::Error,
            Ok(result) => verdict(result.0),
        })
    }
}

fn verdict(result: i32) -> Verdict {
    if result >= AMSI_RESULT_DETECTED.0 {
        Verdict::Malware
    } else if (AMSI_RESULT_BLOCKED_BY_ADMIN_START.0..=AMSI_RESULT_BLOCKED_BY_ADMIN_END.0).contains(&result) {
        Verdict::BlockedByPolicy
    } else {
        Verdict::Clean
    }
}

fn explain(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Clean => "The installed antimalware provider did not detect malicious content.",
        Verdict::Allowed => "You allowed this exact file earlier.",
        Verdict::ReviewRecommended => "No threat was found, but this kind of file can run programs. Open it only if you trust its source.",
        Verdict::BlockedByPolicy => "Windows policy blocked this content.",
        Verdict::Malware => "The installed antimalware provider classified this content as malware.",
        Verdict::Unavailable => "The antivirus on this PC could not be asked.",
        Verdict::Error => "The antivirus on this PC could not check the file.",
    }
}

fn has_extension(path: &Path, list: &[&str]) -> bool {
    path.extension().is_some_and(|extension| list.iter().any(|known| extension.eq_ignore_ascii_case(known)))
}

/// Whether a file that turns up in the imports folder is checked.
pub(crate) fn worth_checking(path: &Path) -> bool {
    has_extension(path, &RISKY) || has_extension(path, &IMPORTED)
}

/// Fails when the file can't be read, for example while something still writes to it.
pub(crate) fn assess(path: &Path, scanner: &dyn Scanner, allowed: &Store<AllowList>, cancel: &Cancel) -> io::Result<FileCheck> {
    let path = plain_file(path)?;
    let found = match look(&path, scanner, allowed, cancel) {
        // Windows lets nobody read a file its antivirus has already condemned.
        Err(error) if is_infected(&error) => (Verdict::Malware, sentence(&error)),
        found => found?,
    };
    Ok(FileCheck { path, verdict: found.0, detail: found.1 })
}

fn look(path: &Path, scanner: &dyn Scanner, allowed: &Store<AllowList>, cancel: &Cancel) -> io::Result<(Verdict, String)> {
    let mut file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(path)?;
    let known = |verdict| Ok((verdict, explain(verdict).to_owned()));
    if is_allowed(&mut file, allowed, cancel)? {
        return known(Verdict::Allowed);
    }
    if file.metadata()?.len() > LARGEST {
        return Ok((Verdict::ReviewRecommended, "The file is too large for a quick check. Scan it with Microsoft Defender first.".into()));
    }
    let mut content = Vec::new();
    file.take(LARGEST).read_to_end(&mut content)?;
    cancel.check()?;
    // The antivirus refuses to look at nothing.
    let verdict = if content.is_empty() { Some(Verdict::Clean) } else { scanner.scan(&content, &file_name(path)) };
    known(match verdict {
        Some(Verdict::Clean) if has_extension(path, &RISKY) => Verdict::ReviewRecommended,
        Some(verdict) => verdict,
        None => Verdict::Unavailable,
    })
}

/// A damaged list allows nothing, and the file is checked like any other.
fn is_allowed(file: &mut File, allowed: &Store<AllowList>, cancel: &Cancel) -> io::Result<bool> {
    let entries = allowed.load().unwrap_or_default().entries;
    if entries.is_empty() {
        return Ok(false);
    }
    let sha256 = hex(&sha256_of(&mut *file, cancel)?);
    file.seek(SeekFrom::Start(0))?;
    Ok(entries.iter().any(|entry| entry.sha256 == sha256))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crypto::sha256;
    use crate::store::tests::{fixed_key, sealed};
    use crate::testing::Folder;

    /// Calls everything that contains "bad" malware.
    pub(crate) struct Fake;

    impl Scanner for Fake {
        fn scan(&self, content: &[u8], name: &str) -> Option<Verdict> {
            assert!(!content.is_empty() && !name.contains(['\\', '/']));
            if name.starts_with("nobody") {
                return None;
            }
            Some(if content.windows(3).any(|part| part == b"bad") { Verdict::Malware } else { Verdict::Clean })
        }
    }

    pub(crate) fn allow_list(folder: &Folder) -> Store<AllowList> {
        Store::new(&folder.0, "allow-list", fixed_key(&folder.0))
    }

    fn check(folder: &Folder, name: &str, content: &[u8]) -> FileCheck {
        assess(&folder.write(name, content), &Fake, &allow_list(folder), &Cancel::new()).unwrap()
    }

    #[test]
    fn verdicts() {
        let folder = Folder::new();
        for (name, content, verdict, block) in [
            ("a.txt", b"good".as_slice(), Verdict::Clean, false),
            ("a.txt", b"", Verdict::Clean, false),
            ("a.EXE", b"good", Verdict::ReviewRecommended, false),
            ("a.exe", b"", Verdict::ReviewRecommended, false),
            ("a.exe", b"a bad one", Verdict::Malware, true),
            ("nobody.txt", b"good", Verdict::Unavailable, false),
        ] {
            let check = check(&folder, name, content);
            assert_eq!((check.verdict, check.should_block(), check.name()), (verdict, block, name.to_owned()));
            assert!(check.detail.ends_with('.'));
        }
    }

    #[test]
    fn large_files_are_left_to_defender() {
        let folder = Folder::new();
        let path = folder.write("a.zip", b"bad");
        File::options().write(true).open(&path).unwrap().set_len(LARGEST + 1).unwrap();
        let check = assess(&path, &Fake, &allow_list(&folder), &Cancel::new()).unwrap();
        assert_eq!(check.verdict, Verdict::ReviewRecommended);
        assert!(check.detail.contains("too large"));
    }

    #[test]
    fn a_file_allowed_earlier_stays_allowed() {
        let folder = Folder::new();
        let sha256 = hex(&sha256(b"a bad one").unwrap());
        let list =
            format!(r#"{{"entries":[{{"sha256":"{sha256}","displayName":"x","reason":"y","addedAtUtc":"2026-11-13T12:00:00+00:00"}}]}}"#);
        folder.write("allow-list.json", &sealed(&folder.0, "allow-list", list.as_bytes()));
        assert_eq!(check(&folder, "a.exe", b"a bad one").verdict, Verdict::Allowed);
        assert_eq!(check(&folder, "a.exe", b"another bad one").verdict, Verdict::Malware);
        assert_eq!(check(&folder, "a.txt", b"good").verdict, Verdict::Clean);
        // A list changed by hand allows nothing, and doesn't stop the check.
        folder.write("allow-list.json", list.as_bytes());
        assert_eq!(check(&folder, "a.exe", b"a bad one").verdict, Verdict::Malware);
    }

    #[test]
    fn a_file_still_being_written_is_not_judged() {
        let folder = Folder::new();
        let path = folder.write("a.zip", b"half");
        let writing = File::options().append(true).open(&path).unwrap();
        let error = assess(&path, &Fake, &allow_list(&folder), &Cancel::new()).unwrap_err();
        assert!(crate::outcome::is_in_use(&error));
        drop(writing);
        assert!(assess(&path, &Fake, &allow_list(&folder), &Cancel::new()).is_ok());
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(assess(&path, &Fake, &allow_list(&folder), &cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn numbers_of_the_antivirus() {
        for (number, expected) in [
            (0, Verdict::Clean),
            (1, Verdict::Clean),
            (0x3fff, Verdict::Clean),
            (0x4000, Verdict::BlockedByPolicy),
            (0x4fff, Verdict::BlockedByPolicy),
            (0x5000, Verdict::Clean),
            (0x8000, Verdict::Malware),
            (0x8fff, Verdict::Malware),
        ] {
            assert_eq!(verdict(number), expected);
        }
    }

    #[test]
    fn what_is_checked_on_import() {
        for name in ["a.exe", "A.PS1", "b.zip", "c.preset", "d.JSON", "e.x.lnk"] {
            assert!(worth_checking(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "exe", "a.png", "a.exe.part", ""] {
            assert!(!worth_checking(Path::new(name)), "{name}");
        }
    }

    /// Read by hand: `cargo test -p soltex-system -- --ignored --nocapture real_`
    #[test]
    #[ignore = "asks this PC's antivirus"]
    fn real_antivirus() {
        let started = std::time::Instant::now();
        println!("plain text: {:?} in {:?}", Antivirus.scan(b"hello there", "a.txt"), started.elapsed());
        println!("nothing: {:?}", Antivirus.scan(b"", "a.txt"));
        // Microsoft's own harmless test text for this interface.
        let sample = ["AMSI Test Sample: ", "7e72c3ce-861b-4339-8740-0ac1484c1386"].concat();
        println!("test sample: {:?}", Antivirus.scan(sample.as_bytes(), "a.txt"));
    }
}
