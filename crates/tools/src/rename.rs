//! Batch rename: find and replace in many file and folder names, as plain text or a regular expression, planned before
//! anything changes and undone as a batch.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use fancy_regex::{Captures, Regex, RegexBuilder};
use soltex_win::wide;
use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
use windows::core::PCWSTR;

/// What to find and what to put instead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameRule {
    pub find: String,
    /// With `regex`: `$1`, `${name}`, `$&` (the whole match) and `$$` stand for parts of the match.
    pub replace: String,
    pub regex: bool,
    pub match_case: bool,
    /// Look in file extensions too. Folders always count as a whole name.
    pub include_extension: bool,
}

/// An item to rename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameSource {
    pub path: PathBuf,
    pub folder: bool,
}

/// One planned rename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameItem {
    pub path: PathBuf,
    pub old_name: String,
    pub new_name: String,
    /// Why it will be skipped.
    pub problem: Option<&'static str>,
}

impl RenameItem {
    pub fn changes(&self) -> bool {
        self.problem.is_none() && self.old_name != self.new_name
    }
}

/// An item that was renamed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renamed {
    pub from: PathBuf,
    pub to: PathBuf,
}

const LONGEST_NAME: usize = 255;
/// About a tenth of a second of trying before a pattern is given up.
const PATTERN_EFFORT: usize = 200_000;

/// Plans the new names. Slow on a slow drive: it checks the disk for every new name.
pub fn plan(items: &[RenameSource], rule: &RenameRule) -> Vec<RenameItem> {
    let name = |item: &RenameSource| item.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let same = |item: &RenameSource, problem| {
        let old_name = name(item);
        RenameItem { path: item.path.clone(), new_name: old_name.clone(), old_name, problem }
    };
    if rule.find.is_empty() {
        return items.iter().map(|item| same(item, None)).collect();
    }
    let find = if rule.regex { rule.find.clone() } else { fancy_regex::escape(&rule.find).into_owned() };
    let Ok(pattern) = RegexBuilder::new(&find).case_insensitive(!rule.match_case).backtrack_limit(PATTERN_EFFORT).build() else {
        return items.iter().map(|item| same(item, Some("The pattern is not a valid regular expression."))).collect();
    };
    let mut taken = HashSet::new();
    items
        .iter()
        .map(|item| {
            let old_name = name(item);
            let split = if rule.include_extension || item.folder { old_name.len() } else { old_name.rfind('.').unwrap_or(old_name.len()) };
            let (stem, extension) = old_name.split_at(split);
            let Ok(new_stem) = replaced(&pattern, stem, rule) else { return same(item, Some("The pattern took too long.")) };
            let new_name = format!("{new_stem}{extension}");
            let target = item.path.with_file_name(&new_name);
            let mut problem = (new_name != old_name)
                .then(|| if new_stem.trim().is_empty() { Some("The new name would be empty.") } else { refused(&new_name) })
                .flatten();
            if problem.is_none() && lower(&new_name) != lower(&old_name) && target.symlink_metadata().is_ok() {
                problem = Some("Another item already has that name.");
            }
            if problem.is_none() && !taken.insert(target.to_string_lossy().to_lowercase()) {
                problem = Some("Two items would get the same name.");
            }
            RenameItem { path: item.path.clone(), old_name, new_name, problem }
        })
        .collect()
}

fn lower(name: &str) -> String {
    name.to_lowercase()
}

/// Why Windows would not take the name, or would quietly change it.
fn refused(name: &str) -> Option<&'static str> {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let device = ["CON", "PRN", "AUX", "NUL"].iter().any(|device| device.eq_ignore_ascii_case(stem))
        || (stem.len() == 4
            && stem.is_char_boundary(3)
            && ["COM", "LPT"].iter().any(|port| port.eq_ignore_ascii_case(&stem[..3]))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    if name.chars().any(|c| c < ' ' || r#""<>|:*?\/"#.contains(c)) {
        Some("The new name has characters Windows does not allow.")
    } else if name.ends_with([' ', '.']) {
        Some("The new name would end with a space or a period.")
    } else if device {
        Some("Windows keeps that name for itself.")
    } else if name.encode_utf16().count() > LONGEST_NAME {
        Some("The new name is too long.")
    } else {
        None
    }
}

