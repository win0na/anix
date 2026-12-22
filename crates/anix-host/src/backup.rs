//! iCloud backup manifests and restore planning.
//!
//! A [`BackupManifest`] is the versioned index of one backup: the device, the
//! time, and an entry per file with a relative path, size, SHA-256, and kind.
//! Validation refuses absolute paths, `..`, and anything under the Nix store,
//! a guest rootfs, or secrets, so a manifest can never describe backing those
//! up.
//!
//! [`plan_backup`] keeps only entries under the allowed roots.
//! [`plan_restore`] selects a manifest version, checks the quota, applies a
//! [`ConflictPolicy`], and falls back to the local copy when iCloud is
//! unavailable.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::inventory::check_host_name;

/// The only backup manifest schema version this crate reads.
pub const BACKUP_VERSION: u32 = 1;

/// What a backed-up file is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum EntryKind {
    /// A snapshot of the config repository checkout.
    ConfigSnapshot,
    /// App settings.
    Settings,
    /// A file from a guest's home directory.
    GuestHomeFile {
        /// The guest host name.
        guest: String,
    },
}

impl EntryKind {
    /// The path components this kind may be stored under.
    pub fn allowed_prefix(&self) -> Vec<&str> {
        match self {
            EntryKind::ConfigSnapshot => vec!["checkout"],
            EntryKind::Settings => vec!["settings"],
            EntryKind::GuestHomeFile { guest } => vec!["guests", guest, "home"],
        }
    }
}

/// One file in a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupEntry {
    /// The file path relative to the backup root, with `/` separators.
    /// Validation also treats `\` as a separator.
    pub path: String,
    /// The file size in bytes.
    pub size: u64,
    /// The lowercase hex SHA-256 of the contents.
    pub sha256: String,
    /// What the file is.
    pub kind: EntryKind,
}

impl BackupEntry {
    fn validate(&self, errors: &mut Vec<BackupError>) {
        if let Err(problem) = check_path(&self.path, &self.kind) {
            errors.push(BackupError::InvalidPath {
                path: self.path.clone(),
                problem,
            });
        }
        if !valid_sha256(&self.sha256) {
            errors.push(BackupError::InvalidSha256 {
                path: self.path.clone(),
                value: self.sha256.clone(),
            });
        }
    }
}

/// One versioned backup index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupManifest {
    /// The schema version; only [`BACKUP_VERSION`] is read.
    pub version: u32,
    /// The device that wrote the backup.
    pub device: String,
    /// An RFC 3339 UTC timestamp; later timestamps are newer versions.
    pub created_at: String,
    /// The files in the backup.
    #[serde(default)]
    pub entries: Vec<BackupEntry>,
}

impl BackupManifest {
    /// Validate the version, the metadata, and every entry.
    ///
    /// Reports every problem instead of stopping at the first one.
    pub fn validate(&self) -> Result<(), Vec<BackupError>> {
        let mut errors = Vec::new();
        if self.version != BACKUP_VERSION {
            errors.push(BackupError::Version {
                found: self.version,
            });
        }
        if self.device.trim().is_empty() {
            errors.push(BackupError::EmptyDevice);
        }
        if !valid_timestamp(&self.created_at) {
            errors.push(BackupError::InvalidCreatedAt {
                value: self.created_at.clone(),
            });
        }
        let mut seen = BTreeSet::new();
        for entry in &self.entries {
            entry.validate(&mut errors);
            if !seen.insert(entry.path.as_str()) {
                errors.push(BackupError::DuplicatePath {
                    path: entry.path.clone(),
                });
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// The sum of the entry sizes.
    pub fn total_size(&self) -> u64 {
        self.entries.iter().map(|entry| entry.size).sum()
    }
}

/// Why a backup path cannot be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathProblem {
    /// The path is empty.
    Empty,
    /// The path is absolute.
    Absolute,
    /// The path has a `..` segment.
    ParentSegment,
    /// The path has `.` or empty segments, or a trailing slash.
    NotNormalized,
    /// The path is under the Nix store.
    NixStore,
    /// The path is under a guest rootfs.
    Rootfs,
    /// The path is under secrets.
    Secrets,
    /// The path does not match the entry kind's allowed root.
    OutsideAllowedRoot,
    /// The guest host name is invalid.
    InvalidGuest,
}

impl fmt::Display for PathProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PathProblem::Empty => "the path is empty",
            PathProblem::Absolute => "the path is absolute",
            PathProblem::ParentSegment => "the path contains ..",
            PathProblem::NotNormalized => "the path is not normalized",
            PathProblem::NixStore => "the path is under the Nix store",
            PathProblem::Rootfs => "the path is under a guest rootfs",
            PathProblem::Secrets => "the path is under secrets",
            PathProblem::OutsideAllowedRoot => "the path is outside the allowed root",
            PathProblem::InvalidGuest => "the guest host name is invalid",
        })
    }
}

