//! The record of what the security tools did: one line of JSON each, chained and signed, so a line that is changed or
//! taken out shows. File paths are only kept as signed hashes.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf, absolute};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use soltex_win::files;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::crypto::{hex, hmac, random};
use crate::outcome::{Severity, is_in_use};
use crate::stamp;
use crate::store::Key;

/// The full log becomes `events.jsonl.1`, and a new one starts.
const FULL: u64 = 4 * 1024 * 1024;
/// More than the longest line can be.
const TAIL: u64 = 64 * 1024;

pub(crate) struct Audit {
    path: PathBuf,
    key: Arc<Key>,
    turn: Mutex<()>,
}

/// What a line is about.
pub(crate) struct Record<'a> {
    /// Never shown, so these stay the way older lines have them: `quarantine.add`.
    pub kind: &'a str,
    pub severity: Severity,
    pub message: &'a str,
    pub path: Option<&'a Path>,
    pub detail: &'a str,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    id: String,
    timestamp_utc: String,
    event_type: String,
    severity: u8,
    message: String,
    path_hash: Option<String>,
    detail: Option<String>,
    previous_hash: String,
    entry_hash: String,
}

impl Line {
    fn sign(&self, key: &[u8]) -> io::Result<String> {
        let severity = ["Information", "Warning", "Critical"].get(usize::from(self.severity)).copied().unwrap_or_default();
        let signed = [
            &self.id,
            &self.timestamp_utc,
            &self.event_type,
            severity,
            &self.message,
            self.path_hash.as_deref().unwrap_or_default(),
            self.detail.as_deref().unwrap_or_default(),
            &self.previous_hash,
        ];
        Ok(hex(&hmac(key, &[signed.join("\n").as_bytes()])?))
    }
}

impl Audit {
    pub(crate) fn new(path: PathBuf, key: Arc<Key>) -> Self {
        Self { path, key, turn: Mutex::default() }
    }

    pub(crate) fn add(&self, record: &Record) -> io::Result<()> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let key = self.key.get()?;
        if std::fs::metadata(&self.path).is_ok_and(|file| file.file_size() >= FULL) {
            files::replace(&self.path, &self.path.with_extension("jsonl.1"))?;
        }
        let mut file = self.open()?;
        let previous_hash = last_hash(&mut file)?;
        let path_hash = match record.path {
            Some(path) => Some(hex(&hmac(&key, &[absolute(path)?.to_string_lossy().as_bytes()])?)),
            None => None,
        };
        let mut line = Line {
            id: new_id()?,
            timestamp_utc: stamp::format(SystemTime::now()),
            event_type: record.kind.to_owned(),
            severity: record.severity as u8,
            message: one_line(record.message, 500),
            path_hash,
            detail: Some(one_line(record.detail, 1_000)),
            previous_hash,
            entry_hash: String::new(),
        };
        line.entry_hash = line.sign(&key)?;
        let mut text = serde_json::to_vec(&line)?;
        text.extend_from_slice(b"\r\n");
        file.write_all(&text)
    }

    /// Alone: two writers at once would both continue from the same line.
    fn open(&self) -> io::Result<File> {
        let mut tries = 0;
        loop {
            let opened =
                OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(FILE_SHARE_READ.0).open(&self.path);
            match opened {
                Err(error) if is_in_use(&error) && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(25));
                }
                opened => return opened,
            }
        }
    }
}

/// The hash of the last line, leaving the file positioned after it. Half a line, from a PC that lost power while writing,
/// is taken out first.
fn last_hash(file: &mut File) -> io::Result<String> {
    let length = file.seek(SeekFrom::End(0))?;
    let start = length.saturating_sub(TAIL);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    let whole = tail.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    let hash = |line: &[u8]| {
        let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        serde_json::from_slice::<Line>(line).ok().map(|line| line.entry_hash)
    };
    if whole < tail.len() {
        if let Some(hash) = hash(&tail[whole..]) {
            // Whole after all, only its line break is missing.
            file.write_all(b"\r\n")?;
            return Ok(hash);
        }
        if whole > 0 || start == 0 {
            file.set_len(start + whole as u64)?;
            file.seek(SeekFrom::End(0))?;
        } else {
            file.write_all(b"\r\n")?;
        }
    }
    // A damaged line breaks the chain there, which is how it shows.
    let last = tail[..whole].split(|byte| *byte == b'\n').rfind(|line| !line.trim_ascii().is_empty());
    Ok(last.and_then(hash).unwrap_or_default())
}

