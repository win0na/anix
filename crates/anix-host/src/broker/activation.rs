//! The ephemeral activation-value path.
//!
//! When trusted userspace activation needs decrypted values, the broker
//! writes them into a per-operation directory under a caller-provided
//! tmpfs-style location (for example `/run/anix/activation`). Each value is a
//! mode `0600` file in a mode `0700` directory, and [`ActivationValues`]
//! removes the files and the directory on drop, including when writing fails
//! halfway.
//!
//! This is not a boundary against guest root: the guest runs under one root,
//! so any process running as guest root during activation can read the
//! values. Untrusted builds run in a separate guest runtime without broker
//! access and without this mount. Values must never be written to guest home,
//! the guest store, or logs.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The mode of the per-operation directory.
pub const DIRECTORY_MODE: u32 = 0o700;
/// The mode of each value file.
pub const FILE_MODE: u32 = 0o600;
/// The longest value name, in bytes.
pub const MAX_NAME_BYTES: usize = 64;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// One written value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationEntry {
    name: String,
    path: PathBuf,
}

impl ActivationEntry {
    /// The caller-provided name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The activation values of one operation. Dropping it removes them.
#[derive(Debug)]
pub struct ActivationValues {
    root: PathBuf,
    entries: Vec<ActivationEntry>,
}

impl ActivationValues {
    /// Write `values` into a fresh directory under `base_dir`.
    ///
    /// `base_dir` must exist and be a directory; it is expected to be a tmpfs
    /// mount. Names are 1 to [`MAX_NAME_BYTES`] bytes of ASCII letters,
    /// digits, `-`, `_`, or `.`, must be unique, and may not be `.` or `..`.
    /// On any error, everything written so far is removed before returning.
    pub fn write(base_dir: &Path, values: &[(&str, &[u8])]) -> Result<Self, ActivationError> {
        if !base_dir.is_dir() {
            return Err(ActivationError::NotADirectory(base_dir.to_path_buf()));
        }
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = base_dir.join(format!("anix-activation-{}-{sequence}", std::process::id()));
        DirBuilder::new()
            .mode(DIRECTORY_MODE)
            .create(&root)
            .map_err(|source| ActivationError::io(&root, "create directory", source))?;
        // `mode` is filtered by the umask; enforce the exact mode. The
        // directory name is unique to this process, so the path is ours.
        fs::set_permissions(&root, fs::Permissions::from_mode(DIRECTORY_MODE))
            .map_err(|source| ActivationError::io(&root, "set directory mode", source))?;

        let mut this = ActivationValues {
            root,
            entries: Vec::new(),
        };
        let mut seen = BTreeSet::new();
        for (name, value) in values {
            validate_name(name)?;
            if !seen.insert(*name) {
                return Err(ActivationError::DuplicateName((*name).to_string()));
            }
            let path = this.root.join(name);
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(FILE_MODE)
                .open(&path)
                .map_err(|source| ActivationError::io(&path, "create", source))?;
            // Enforce the exact mode through the descriptor, so a permissive
            // umask cannot widen it and there is no path race.
            file.set_permissions(fs::Permissions::from_mode(FILE_MODE))
                .map_err(|source| ActivationError::io(&path, "set mode", source))?;
            file.write_all(value)
                .map_err(|source| ActivationError::io(&path, "write", source))?;
            file.flush()
                .map_err(|source| ActivationError::io(&path, "flush", source))?;
            this.entries.push(ActivationEntry {
                name: (*name).to_string(),
                path,
            });
        }
        Ok(this)
    }

    /// The per-operation directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The written values, in order.
    pub fn entries(&self) -> &[ActivationEntry] {
        &self.entries
    }

    /// The file for `name`, if written.
    pub fn path(&self, name: &str) -> Option<&Path> {
        self.entries
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.path.as_path())
    }

    /// Remove the values now and report a failure. Dropping also removes
    /// them, but ignores the error.
    pub fn remove(mut self) -> io::Result<()> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> io::Result<()> {
        let mut failure = None;
        while let Some(entry) = self.entries.last() {
            match fs::remove_file(&entry.path) {
                Ok(()) => {
                    self.entries.pop();
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.entries.pop();
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        if self.entries.is_empty() {
            // `remove_dir`, not `remove_dir_all`: an unexpected entry left in
            // the directory is reported instead of followed.
            match fs::remove_dir(&self.root) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    if failure.is_none() {
                        failure = Some(error);
                    }
                }
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for ActivationValues {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn validate_name(name: &str) -> Result<(), ActivationError> {
    if name.is_empty() {
        return Err(ActivationError::EmptyName);
    }
    if name.len() > MAX_NAME_BYTES
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(ActivationError::InvalidName(name.to_string()));
    }
    Ok(())
}

/// An activation-value failure.
#[derive(Debug)]
pub enum ActivationError {
    /// The base directory does not exist or is not a directory.
    NotADirectory(PathBuf),
    /// A value name is empty.
    EmptyName,
    /// A value name has forbidden bytes or is too long.
    InvalidName(String),
    /// A value name repeats.
    DuplicateName(String),
    /// A filesystem operation failed.
    Io {
        /// The path involved.
        path: PathBuf,
        /// What was attempted.
        action: &'static str,
        /// The underlying error.
        source: io::Error,
    },
}

impl ActivationError {
    fn io(path: &Path, action: &'static str, source: io::Error) -> Self {
        ActivationError::Io {
            path: path.to_path_buf(),
            action,
            source,
        }
    }
}

impl fmt::Display for ActivationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ActivationError::NotADirectory(path) => {
                write!(f, "{} is not a directory", path.display())
            }
            ActivationError::EmptyName => write!(f, "a value name is empty"),
            ActivationError::InvalidName(name) => write!(f, "invalid value name {name:?}"),
            ActivationError::DuplicateName(name) => write!(f, "duplicate value name {name:?}"),
            ActivationError::Io {
                path,
                action,
                source,
            } => write!(f, "cannot {action} {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for ActivationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ActivationError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
