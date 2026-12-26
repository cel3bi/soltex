//! The files behind per-app outputs: the choices to remember, and one record per change so it can be undone.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use soltex_win::files::{read_limited, write_atomic};

use crate::devices::{Direction, Role};
use crate::error::{Error, Result};
use crate::time::Time;

const LARGEST_FILE: u64 = 1024 * 1024;
const MOST_RULES: usize = 512;
/// How many past changes are offered.
const MOST_HISTORY: usize = 100;

/// Remembers which output an app should use. Nothing is applied from here on its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Rule {
    pub executable_path: String,
    pub direction: Direction,
    /// `None` is the Windows default.
    pub endpoint_id: Option<String>,
}

impl Rule {
    fn same_app(&self, other: &Self) -> bool {
        self.direction == other.direction && same_path(&self.executable_path, &other.executable_path)
    }

    pub(super) fn check(self) -> Result<Self> {
        let path = Path::new(&self.executable_path);
        let is_program = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
        let id_fits = self.endpoint_id.as_ref().is_none_or(|id| id.len() <= 2048 && !id.trim().is_empty());
        if self.executable_path.len() > 32767 || !path.is_absolute() || !is_program || !id_fits {
            return Err(Error::new(
                "Each rule requires an absolute executable path, valid direction and a bounded endpoint identity or null.",
            ));
        }
        Ok(Self { executable_path: tidy(path), ..self })
    }
}

/// The path without "." and ".." steps, so one program always has one spelling.
fn tidy(path: &Path) -> String {
    let mut tidy = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                tidy.pop();
            }
            part => tidy.push(part),
        }
    }
    tidy.to_string_lossy().into_owned()
}

pub(crate) fn same_path(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Profile {
    version: u32,
    rules: Vec<serde_json::Value>,
}

/// The saved per-app output choices.
#[derive(Clone, Debug)]
pub struct Rules {
    path: PathBuf,
}

impl Rules {
    pub fn new(folder: &Path) -> Self {
        Self { path: folder.join("application-routes-v1.json") }
    }

    /// Every rule that makes sense. One damaged rule doesn't lose the others; a damaged file is an error and stays as
    /// it is.
    pub fn load(&self) -> Result<Vec<Rule>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let mut rules: Vec<Rule> = Vec::new();
        for rule in read_profile(&self.path)?.rules {
            if let Some(rule) = serde_json::from_value::<Rule>(rule).ok().and_then(|rule| rule.check().ok()) {
                rules.retain(|known| !known.same_app(&rule));
                rules.push(rule);
            }
        }
        Ok(rules)
    }

    pub fn find(&self, executable_path: &str, direction: Direction) -> Result<Option<Rule>> {
        Ok(self.load()?.into_iter().find(|rule| rule.direction == direction && same_path(&rule.executable_path, executable_path)))
    }

    pub fn save(&self, rules: Vec<Rule>) -> Result<()> {
        write_profile(&self.path, check_all(rules)?)
    }

    /// Replaces the saved choices with a file someone picked. Nothing is changed in Windows.
    pub fn import(&self, source: &Path) -> Result<usize> {
        let rules = read_profile(source)?.rules.into_iter().map(serde_json::from_value).collect::<serde_json::Result<Vec<Rule>>>();
        let rules = check_all(rules.map_err(|_| unreadable())?)?;
        let count = rules.len();
        write_profile(&self.path, rules)?;
        Ok(count)
    }

    pub fn export(&self, target: &Path) -> Result<()> {
        write_profile(target, self.load()?)
    }

    pub fn put(&self, rule: Rule) -> Result<()> {
        let rule = rule.check()?;
        let mut rules = self.load()?;
        rules.retain(|known| !known.same_app(&rule));
        rules.push(rule);
        self.save(rules)
    }

    pub fn remove(&self, executable_path: &str, direction: Direction) -> Result<()> {
        let mut rules = self.load()?;
        rules.retain(|rule| rule.direction != direction || !same_path(&rule.executable_path, executable_path));
        self.save(rules)
    }

    /// Puts `previous` back where `ours` is still saved; a choice saved later is kept.
    pub(super) fn put_back(&self, ours: &Rule, previous: Option<Rule>) -> Result<()> {
        let mut rules = self.load()?;
        if !rules.iter().any(|rule| rule.same_app(ours) && rule.endpoint_id == ours.endpoint_id) {
            return Ok(());
        }
        rules.retain(|rule| !rule.same_app(ours));
        rules.extend(previous);
        self.save(rules)
    }
}

fn check_all(rules: Vec<Rule>) -> Result<Vec<Rule>> {
    if rules.len() > MOST_RULES {
        return Err(unsupported());
    }
    let mut checked: Vec<Rule> = Vec::with_capacity(rules.len());
    for rule in rules {
        let rule = rule.check()?;
        if checked.iter().any(|known| known.same_app(&rule)) {
            return Err(Error::new("Duplicate executable/direction rule."));
        }
        checked.push(rule);
    }
    Ok(checked)
}

fn read_profile(path: &Path) -> Result<Profile> {
    let profile: Profile = read(path)?;
    if profile.version != 1 || profile.rules.len() > MOST_RULES { Err(unsupported()) } else { Ok(profile) }
}

fn write_profile(path: &Path, rules: Vec<Rule>) -> Result<()> {
    let rules = rules.into_iter().map(serde_json::to_value).collect::<serde_json::Result<_>>().map_err(|_| unreadable())?;
    write(path, &Profile { version: 1, rules })
}

fn unsupported() -> Error {
    Error::new("Unsupported routing profile version or too many rules (maximum 512).")
}

