//! The change journal: one JSON record per line, only ever added to.
//!
//! Every record is on disk before the caller goes on, so a crash leaves at worst an intent without a completion, which
//! the engines settle on the next start. Lines that aren't a record (a write cut short, for example) are skipped. The
//! file is shared with other programs, so the app reading it never breaks the administrator helper's write.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use soltex_win::files;
use windows::core::GUID;

use crate::timestamp;
use crate::value::RegistryValue;

/// What one record says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JournalKind {
    /// Written before the change; every other kind settles it.
    Intent,
    Applied,
    Failed,
    RolledBack,
    Undone,
    UndoSkipped,
    /// The app stopped during the change, and the change had taken effect.
    Recovered,
    /// The app stopped before the change took effect.
    Abandoned,
    /// The user kept a value that was changed since.
    Kept,
}

/// Joins the records of one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OperationId(GUID);

impl OperationId {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self(GUID::new()?))
    }
}

impl fmt::Display for OperationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format!("{:?}", self.0).to_ascii_lowercase())
    }
}

impl Serialize for OperationId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for OperationId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        GUID::try_from(text.as_str()).map(Self).map_err(|_| de::Error::custom("not an id"))
    }
}

/// One fact about one value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct JournalRecord {
    pub kind: JournalKind,
    pub operation_id: OperationId,
    pub setting_id: String,
    pub path: String,
    pub name: String,
    pub before: RegistryValue,
    pub after: RegistryValue,
    #[serde(with = "timestamp")]
    pub at: SystemTime,
    #[serde(default)]
    pub note: Option<String>,
}

type Key<'a> = (&'a str, &'a str, &'a str);

impl JournalRecord {
    /// The value this record is about.
    pub(crate) fn key(&self) -> Key<'_> {
        (&self.setting_id, &self.path, &self.name)
    }

    /// The same change with another outcome.
    pub(crate) fn settled(&self, kind: JournalKind, at: SystemTime, note: Option<&str>) -> Self {
        Self { kind, at, note: note.map(str::to_owned), ..self.clone() }
    }
}

const COMPACT_ABOVE: usize = 4000;
const KEEP_AFTER_COMPACTION: usize = 2000;
const LOCK_BUDGET: Duration = Duration::from_secs(2);

pub struct ChangeJournal {
    path: PathBuf,
    skipped: usize,
    records: Mutex<Vec<JournalRecord>>,
}

impl ChangeJournal {
    /// Reads the journal at `path`; a file that isn't there is an empty journal.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let bytes = match retry(|| fs::read(&path)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let (records, skipped) = parse(&bytes);
        Ok(Self { path, skipped, records: Mutex::new(records) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lines that could not be read.
    pub fn skipped_lines(&self) -> usize {
        self.skipped
    }

    pub fn records(&self) -> Vec<JournalRecord> {
        self.lock().clone()
    }

    pub(crate) fn read<T>(&self, read: impl FnOnce(&[JournalRecord]) -> T) -> T {
        read(&self.lock())
    }

    /// Adds a record. It is on disk when this returns.
    pub fn append(&self, record: JournalRecord) -> io::Result<()> {
        let mut records = self.lock();
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder)?;
        }
        let line = line(&record)?;
        retry(|| {
            let mut file = OpenOptions::new().read(true).append(true).create(true).open(&self.path)?;
            // A write that was cut short left half a line; this record must not be glued to it.
            let bytes = if ends_mid_line(&mut file)? { [b"\r\n", line.as_slice()].concat() } else { line.clone() };
            file.write_all(&bytes)?;
            file.sync_all()
        })?;
        records.push(record);
        if records.len() > COMPACT_ABOVE {
            let kept = compacted(&records);
            // The record is safe either way; a journal that could not be shortened now is shortened later.
            if self.replace(&kept).is_ok() {
                *records = kept;
            }
        }
        Ok(())
    }

    /// Starts an empty journal from the lines of an earlier one, in one durable step. Does nothing when this journal
    /// already has a file. Returns how many records came over.
    pub fn import(&self, earlier: &[u8]) -> io::Result<usize> {
        let mut records = self.lock();
        if !records.is_empty() || self.path.exists() {
            return Ok(0);
        }
        let (mut carried, _) = parse(earlier);
        let count = carried.len();
        if count == 0 {
            return Ok(0);
        }
        if count > COMPACT_ABOVE {
            carried = compacted(&carried);
        }
        self.replace(&carried)?;
        *records = carried;
        Ok(count)
    }