/// Check one backup path against the safety rules and its kind.
fn check_path(path: &str, kind: &EntryKind) -> Result<(), PathProblem> {
    if path.is_empty() {
        return Err(PathProblem::Empty);
    }
    // Treat `\` as a separator so a Windows-style path cannot slip a `..`
    // or a forbidden root past the component checks.
    let normalized = path.replace('\\', "/");
    let drive_prefix = normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':';
    if normalized.starts_with('/') || drive_prefix {
        return Err(PathProblem::Absolute);
    }
    let components: Vec<&str> = normalized.split('/').collect();
    if components.iter().any(|component| *component == "..") {
        return Err(PathProblem::ParentSegment);
    }
    if components
        .iter()
        .any(|component| component.is_empty() || *component == ".")
    {
        return Err(PathProblem::NotNormalized);
    }
    if components.windows(2).any(|pair| pair == ["nix", "store"]) {
        return Err(PathProblem::NixStore);
    }
    if components.iter().any(|component| *component == "rootfs") {
        return Err(PathProblem::Rootfs);
    }
    if components.iter().any(|component| *component == "secrets") {
        return Err(PathProblem::Secrets);
    }
    if let EntryKind::GuestHomeFile { guest } = kind {
        if check_host_name(guest).is_err() {
            return Err(PathProblem::InvalidGuest);
        }
    }
    let prefix = kind.allowed_prefix();
    if components.len() > prefix.len() && components[..prefix.len()] == prefix[..] {
        Ok(())
    } else {
        Err(PathProblem::OutsideAllowedRoot)
    }
}

/// The entries a backup includes and the ones it refuses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupPlan {
    /// Entries under an allowed root with no forbidden component.
    pub included: Vec<BackupEntry>,
    /// Entries left out, with the reason.
    pub excluded: Vec<ExcludedEntry>,
}

impl BackupPlan {
    /// The total size of the included entries.
    pub fn total_size(&self) -> u64 {
        self.included.iter().map(|entry| entry.size).sum()
    }
}

/// One entry a backup leaves out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcludedEntry {
    /// The entry path.
    pub path: String,
    /// Why it is excluded.
    pub problem: PathProblem,
}

/// Select the entries that may be backed up.
///
/// Only files under the allowed root for their kind are included. Anything
/// under the Nix store, a guest rootfs, or secrets is excluded, as is anything
/// outside its kind's root.
pub fn plan_backup(manifest: &BackupManifest) -> BackupPlan {
    let mut plan = BackupPlan::default();
    for entry in &manifest.entries {
        match check_path(&entry.path, &entry.kind) {
            Ok(()) => plan.included.push(entry.clone()),
            Err(problem) => plan.excluded.push(ExcludedEntry {
                path: entry.path.clone(),
                problem,
            }),
        }
    }
    plan
}

/// One manifest or restore error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    Version { found: u32 },
    EmptyDevice,
    InvalidCreatedAt { value: String },
    InvalidPath { path: String, problem: PathProblem },
    InvalidSha256 { path: String, value: String },
    DuplicatePath { path: String },
    NoBackups,
    VersionNotFound { created_at: String },
    InvalidManifest { errors: Vec<BackupError> },
    QuotaExceeded { needed: u64, limit: u64 },
    Conflict { path: String },
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupError::Version { found } => write!(
                f,
                "unsupported backup version {found}; this build reads version {BACKUP_VERSION}"
            ),
            BackupError::EmptyDevice => write!(f, "the backup manifest has no device"),
            BackupError::InvalidCreatedAt { value } => {
                write!(f, "invalid backup timestamp {value:?}")
            }
            BackupError::InvalidPath { path, problem } => {
                write!(f, "invalid backup path {path:?}: {problem}")
            }
            BackupError::InvalidSha256 { path, value } => write!(
                f,
                "invalid SHA-256 {value:?} for {path:?}: expected 64 lowercase hex characters"
            ),
            BackupError::DuplicatePath { path } => {
                write!(f, "duplicate backup path {path:?}")
            }
            BackupError::NoBackups => write!(f, "there are no backups to restore"),
            BackupError::VersionNotFound { created_at } => {
                write!(f, "no backup was created at {created_at}")
            }
            BackupError::InvalidManifest { errors } => {
                write!(f, "the selected backup manifest is invalid: ")?;
                for (index, error) in errors.iter().enumerate() {
                    if index > 0 {
                        write!(f, "; ")?;
                    }
                    write!(f, "{error}")?;
                }
                Ok(())
            }
            BackupError::QuotaExceeded { needed, limit } => write!(
                f,
                "the backup needs {needed} bytes but only {limit} are available"
            ),
            BackupError::Conflict { path } => {
                write!(f, "the restore target {path:?} already exists")
            }
        }
    }
}

