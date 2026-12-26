//! An exclusive build lock and interruption recovery for a build root.
//!
//! [`BuildGuard`] takes an exclusive `flock` on `<root>/build.lock`, writes the
//! holder's pid and start time, and refuses a concurrent build.
//!
//! # Interruption
//!
//! `Drop` releases the lock after an error or an unwind, and closing the file
//! releases it too. A `SIGKILL` cannot run `Drop`, but the kernel releases
//! `flock` locks when the process dies, so a dead build never blocks the next
//! one. What can remain is the lock file with the dead pid, process-owned
//! temporary paths and a checkpoint: [`recover_build_root`] reports them and
//! removes the entries no live process owns.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The lock file in a build root.
pub const BUILD_LOCK_FILE: &str = "build.lock";
/// The checkpoint file an interrupted build leaves for a resume.
pub const CHECKPOINT_FILE: &str = "checkpoint.json";
/// The prefix of a process-owned temporary path.
pub const TEMP_PREFIX: &str = ".tmp-";

const PID_PREFIX: &str = "pid=";
const STARTED_PREFIX: &str = "started=";

/// An exclusive lock on a build root, released on drop.
#[derive(Debug)]
pub struct BuildGuard {
    file: File,
    path: PathBuf,
    pid: u32,
    started_unix: u64,
}

impl BuildGuard {
    /// Take the build lock under `root`, creating the directory if needed.
    ///
    /// The lock is non-blocking: a second build returns
    /// [`BuildError::Locked`] with the holder's metadata instead of waiting.
    pub fn acquire(root: impl AsRef<Path>) -> Result<Self, BuildError> {
        let root = root.as_ref();
        fs::create_dir_all(root).map_err(|source| BuildError::io(root, "create", source))?;
        let path = root.join(BUILD_LOCK_FILE);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| BuildError::io(&path, "open", source))?;
        match try_lock(&file) {
            Ok(true) => {}
            Ok(false) => {
                let (pid, started_unix) = read_metadata(&mut file);
                return Err(BuildError::Locked {
                    path,
                    pid,
                    started_unix,
                });
            }
            Err(source) => return Err(BuildError::io(&path, "lock", source)),
        }
        let pid = std::process::id();
        let started_unix = super::unix_now();
        write_metadata(&mut file, pid, started_unix)
            .map_err(|source| BuildError::io(&path, "write", source))?;
        Ok(BuildGuard {
            file,
            path,
            pid,
            started_unix,
        })
    }

    /// The lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The pid recorded in the lock file.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The start time recorded in the lock file, in Unix seconds.
    pub fn started_unix(&self) -> u64 {
        self.started_unix
    }
}

impl Drop for BuildGuard {
    fn drop(&mut self) {
        // Closing the file would release the lock too; unlocking first is
        // explicit and keeps the file in place. The file is never removed:
        // another process may already hold a descriptor for it.
        let _ = unlock(&self.file);
    }
}

/// A resume point written by a build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    /// The build phase that was running.
    pub phase: String,
    /// The process that wrote it.
    pub pid: u32,
    /// The Unix time it was written.
    pub updated_unix: u64,
}

impl Checkpoint {
    /// Read `<root>/checkpoint.json`; `None` when there is no file.
    pub fn load(root: &Path) -> Result<Option<Self>, BuildError> {
        let path = root.join(CHECKPOINT_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text)
                    .map(Some)
                    .map_err(|error| BuildError::Checkpoint {
                        path,
                        reason: error.to_string(),
                    })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(BuildError::io(&path, "read", source)),
        }
    }

    /// Write the checkpoint atomically through a process-owned temporary path.
    pub fn save(&self, root: &Path) -> Result<(), BuildError> {
        let path = root.join(CHECKPOINT_FILE);
        let temp = temp_path(root, CHECKPOINT_FILE);
        let text = serde_json::to_string_pretty(self).map_err(|error| BuildError::Checkpoint {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        fs::write(&temp, text).map_err(|source| BuildError::io(&temp, "write", source))?;
        fs::rename(&temp, &path).map_err(|source| BuildError::io(&path, "replace", source))
    }
}

/// A temporary path owned by this process: `<root>/.tmp-<pid>-<label>`.
pub fn temp_path(root: &Path, label: &str) -> PathBuf {
    root.join(format!("{TEMP_PREFIX}{}-{label}", std::process::id()))
}

/// The state of the main build lock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LockState {
    /// There is no lock file.
    #[default]
    Absent,
    /// A process holds the lock.
    Live {
        pid: Option<u32>,
        started_unix: Option<u64>,
    },
    /// Nobody holds the lock; the file is left over.
    Stale {
        pid: Option<u32>,
        started_unix: Option<u64>,
    },
    /// The lock file exists but could not be inspected.
    Unreadable { reason: String },
}