fn one_line(text: &str, limit: usize) -> String {
    text.chars().map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c }).take(limit).collect()
}

/// A random (version 4) UUID.
pub(crate) fn new_id() -> io::Result<String> {
    let mut id = random::<16>()?;
    id[6] = id[6] & 0x0f | 0x40;
    id[8] = id[8] & 0x3f | 0x80;
    let text = hex(&id).to_lowercase();
    Ok([&text[..8], &text[8..12], &text[12..16], &text[16..20], &text[20..]].join("-"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use super::*;
    use crate::store::tests::fixed_key;
    use crate::testing::Folder;

    /// How many lines there are, or the first one that isn't as it was signed.
    fn verify(path: &Path, key: &[u8]) -> Result<usize, usize> {
        let text = fs::read(path).unwrap();
        let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
        let mut previous = String::new();
        let mut count = 0;
        for line in text.split(|byte| *byte == b'\n').filter(|line| !line.trim_ascii().is_empty()) {
            let line: Line = serde_json::from_slice(line).map_err(|_| count)?;
            // Older lines leave out zeros at the end of a time that are part of what was signed.
            let time = stamp::parse(&line.timestamp_utc).map(stamp::format).ok_or(count)?;
            let line = Line { timestamp_utc: time, ..line };
            if line.previous_hash != previous || line.sign(key).map_err(|_| count)? != line.entry_hash {
                return Err(count);
            }
            previous = line.entry_hash;
            count += 1;
        }
        Ok(count)
    }

    fn audit(folder: &Folder) -> Audit {
        Audit::new(folder.0.join("events.jsonl"), fixed_key(&folder.0))
    }

    fn note(audit: &Audit, message: &str) {
        let path = Some(Path::new(r"C:\private\name.exe"));
        audit.add(&Record { kind: "test", severity: Severity::Caution, message, path, detail: "one\r\ntwo" }).unwrap();
    }

    pub(crate) fn kinds(path: &Path) -> Vec<(String, u8, String)> {
        let text = fs::read_to_string(path).unwrap_or_default();
        let lines = text.lines().map(|line| serde_json::from_str::<Line>(line).unwrap());
        lines.map(|line| (line.event_type, line.severity, line.message)).collect()
    }

    #[test]
    fn lines_are_chained_and_hold_no_path() {
        let folder = Folder::new();
        let audit = audit(&folder);
        for message in ["first", "second", "third"] {
            note(&audit, message);
        }
        assert_eq!(verify(&audit.path, &[7; 32]), Ok(3));
        let text = fs::read_to_string(&audit.path).unwrap();
        assert!(!text.contains("private") && !text.contains("name.exe") && text.contains("one  two") && text.ends_with("\r\n"));
        assert_eq!(kinds(&audit.path)[0], ("test".into(), 1, "first".into()));

        fs::write(&audit.path, text.replace("second", "other")).unwrap();
        assert_eq!(verify(&audit.path, &[7; 32]), Err(1));
        let without: String = text.split_inclusive('\n').enumerate().filter(|(i, _)| *i != 1).map(|(_, line)| line).collect();
        fs::write(&audit.path, without).unwrap();
        assert_eq!(verify(&audit.path, &[7; 32]), Err(1));
        assert_eq!(verify(&audit.path, &[8; 32]), Err(0));
    }

    #[test]
    fn a_line_looks_the_way_it_always_did() {
        let line = Line {
            id: "3f2504e0-4f89-41d3-9a0c-0305e82c3301".into(),
            timestamp_utc: "2026-11-13T12:00:00.5000000+00:00".into(),
            event_type: "quarantine.add".into(),
            severity: 2,
            message: "A file was moved into quarantine.".into(),
            path_hash: None,
            detail: Some("x".into()),
            previous_hash: String::new(),
            entry_hash: "AB".into(),
        };
        assert_eq!(
            serde_json::to_string(&line).unwrap(),
            r#"{"id":"3f2504e0-4f89-41d3-9a0c-0305e82c3301","timestampUtc":"2026-11-13T12:00:00.5000000+00:00","eventType":"quarantine.add","severity":2,"message":"A file was moved into quarantine.","pathHash":null,"detail":"x","previousHash":"","entryHash":"AB"}"#
        );
        let signed = "3f2504e0-4f89-41d3-9a0c-0305e82c3301\n2026-11-13T12:00:00.5000000+00:00\nquarantine.add\nCritical\nA file was moved into quarantine.\n\nx\n";
        assert_eq!(line.sign(&[7; 32]).unwrap(), hex(&hmac(&[7; 32], &[signed.as_bytes()]).unwrap()));
    }

    #[test]
    fn continues_a_log_that_starts_with_a_byte_order_mark() {
        let folder = Folder::new();
        let audit = audit(&folder);
        note(&audit, "first");
        let mut text = b"\xef\xbb\xbf".to_vec();
        text.extend(fs::read(&audit.path).unwrap());
        fs::write(&audit.path, text).unwrap();
        note(&audit, "second");
        assert_eq!(verify(&audit.path, &[7; 32]), Ok(2));
    }

    #[test]
    fn half_a_line_does_not_end_the_log() {
        let folder = Folder::new();
        let audit = audit(&folder);
        note(&audit, "first");
        note(&audit, "second");
        let text = fs::read(&audit.path).unwrap();
        for cut in [text.len() - 2, text.len() - 20] {
            fs::write(&audit.path, &text[..cut]).unwrap();
            note(&audit, "third");
            assert_eq!(verify(&audit.path, &[7; 32]), Ok(if cut == text.len() - 2 { 3 } else { 2 }));
        }
        fs::write(&audit.path, b"{\"id").unwrap();
        note(&audit, "again");
        assert_eq!(verify(&audit.path, &[7; 32]), Ok(1));
        // A whole line of rubbish stays, and the check finds it.
        fs::write(&audit.path, b"rubbish\r\n").unwrap();
        note(&audit, "after");
        assert_eq!(verify(&audit.path, &[7; 32]), Err(0));
    }

    #[test]
    fn a_full_log_makes_room() {
        let folder = Folder::new();
        let audit = audit(&folder);
        note(&audit, "first");
        OpenOptions::new().write(true).open(&audit.path).unwrap().set_len(FULL).unwrap();
        note(&audit, "second");
        assert_eq!(verify(&audit.path, &[7; 32]), Ok(1));
        assert_eq!(fs::metadata(folder.0.join("events.jsonl.1")).unwrap().len(), FULL);
    }

    #[test]
    fn several_threads_make_one_chain() {
        let folder = Folder::new();
        let audits = [audit(&folder), audit(&folder)];
        std::thread::scope(|scope| {
            for audit in &audits {
                scope.spawn(move || (0..10).for_each(|_| note(audit, "x")));
            }
        });
        assert_eq!(verify(&audits[0].path, &[7; 32]), Ok(20));
    }

    #[test]
    fn long_texts_are_cut() {
        let folder = Folder::new();
        let audit = audit(&folder);
        note(&audit, &"ä".repeat(600));
        assert_eq!(kinds(&audit.path)[0].2.chars().count(), 500);
        let id = new_id().unwrap();
        assert!(id.len() == 36 && &id[14..15] == "4" && matches!(&id[19..20], "8" | "9" | "a" | "b"));
    }

    /// Checked by hand with a copy of this PC's own log: set `SOLTEX_SECURITY` to a folder holding `events.jsonl` and `state`.
    #[test]
    #[ignore = "needs a copy of a real log"]
    fn real_log() {
        let folder = PathBuf::from(std::env::var_os("SOLTEX_SECURITY").unwrap());
        let key = Key::new(&folder.join("state")).get().unwrap();
        let before = verify(&folder.join("events.jsonl"), &key);
        println!("lines: {before:?}");
        note(&Audit::new(folder.join("events.jsonl"), Key::new(&folder.join("state"))), "one more");
        assert_eq!(verify(&folder.join("events.jsonl"), &key), before.map(|lines| lines + 1));
    }
}