impl std::error::Error for BackupError {}

/// Which backup version to restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionChoice {
    /// The newest `created_at`.
    Latest,
    /// The manifest with this exact `created_at`.
    CreatedAt(String),
}

/// Pick one manifest from the available versions.
pub fn select_version<'a>(
    available: &'a [BackupManifest],
    choice: &VersionChoice,
) -> Result<&'a BackupManifest, BackupError> {
    match choice {
        VersionChoice::Latest => available
            .iter()
            .max_by(|left, right| left.created_at.cmp(&right.created_at))
            .ok_or(BackupError::NoBackups),
        VersionChoice::CreatedAt(created_at) => available
            .iter()
            .find(|manifest| &manifest.created_at == created_at)
            .ok_or_else(|| BackupError::VersionNotFound {
                created_at: created_at.clone(),
            }),
    }
}

/// What to do when a restore target already exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConflictPolicy {
    /// Keep the existing file and restore beside it as a conflict copy.
    #[default]
    ConflictCopy,
    /// Overwrite the existing file.
    Replace,
    /// Fail the restore.
    Fail,
}

/// The conflict copy name for `name`: `stem (conflicted copy).ext`, with a
/// counter when that name is also taken.
///
/// `taken` reports whether a candidate name already exists. The suffix only
/// replaces the file name, never a directory: `hosts/v1.2/inventory.toml`
/// becomes `hosts/v1.2/inventory (conflicted copy).toml`.
pub fn conflict_copy_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let (directory, file) = match name.rsplit_once('/') {
        Some((directory, file)) => (Some(directory), file),
        None => (None, name),
    };
    let (stem, extension) = split_file_name(file);
    let mut counter: u32 = 1;
    loop {
        let suffix = if counter == 1 {
            " (conflicted copy)".to_string()
        } else {
            format!(" (conflicted copy {counter})")
        };
        let candidate_file = join_name(stem, &suffix, extension);
        let candidate = match directory {
            Some(directory) => format!("{directory}/{candidate_file}"),
            None => candidate_file,
        };
        if !taken(&candidate) {
            return candidate;
        }
        counter += 1;
    }
}

fn split_file_name(file: &str) -> (&str, &str) {
    match file.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, extension),
        _ => (file, ""),
    }
}

fn join_name(stem: &str, suffix: &str, extension: &str) -> String {
    if extension.is_empty() {
        format!("{stem}{suffix}")
    } else {
        format!("{stem}{suffix}.{extension}")
    }
}

/// Whether iCloud is reachable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ICloudAvailability {
    Available,
    Unavailable,
}

/// Where a restore reads from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreSource {
    /// The iCloud backup container.
    ICloud,
    /// The local backup copy, used when iCloud is unavailable.
    LocalOnly,
}

/// How much room the restore has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaState {
    /// Space is not limited.
    Unlimited,
    /// This many bytes are free.
    Available(u64),
    /// The provider already refused: `needed` bytes were requested against
    /// `limit` bytes.
    Exceeded { limit: u64, needed: u64 },
}

/// Everything needed to plan a restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreRequest {
    /// The backup versions on disk or in iCloud.
    pub available: Vec<BackupManifest>,
    /// Which version to restore.
    pub choice: VersionChoice,
    /// Whether iCloud is reachable.
    pub icloud: ICloudAvailability,
    /// The free-space state.
    pub quota: QuotaState,
    /// What to do when a target exists.
    pub conflicts: ConflictPolicy,
    /// Paths that already exist at the restore target.
    pub existing: BTreeSet<String>,
}