/// What a leftover path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKind {
    /// A `*.lock` file.
    Lock,
    /// A `.tmp-<pid>-*` path.
    Temp,
}

/// Whether an owner still holds a leftover path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryState {
    /// A process still owns it; it was kept.
    Live,
    /// No process owns it; it was reported and may be removed.
    Stale,
    /// Ownership could not be determined; it was kept.
    Unknown,
}

/// One leftover path found in a build root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEntry {
    /// The leftover path.
    pub path: PathBuf,
    /// What the path is.
    pub kind: RecoveryKind,
    /// The pid recorded in the name or metadata, when known.
    pub owner: Option<u32>,
    /// Whether an owner still holds it.
    pub state: RecoveryState,
}

/// The checkpoint file, parsed or not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CheckpointState {
    /// There is no checkpoint.
    #[default]
    Absent,
    /// A valid checkpoint left for a resume.
    Valid(Checkpoint),
    /// The checkpoint could not be read or parsed.
    Invalid { reason: String },
}

/// What an interrupted build left in a build root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// The state of the main build lock.
    pub build_lock: LockState,
    /// The other lock files and temporary paths, sorted by path.
    pub entries: Vec<RecoveryEntry>,
    /// The checkpoint left for a resume.
    pub checkpoint: CheckpointState,
    /// The paths removed by this call; empty when only inspecting.
    pub cleaned: Vec<PathBuf>,
}

/// Inspect a build root without changing it.
pub fn inspect_build_root(root: impl AsRef<Path>) -> Result<RecoveryReport, BuildError> {
    recover(root.as_ref(), false)
}

/// Inspect a build root and remove the stale locks and temporary paths.
///
/// A lock is removed only when `flock` succeeds on it, which means no process
/// holds it: the kernel releases a dead holder's lock. A temporary path is
/// removed only when the pid in its name is gone. The checkpoint is reported
/// but kept, because it is the resume point.
pub fn recover_build_root(root: impl AsRef<Path>) -> Result<RecoveryReport, BuildError> {
    recover(root.as_ref(), true)
}

fn recover(root: &Path, clean: bool) -> Result<RecoveryReport, BuildError> {
    let mut report = RecoveryReport::default();
    if !root.exists() {
        return Ok(report);
    }
    report.build_lock = handle_lock(&root.join(BUILD_LOCK_FILE), clean, &mut report.cleaned)?;
    report.checkpoint = inspect_checkpoint(root);
    let dir = fs::read_dir(root).map_err(|source| BuildError::io(root, "read", source))?;
    let mut paths = Vec::new();
    for entry in dir {
        let entry = entry.map_err(|source| BuildError::io(root, "read", source))?;
        paths.push(entry.path());
    }
    paths.sort();
    for path in paths {
        let Some(name) = path.file_name() else {
            continue;
        };
        if name == BUILD_LOCK_FILE || name == CHECKPOINT_FILE {
            continue;
        }
        if name.to_string_lossy().ends_with(".lock") {
            let state = handle_lock(&path, clean, &mut report.cleaned)?;
            let (state, owner) = match state {
                LockState::Live { pid, .. } => (RecoveryState::Live, pid),
                LockState::Stale { pid, .. } => (RecoveryState::Stale, pid),
                LockState::Unreadable { .. } => (RecoveryState::Unknown, None),
                LockState::Absent => continue,
            };
            report.entries.push(RecoveryEntry {
                path,
                kind: RecoveryKind::Lock,
                owner,
                state,
            });
        } else if name.to_string_lossy().starts_with(TEMP_PREFIX) {
            report
                .entries
                .push(handle_temp(&path, clean, &mut report.cleaned)?);
        }
    }
    Ok(report)
}

/// Inspect one lock file. When `clean` is set and the lock is stale, the file
/// is removed while this call holds the lock, so no other process can take it
/// in between.
fn handle_lock(
    path: &Path,
    clean: bool,
    cleaned: &mut Vec<PathBuf>,
) -> Result<LockState, BuildError> {
    let mut file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(LockState::Absent),
        Err(error) => {
            return Ok(LockState::Unreadable {
                reason: error.to_string(),
            })
        }
    };
    match try_lock(&file) {
        Ok(true) => {
            let (pid, started_unix) = read_metadata(&mut file);
            if clean {
                fs::remove_file(path).map_err(|source| BuildError::io(path, "remove", source))?;
                cleaned.push(path.to_path_buf());
            }
            let _ = unlock(&file);
            Ok(LockState::Stale { pid, started_unix })
        }
        Ok(false) => {
            let (pid, started_unix) = read_metadata(&mut file);
            Ok(LockState::Live { pid, started_unix })
        }
        Err(error) => Ok(LockState::Unreadable {
            reason: error.to_string(),
        }),
    }
}