fn unreadable() -> Error {
    Error::new("The saved app outputs can't be read. The file was left as it is.")
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = read_limited(path, LARGEST_FILE).map_err(|error| match error.kind() {
        std::io::ErrorKind::InvalidData => Error::new("Routing document exceeds 1 MiB."),
        _ => unreadable(),
    })?;
    serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).map_err(|_| unreadable())
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| unreadable())?;
    if bytes.len() as u64 > LARGEST_FILE {
        return Err(Error::new("Routing document exceeds 1 MiB."));
    }
    write_atomic(path, &bytes).map_err(|error| Error::new(format!("The app's output couldn't be recorded: {error}")))
}

/// Windows' own setting for one app, direction and role. `None` (never set) and an empty text are different things and
/// are put back exactly as they were.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Policy {
    pub direction: Direction,
    pub role: Role,
    pub raw_device_id: Option<String>,
}

/// Which session the change was made for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Selection {
    pub endpoint_id: String,
    pub session_instance_id: String,
    pub process_id: u32,
    pub process_start_time_utc: Option<Time>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RouteState {
    Prepared,
    Applying,
    Confirmed,
    ApplyFailed,
    Restoring,
    Restored,
    RestoreConflict,
    /// Written by another version.
    #[serde(other)]
    Unknown,
}

impl RouteState {
    pub fn text(self) -> &'static str {
        match self {
            Self::Prepared => "Prepared",
            Self::Applying => "Applying",
            Self::Confirmed => "Confirmed",
            Self::ApplyFailed => "Apply failed",
            Self::Restoring => "Restoring",
            Self::Restored => "Restored",
            Self::RestoreConflict => "Restore conflict",
            Self::Unknown => "Unknown",
        }
    }
}

/// One change, written before Windows is touched and after every step.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Journal {
    pub version: u32,
    pub id: String,
    pub created_at_utc: Time,
    pub executable_path: String,
    pub selection: Selection,
    pub direction: Direction,
    pub target_endpoint_id: Option<String>,
    pub before_policies: Vec<Policy>,
    pub before_rule: Option<Rule>,
    pub attempted_roles: Vec<Role>,
    pub state: RouteState,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl Journal {
    pub fn rule(&self) -> Rule {
        Rule { executable_path: self.executable_path.clone(), direction: self.direction, endpoint_id: self.target_endpoint_id.clone() }
    }

    pub fn before(&self, role: Role) -> Option<&str> {
        self.before_policies.iter().find(|p| p.direction == self.direction && p.role == role).and_then(|p| p.raw_device_id.as_deref())
    }

    fn check(self) -> Result<Self> {
        let repeated = self.attempted_roles.iter().enumerate().any(|(i, role)| self.attempted_roles[..i].contains(role));
        if self.version != 1 || repeated {
            return Err(Error::new("Invalid routing journal."));
        }
        self.rule().check()?;
        if let Some(before) = &self.before_rule {
            before.clone().check()?;
            if !before.same_app(&self.rule()) {
                return Err(Error::new("The prior saved rule belongs to a different executable or direction."));
            }
        }
        check_policies(&self.before_policies)?;
        Ok(self)
    }
}

/// All six settings of one app, each once.
pub(super) fn check_policies(policies: &[Policy]) -> Result<()> {
    let complete = policies.len() == 6
        && Direction::ALL
            .iter()
            .all(|direction| Role::ALL.iter().all(|role| policies.iter().any(|p| p.direction == *direction && p.role == *role)))
        && policies.iter().all(|p| p.raw_device_id.as_ref().is_none_or(|id| id.len() <= 4096));
    if complete { Ok(()) } else { Err(Error::new("A complete six-role policy snapshot is required.")) }
}

/// Names one recorded change, to undo it later.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RouteId(pub(super) String);

/// A past change of one app's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastRoute {
    pub id: RouteId,
    pub created: Time,
    pub executable_path: String,
    pub direction: Direction,
    pub device_id: Option<String>,
    pub state: RouteState,
}

#[derive(Clone, Debug)]
pub(super) struct Journals {
    folder: PathBuf,
}

impl Journals {
    pub fn new(folder: &Path) -> Self {
        Self { folder: folder.join("routing-journals") }
    }

    fn path(&self, id: &RouteId) -> Result<PathBuf> {
        if id.0.len() != 32 || !id.0.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::new("Only this profile's own routing journal can be restored."));
        }
        Ok(self.folder.join(format!("{}.json", id.0)))
    }

    pub fn load(&self, id: &RouteId) -> Result<Journal> {
        read::<Journal>(&self.path(id)?)?.check()
    }

    pub fn save(&self, id: &RouteId, journal: &Journal) -> Result<()> {
        write(&self.path(id)?, journal)
    }

    /// The newest records first. Files that aren't readable records are left out.
    pub fn history(&self) -> Vec<PastRoute> {
        let Ok(folder) = fs::read_dir(&self.folder) else { return Vec::new() };
        let mut files: Vec<_> = folder
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let id = RouteId(path.file_stem()?.to_str()?.to_owned());
                let ours = path.extension()?.eq_ignore_ascii_case("json") && self.path(&id).is_ok();
                ours.then_some((entry.metadata().ok()?.modified().ok()?, id))
            })
            .collect();
        files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
        let mut history: Vec<PastRoute> = files
            .into_iter()
            .filter_map(|(_, id)| self.load(&id).ok().map(|journal| (id, journal)))
            .take(MOST_HISTORY)
            .map(|(id, journal)| PastRoute {
                id,
                created: journal.created_at_utc,
                executable_path: journal.executable_path,
                direction: journal.direction,
                device_id: journal.target_endpoint_id,
                state: journal.state,
            })
            .collect();
        history.sort_by_key(|route| std::cmp::Reverse(route.created));
        history
    }
}