    fn replace(&self, records: &[JournalRecord]) -> io::Result<()> {
        let lines: Vec<Vec<u8>> = records.iter().map(line).collect::<io::Result<_>>()?;
        files::write_atomic(&self.path, &lines.concat())
    }

    fn lock(&self) -> MutexGuard<'_, Vec<JournalRecord>> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Intents without an outcome.
pub(crate) fn open_intents(records: &[JournalRecord]) -> Vec<&JournalRecord> {
    let settled: HashSet<_> = records.iter().filter(|r| r.kind != JournalKind::Intent).map(|r| (r.operation_id, r.key())).collect();
    records.iter().filter(|r| r.kind == JournalKind::Intent && !settled.contains(&(r.operation_id, r.key()))).collect()
}

/// The newest record of each value of a setting, in the order the values were first changed.
pub(crate) fn newest_per_value<'a>(
    records: &'a [JournalRecord],
    setting: &str,
    counts: impl Fn(JournalKind) -> bool,
) -> Vec<&'a JournalRecord> {
    let mut newest: Vec<&JournalRecord> = Vec::new();
    for record in records.iter().filter(|r| r.setting_id == setting && counts(r.kind)) {
        match newest.iter_mut().find(|r| r.key() == record.key()) {
            Some(slot) => *slot = record,
            None => newest.push(record),
        }
    }
    newest
}

/// Recent history, plus the newest record of each kind for every value (so undo and "changed back" come out the same for
/// old changes), plus intents that were never settled.
fn compacted(records: &[JournalRecord]) -> Vec<JournalRecord> {
    let mut keep: HashSet<*const JournalRecord> =
        records[records.len().saturating_sub(KEEP_AFTER_COMPACTION)..].iter().map(std::ptr::from_ref).collect();
    let newest: HashMap<_, _> = records.iter().filter(|r| r.kind != JournalKind::Intent).map(|r| ((r.key(), r.kind), r)).collect();
    keep.extend(newest.into_values().chain(open_intents(records)).map(std::ptr::from_ref));
    records.iter().filter(|r| keep.contains(&std::ptr::from_ref(*r))).cloned().collect()
}

fn line(record: &JournalRecord) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(record)?;
    line.extend_from_slice(b"\r\n");
    Ok(line)
}

fn parse(bytes: &[u8]) -> (Vec<JournalRecord>, usize) {
    let text = String::from_utf8_lossy(bytes);
    let mut skipped = 0;
    let lines = text.trim_start_matches('\u{feff}').lines().filter(|line| !line.trim().is_empty());
    let records = lines.filter_map(|line| serde_json::from_str(line).inspect_err(|_| skipped += 1).ok()).collect();
    (records, skipped)
}

fn ends_mid_line(file: &mut File) -> io::Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