/// Every match replaced. Fails when the pattern takes too long.
fn replaced(pattern: &Regex, text: &str, rule: &RenameRule) -> Result<String, ()> {
    let mut result = String::new();
    let mut from = 0;
    for found in pattern.captures_iter(text) {
        let found = found.map_err(|_| ())?;
        let Some(whole) = found.get(0) else { continue };
        result.push_str(&text[from..whole.start()]);
        if rule.regex {
            expand(&rule.replace, &found, &mut result)
        } else {
            result.push_str(&rule.replace)
        }
        from = whole.end();
    }
    result.push_str(&text[from..]);
    Ok(result)
}

/// Fills in `$1`, `${1}`, `${name}`, `$&` and `$$`. Anything else after a `$`, or a group the pattern doesn't have, is
/// kept as typed.
fn expand(replacement: &str, found: &Captures<str>, result: &mut String) {
    let mut rest = replacement;
    while let Some(dollar) = rest.find('$') {
        result.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let group = |name: &str| match name.parse::<usize>() {
            Ok(index) => (index < found.len()).then(|| found.get(index)),
            Err(_) => found.name(name).map(Some),
        };
        let (text, length) = if after.starts_with('$') {
            (Some("$"), 1)
        } else if after.starts_with('&') {
            (found.get(0).map(|m| m.as_str()), 1)
        } else if let Some(end) = after.strip_prefix('{').and_then(|inner| inner.find('}')) {
            (group(&after[1..=end]).map(|m| m.map_or("", |m| m.as_str())), end + 2)
        } else {
            (group(&after[..digits]).filter(|_| digits > 0).map(|m| m.map_or("", |m| m.as_str())), digits)
        };
        match text {
            Some(text) => {
                result.push_str(text);
                rest = &after[length..];
            }
            None => {
                result.push('$');
                rest = after;
            }
        }
    }
    result.push_str(rest);
}

/// Renames the planned items that change, in order. Returns what was done, for [`undo`], and what failed with the reason.
/// Slow on a slow drive.
pub fn apply(plan: &[RenameItem]) -> (Vec<Renamed>, Vec<String>) {
    let (mut done, mut failures) = (Vec::new(), Vec::new());
    for item in plan.iter().filter(|item| item.changes()) {
        let target = item.path.with_file_name(&item.new_name);
        match rename(&item.path, &target) {
            Ok(()) => done.push(Renamed { from: item.path.clone(), to: target }),
            Err(error) => failures.push(format!("{}: {}", item.old_name, crate::plain(&error))),
        }
    }
    (done, failures)
}

/// Puts a batch back, newest first. Returns what could not be put back, so it can be tried again, and why. Slow on a slow
/// drive.
pub fn undo(done: &[Renamed]) -> (Vec<Renamed>, Vec<String>) {
    let (mut remaining, mut failures) = (Vec::new(), Vec::new());
    for item in done.iter().rev() {
        if let Err(error) = rename(&item.to, &item.from) {
            remaining.insert(0, item.clone());
            failures.push(format!("{}: {}", item.to.file_name().unwrap_or_default().to_string_lossy(), crate::plain(&error)));
        }
    }
    (remaining, failures)
}

/// Never replaces an item that is already there, unlike [`std::fs::rename`].
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (long(from), long(to));
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) }.map_err(|_| io::Error::last_os_error())
}

/// The path in the form that has no length limit, where it matters.
fn long(path: &Path) -> Vec<u16> {
    let text = path.to_string_lossy();
    let drive = text.as_bytes().get(1) == Some(&b':') && text.as_bytes().get(2) == Some(&b'\\');
    if text.encode_utf16().count() >= 248 && drive && !text.contains('/') { wide(format!(r"\\?\{text}")) } else { wide(path) }
}