/// Inspect one process-owned temporary path.
fn handle_temp(
    path: &Path,
    clean: bool,
    cleaned: &mut Vec<PathBuf>,
) -> Result<RecoveryEntry, BuildError> {
    let owner = path.file_name().and_then(parse_temp_pid);
    let state = match owner {
        Some(pid) => match process_alive(pid) {
            Some(true) => RecoveryState::Live,
            Some(false) => RecoveryState::Stale,
            None => RecoveryState::Unknown,
        },
        None => RecoveryState::Unknown,
    };
    if clean && state == RecoveryState::Stale {
        remove_path(path)?;
        cleaned.push(path.to_path_buf());
    }
    Ok(RecoveryEntry {
        path: path.to_path_buf(),
        kind: RecoveryKind::Temp,
        owner,
        state,
    })
}

fn remove_path(path: &Path) -> Result<(), BuildError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| BuildError::io(path, "inspect", source))?;
    if metadata.is_dir() {
        fs::remove_dir_all(path).map_err(|source| BuildError::io(path, "remove", source))
    } else {
        fs::remove_file(path).map_err(|source| BuildError::io(path, "remove", source))
    }
}

fn inspect_checkpoint(root: &Path) -> CheckpointState {
    let path = root.join(CHECKPOINT_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(checkpoint) => CheckpointState::Valid(checkpoint),
            Err(error) => CheckpointState::Invalid {
                reason: format!("{}: {error}", path.display()),
            },
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CheckpointState::Absent,
        Err(error) => CheckpointState::Invalid {
            reason: format!("{}: {error}", path.display()),
        },
    }
}

/// The pid in a `.tmp-<pid>-*` name.
fn parse_temp_pid(name: &OsStr) -> Option<u32> {
    let name = name.to_str()?;
    let rest = name.strip_prefix(TEMP_PREFIX)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Whether `pid` names a live process.
///
/// `None` means it could not be determined. A zombie counts as alive; a
/// waited-for child is gone.
fn process_alive(pid: u32) -> Option<bool> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    if pid <= 0 {
        return None;
    }
    // Safety: kill with signal 0 only checks the process.
    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return Some(true);
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => Some(false),
        Some(libc::EPERM) => Some(true),
        _ => None,
    }
}

/// Try to take an exclusive `flock` without blocking.
///
/// `flock` locks belong to the open file description, and the kernel drops
/// them when the last descriptor closes, including when the holder is killed
/// with `SIGKILL`. A successful lock therefore means no process owns the file.
fn try_lock(file: &File) -> std::io::Result<bool> {
    // Safety: the descriptor is open for the lifetime of `file`.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => Ok(false),
        _ => Err(error),
    }
}

fn unlock(file: &File) -> std::io::Result<()> {
    // Safety: the descriptor is open for the lifetime of `file`.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn write_metadata(file: &mut File, pid: u32, started_unix: u64) -> std::io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    write!(file, "{PID_PREFIX}{pid}\n{STARTED_PREFIX}{started_unix}\n")?;
    file.flush()
}

fn read_metadata(file: &mut File) -> (Option<u32>, Option<u64>) {
    let mut text = String::new();
    if file.seek(SeekFrom::Start(0)).is_err() || file.read_to_string(&mut text).is_err() {
        return (None, None);
    }
    parse_metadata(&text)
}

fn parse_metadata(text: &str) -> (Option<u32>, Option<u64>) {
    let mut pid = None;
    let mut started_unix = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix(PID_PREFIX) {
            pid = value.trim().parse().ok();
        } else if let Some(value) = line.strip_prefix(STARTED_PREFIX) {
            started_unix = value.trim().parse().ok();
        }
    }
    (pid, started_unix)
}

/// One build guard, recovery or checkpoint error.
#[derive(Debug)]
pub enum BuildError {
    /// Another build holds the lock.
    Locked {
        path: PathBuf,
        pid: Option<u32>,
        started_unix: Option<u64>,
    },
    /// The checkpoint is not valid JSON.
    Checkpoint { path: PathBuf, reason: String },
    /// A filesystem operation failed.
    Io {
        path: PathBuf,
        action: &'static str,
        source: std::io::Error,
    },
}

impl BuildError {
    fn io(path: impl AsRef<Path>, action: &'static str, source: std::io::Error) -> Self {
        BuildError::Io {
            path: path.as_ref().to_path_buf(),
            action,
            source,
        }
    }
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::Locked {
                path,
                pid,
                started_unix,
            } => {
                write!(f, "another build holds the lock {}", path.display())?;
                if let Some(pid) = pid {
                    write!(f, " (pid {pid}")?;
                    if let Some(started) = started_unix {
                        write!(f, ", started {started}")?;
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            BuildError::Checkpoint { path, reason } => {
                write!(f, "invalid checkpoint {}: {reason}", path.display())
            }
            BuildError::Io {
                path,
                action,
                source,
            } => write!(f, "could not {action} {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BuildError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