/// One file a restore writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreEntry {
    /// The manifest entry.
    pub entry: BackupEntry,
    /// The relative path to write; differs from the entry path on conflict.
    pub target: String,
    /// Whether `target` is a conflict copy.
    pub conflicted: bool,
}

/// A checked restore: the selected version, its source, and the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePlan {
    /// The selected manifest.
    pub manifest: BackupManifest,
    /// Where the backup is read from.
    pub source: RestoreSource,
    /// The files to write, in manifest order.
    pub entries: Vec<RestoreEntry>,
    /// The total bytes written.
    pub total_size: u64,
}

impl RestorePlan {
    /// Whether iCloud was unavailable and the local copy is used.
    pub fn local_only(&self) -> bool {
        self.source == RestoreSource::LocalOnly
    }
}

/// Select, validate, and plan a restore.
///
/// Fails with [`BackupError::QuotaExceeded`] when the selected version does
/// not fit, and falls back to the local copy
/// ([`RestoreSource::LocalOnly`]) when iCloud is unavailable.
pub fn plan_restore(request: &RestoreRequest) -> Result<RestorePlan, BackupError> {
    let manifest = select_version(&request.available, &request.choice)?.clone();
    if let Err(errors) = manifest.validate() {
        return Err(BackupError::InvalidManifest { errors });
    }
    let needed = manifest.total_size();
    match request.quota {
        QuotaState::Exceeded {
            limit,
            needed: reported,
        } => return Err(BackupError::QuotaExceeded {
            needed: reported,
            limit,
        }),
        QuotaState::Available(limit) if needed > limit => {
            return Err(BackupError::QuotaExceeded { needed, limit });
        }
        _ => {}
    }
    let source = match request.icloud {
        ICloudAvailability::Available => RestoreSource::ICloud,
        ICloudAvailability::Unavailable => RestoreSource::LocalOnly,
    };
    let mut taken = request.existing.clone();
    let mut entries = Vec::new();
    for entry in &manifest.entries {
        let (target, conflicted) = if taken.contains(&entry.path) {
            match request.conflicts {
                ConflictPolicy::Replace => (entry.path.clone(), false),
                ConflictPolicy::Fail => {
                    return Err(BackupError::Conflict {
                        path: entry.path.clone(),
                    })
                }
                ConflictPolicy::ConflictCopy => (
                    conflict_copy_name(&entry.path, |candidate| taken.contains(candidate)),
                    true,
                ),
            }
        } else {
            (entry.path.clone(), false)
        };
        taken.insert(target.clone());
        entries.push(RestoreEntry {
            entry: entry.clone(),
            target,
            conflicted,
        });
    }
    Ok(RestorePlan {
        manifest,
        source,
        entries,
        total_size: needed,
    })
}

/// A lowercase hex SHA-256: exactly 64 characters.
fn valid_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// `YYYY-MM-DDTHH:MM:SS` with an optional fraction and a `Z` or numeric
/// offset. The date and time ranges are not checked.
fn valid_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digit = |index: usize| bytes.get(index).is_some_and(u8::is_ascii_digit);
    let separator = |index: usize, expected: u8| bytes.get(index) == Some(&expected);
    let base = bytes.len() >= 20
        && (0..4).all(digit)
        && separator(4, b'-')
        && digit(5)
        && digit(6)
        && separator(7, b'-')
        && digit(8)
        && digit(9)
        && separator(10, b'T')
        && digit(11)
        && digit(12)
        && separator(13, b':')
        && digit(14)
        && digit(15)
        && separator(16, b':')
        && digit(17)
        && digit(18);
    if !base {
        return false;
    }
    let rest = match text[19..].strip_prefix('.') {
        Some(fraction) => {
            let end = fraction
                .find(|character: char| !character.is_ascii_digit())
                .unwrap_or(fraction.len());
            if end == 0 {
                return false;
            }
            &fraction[end..]
        }
        None => &text[19..],
    };
    rest == "Z" || valid_offset(rest)
}

fn valid_offset(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 6
        && (bytes[0] == b'+' || bytes[0] == b'-')
        && bytes[1..3].iter().all(u8::is_ascii_digit)
        && bytes[3] == b':'
        && bytes[4..6].iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests;