/// Everything in a folder by name, to rename it all. An error is a sentence for the person.
pub fn folder_items(folder: &Path) -> Result<Vec<RenameSource>, String> {
    let read = || -> io::Result<Vec<RenameSource>> {
        std::fs::read_dir(folder)?
            .map(|entry| entry.and_then(|entry| Ok(RenameSource { path: entry.path(), folder: entry.file_type()?.is_dir() })))
            .collect()
    };
    let mut items = read().map_err(|error| crate::plain(&error))?;
    items.sort_by_cached_key(|item| item.path.to_string_lossy().to_lowercase());
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempFolder;

    fn rule(find: &str, replace: &str) -> RenameRule {
        RenameRule { find: find.into(), replace: replace.into(), match_case: true, ..RenameRule::default() }
    }

    fn regex(find: &str, replace: &str) -> RenameRule {
        RenameRule { regex: true, match_case: false, ..rule(find, replace) }
    }

    fn samples(folder: &TempFolder) -> Vec<RenameSource> {
        ["IMG_001.jpg", "IMG_002.jpg", "notes.txt", "img_003.JPG"]
            .map(|name| RenameSource { path: folder.file(name), folder: false })
            .to_vec()
    }

    fn new_names(plan: &[RenameItem]) -> Vec<&str> {
        plan.iter().map(|item| item.new_name.as_str()).collect()
    }

    /// One name, planned as if it were not on the disk.
    fn one(name: &str, rule: &RenameRule) -> RenameItem {
        plan(&[RenameSource { path: Path::new(r"Q:\nowhere").join(name), folder: false }], rule).remove(0)
    }

    #[test]
    fn plans_applies_and_undoes() {
        let folder = TempFolder::new();
        let files = samples(&folder);
        let there = |names: &[&str]| names.iter().all(|name| folder.join(name).is_file());
        let plain = plan(&files, &rule("IMG_", "Trip "));
        assert_eq!(new_names(&plain), ["Trip 001.jpg", "Trip 002.jpg", "notes.txt", "img_003.JPG"]);
        let photos = plan(&files, &regex(r"^img_(\d+)$", "Photo $1"));
        assert_eq!(new_names(&photos), ["Photo 001.jpg", "Photo 002.jpg", "notes.txt", "Photo 003.JPG"]);
        assert_eq!(photos.iter().filter(|item| item.changes()).count(), 3);

        let (done, failures) = apply(&photos);
        assert!(done.len() == 3 && failures.is_empty() && there(&["Photo 001.jpg", "notes.txt"]));
        assert_eq!(undo(&done), (vec![], vec![]));
        assert!(files.iter().all(|file| file.path.is_file()));

        // A file that is in use can't be put back, and stays in the list to try again.
        let (again, _) = apply(&photos);
        let in_use = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(1).open(&again[0].to).unwrap()
        };
        let (left, failures) = undo(&again);
        assert_eq!(left, again[..1]);
        assert!(failures.len() == 1 && failures[0].starts_with("Photo 001.jpg: ") && !failures[0].contains("os error"), "{failures:?}");
        assert!(there(&["Photo 001.jpg", "IMG_002.jpg", "img_003.JPG"]));
        drop(in_use);
        assert_eq!(undo(&left).0, []);
        assert!(files.iter().all(|file| file.path.is_file()));
    }

    #[test]
    fn clashes_are_refused() {
        let folder = TempFolder::new();
        let files = samples(&folder);
        let same = plan(&files, &regex("IMG_00[12]", "same"));
        assert_eq!(
            same.iter().map(|item| item.problem).collect::<Vec<_>>(),
            [None, Some("Two items would get the same name."), None, None]
        );
        assert_eq!(plan(&files, &rule("IMG_001", "IMG_002"))[0].problem, Some("Another item already has that name."));
        assert_eq!(plan(&files, &rule("notes", "IMG_001"))[2].problem, None, "another extension is another name");
        assert!(plan(&files, &rule("IMG", "img"))[0].changes(), "only the case may change");
        let (done, _) = apply(&plan(&files, &rule("IMG", "img")));
        assert_eq!(done.len(), 2);

        // Something that took the name after the plan was made is never overwritten.
        let late = plan(&files[2..3], &rule("notes", "ideas"));
        std::fs::write(folder.join("ideas.txt"), "mine").unwrap();
        let (done, failures) = apply(&late);
        assert!(done.is_empty() && failures.len() == 1);
        assert_eq!(std::fs::read(folder.join("ideas.txt")).unwrap(), b"mine");
    }

    #[test]
    fn names_windows_would_not_keep_are_refused() {
        for (new, problem) in [
            ("a:b", Some("The new name has characters Windows does not allow.")),
            ("a\tb", Some("The new name has characters Windows does not allow.")),
            ("", Some("The new name would be empty.")),
            ("  ", Some("The new name would be empty.")),
            ("nul", Some("Windows keeps that name for itself.")),
            ("COM7", Some("Windows keeps that name for itself.")),
            ("COM", None),
            ("Räume", None),
        ] {
            assert_eq!(one("notes.txt", &rule("notes", new)).problem, problem, "{new:?}");
        }
        let whole = RenameRule { include_extension: true, ..rule(".txt", ".") };
        assert_eq!(one("notes.txt", &whole).problem, Some("The new name would end with a space or a period."));
        assert_eq!(one("notes.txt", &rule("notes", &"x".repeat(252))).problem, Some("The new name is too long."));
        assert_eq!(one(".profile", &rule("notes", "x")).problem, None, "a name that stays is no problem");
    }

    #[test]
    fn extensions_count_only_when_asked() {
        assert_eq!(one("IMG_001.jpg", &rule("jpg", "png")).new_name, "IMG_001.jpg");
        assert_eq!(one("IMG_001.jpg", &RenameRule { include_extension: true, ..rule("jpg", "png") }).new_name, "IMG_001.png");
        let folder = RenameSource { path: r"Q:\nowhere\IMG_001.jpg".into(), folder: true };
        assert_eq!(plan(&[folder], &rule("jpg", "png"))[0].new_name, "IMG_001.png", "a folder has no extension");
        assert_eq!(one("IMG_001.jpg", &rule("IMG_00", "")).new_name, "1.jpg");
    }

    #[test]
    fn patterns_replace_the_way_people_know() {
        let name = |find, replace| one("2026-08-15 trip.jpg", &regex(find, replace)).new_name;
        assert_eq!(name(r"(\d+)-(\d+)-(\d+)", "$3_$2_$1"), "15_08_2026 trip.jpg");
        assert_eq!(name(r"(?<year>\d{4})-", "${year}/").as_str(), "2026/08-15 trip.jpg");
        assert_eq!(name(r"trip", "[$&] $$1 $9 ${no} $"), "2026-08-15 [trip] $1 $9 ${no} $.jpg");
        assert_eq!(name(r"(x)?trip", "a${1}b"), "2026-08-15 ab.jpg");
        assert_eq!(name(r"^", "A "), "A 2026-08-15 trip.jpg");
        assert_eq!(name(r"(?<=\d{2} )TRIP", "Home"), "2026-08-15 Home.jpg");
        assert_eq!(one("a.b.jpg", &rule(".", "$1")).new_name, "a$1b.jpg", "plain text is taken as typed");
        assert_eq!(one("GRÜSSE.txt", &RenameRule { match_case: false, ..rule("grüsse", "x") }).new_name, "x.txt");
        assert_eq!(one("a.txt", &regex("(", "x")).problem, Some("The pattern is not a valid regular expression."));
        let slow = format!("{}!.txt", "a".repeat(60));
        assert_eq!(one(&slow, &regex(r"^(?:(a+)+)(?=b)\1$", "x")).problem, Some("The pattern took too long."));
        assert_eq!(one("a.txt", &rule("", "x")).new_name, "a.txt");
    }

    #[test]
    fn a_folder_lists_what_is_in_it() {
        let folder = TempFolder::new();
        samples(&folder);
        std::fs::create_dir(folder.join("Holiday.2026")).unwrap();
        let items = folder_items(folder.path()).unwrap();
        assert!(items.len() == 5 && items[0].folder && !items[1].folder);
        let (done, _) = apply(&plan(&items, &rule("2026", "2027")));
        assert!(done.len() == 1 && folder.join("Holiday.2027").is_dir());
        assert!(folder_items(&folder.join("none")).is_err());
    }
}