/// Waits out another program that holds the file for a moment without sharing it.
fn retry<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let started = Instant::now();
    let mut wait = Duration::from_millis(10);
    loop {
        match operation() {
            // Sharing violation (32), lock violation (33).
            Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) && started.elapsed() < LOCK_BUDGET => {
                thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(200));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::UNIX_EPOCH;

    use super::*;
    use crate::testing::TempFolder;

    fn record(kind: JournalKind, setting: &str, operation: OperationId, value: i32) -> JournalRecord {
        JournalRecord {
            kind,
            operation_id: operation,
            setting_id: setting.into(),
            path: "Software\\A".into(),
            name: "v".into(),
            before: RegistryValue::Absent,
            after: RegistryValue::Dword(value),
            at: UNIX_EPOCH + Duration::from_secs(value as u64),
            note: None,
        }
    }

    fn id() -> OperationId {
        OperationId::new().unwrap()
    }

    #[test]
    fn lines_have_the_form_already_on_disk() {
        let old = concat!(
            r#"{"Kind":"Applied","OperationId":"6f9619ff-8b86-d011-b42d-00cf4fc964ff","SettingId":"taskbar.widgets","#,
            r#""Path":"Software\\A","Name":"TaskbarDa","Before":{"Exists":false,"Kind":"DWord","Text":null},"#,
            r#""After":{"Exists":true,"Kind":"DWord","Text":"0"},"At":"2026-11-13T12:00:00.5+00:00","Note":null}"#
        );
        let (records, skipped) = parse(old.as_bytes());
        assert_eq!((records.len(), skipped), (1, 0));
        assert_eq!(records[0].after, RegistryValue::Dword(0));
        assert_eq!(String::from_utf8(line(&records[0]).unwrap()).unwrap(), format!("{old}\r\n"));
        // Fields and kinds added later cost nothing but the line they are on.
        let newer =
            format!("\u{feff}{}\r\n\r\n{}\r\n{old}", old.replace("\"Note\"", "\"More\":[1],\"Note\""), old.replace("Applied", "Later"));
        let (records, skipped) = parse(newer.as_bytes());
        assert_eq!((records.len(), skipped), (2, 1));
    }

    #[test]
    fn a_line_cut_short_costs_only_itself() {
        let folder = TempFolder::new();
        let path = folder.join("Customize\\journal.jsonl");
        ChangeJournal::open(&path).unwrap().append(record(JournalKind::Applied, "a", id(), 1)).unwrap();
        let whole = fs::read(&path).unwrap();
        fs::write(&path, [whole.as_slice(), b"{\"Kind\":\"App"].concat()).unwrap();
        let journal = ChangeJournal::open(&path).unwrap();
        assert_eq!((journal.records().len(), journal.skipped_lines()), (1, 1));
        journal.append(record(JournalKind::Applied, "b", id(), 2)).unwrap();
        let again = ChangeJournal::open(&path).unwrap();
        assert_eq!((again.records().len(), again.skipped_lines()), (2, 1), "the next record must not join the torn line");
    }

    #[test]
    fn shares_the_file_and_waits_out_a_lock() {
        let folder = TempFolder::new();
        let path = folder.join("journal.jsonl");
        let journal = ChangeJournal::open(&path).unwrap();
        journal.append(record(JournalKind::Applied, "a", id(), 1)).unwrap();
        let reader = File::open(&path).unwrap();
        journal.append(record(JournalKind::Applied, "a", id(), 2)).unwrap();
        drop(reader);
        assert_eq!(ChangeJournal::open(&path).unwrap().records(), journal.records());

        // Another program has the file to itself until the third try.
        let mut alone = Some(OpenOptions::new().read(true).share_mode(0).open(&path).unwrap());
        let mut tries = 0;
        let read = retry(|| {
            tries += 1;
            if tries == 3 {
                alone = None;
            }
            fs::read(&path)
        });
        assert!(tries >= 3 && parse(&read.unwrap()).0.len() == 2);
    }

    #[test]
    fn compaction_keeps_what_undo_needs() {
        let folder = TempFolder::new();
        let path = folder.join("journal.jsonl");
        let journal = ChangeJournal::open(&path).unwrap();
        let (open, first) = (id(), id());
        let mut lines = Vec::new();
        for old in [
            record(JournalKind::Intent, "stuck", open, 1),
            record(JournalKind::Intent, "old", first, 2),
            record(JournalKind::Applied, "old", first, 2),
            record(JournalKind::Kept, "old", id(), 3),
        ] {
            lines.extend(line(&old).unwrap());
        }
        for value in 0..COMPACT_ABOVE as i32 - 4 {
            lines.extend(line(&record(JournalKind::Applied, "churn", id(), value)).unwrap());
        }
        assert_eq!(journal.import(&lines).unwrap(), COMPACT_ABOVE);
        assert_eq!(journal.records().len(), COMPACT_ABOVE);
        journal.append(record(JournalKind::Applied, "churn", id(), 9)).unwrap();
        let kept = journal.records();
        assert_eq!(kept.len(), KEEP_AFTER_COMPACTION + 3, "recent ones, plus the stuck intent and the old setting's two outcomes");
        assert_eq!(ChangeJournal::open(&path).unwrap().records(), kept);
        assert_eq!(open_intents(&kept).iter().map(|r| r.operation_id).collect::<Vec<_>>(), [open]);
        assert_eq!(newest_per_value(&kept, "old", |k| k == JournalKind::Applied)[0].operation_id, first);
        assert_eq!(fs::read_dir(folder.join("")).unwrap().count(), 1, "no temporary file stays");
    }

    #[test]
    fn a_journal_that_moved_is_carried_over_once() {
        let folder = TempFolder::new();
        let old = [line(&record(JournalKind::Applied, "a", id(), 1)).unwrap(), b"torn".to_vec()].concat();
        let journal = ChangeJournal::open(folder.join("new\\journal.jsonl")).unwrap();
        assert_eq!(journal.import(b"nothing here").unwrap(), 0);
        assert!(!journal.path().exists());
        assert_eq!(journal.import(&old).unwrap(), 1);
        assert_eq!(journal.import(&old).unwrap(), 0);
        assert_eq!(ChangeJournal::open(journal.path()).unwrap().records(), journal.records());
    }
}
