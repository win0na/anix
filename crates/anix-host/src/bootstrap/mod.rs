//! Sealed bootstrap archive handling for the embedded iOS userland.
//!
//! A bootstrap is a sealed tar archive plus a [`Manifest`] that pins the
//! archive SHA-256, the manifest schema, the userland version and the file
//! list. The archive is verified before it is used, extracted into a staging
//! directory, and activated by atomically switching the `current` symlink.
//!
//! Every version lives in `<root>/bootstrap/<version>` and is kept alive by a
//! GC root under `<root>/gc-roots`, so the previous version survives for
//! rollback and versions nothing references can be pruned. The pointer and GC
//! root switches are symlink replacements, which are atomic on a Unix
//! filesystem.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod pack;

/// The bootstrap manifest schema this build reads.
pub const SCHEMA_VERSION: u32 = 1;

/// The manifest file stored inside every version directory.
pub const MANIFEST_FILE: &str = "manifest.json";

/// The longest version name, in bytes.
pub const MAX_VERSION_LEN: usize = 64;

const CURRENT: &str = "current";
const PREVIOUS: &str = "previous";
const GC_ROOT_PREFIX: &str = "bootstrap-";
const STAGING_PREFIX: &str = ".staging-";

/// Counter that keeps staging and temporary names unique within a process.
static NAME_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A collision-free suffix built from the process id, the clock in
/// nanoseconds and a per-process counter.
fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = NAME_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{counter}", std::process::id())
}

/// One sealed userland version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The userland version. It is also the version directory name.
    pub version: String,
    /// The manifest schema version.
    pub schema_version: u32,
    /// The lowercase or uppercase hex SHA-256 of the sealed archive.
    pub archive_sha256: String,
    /// Every file the archive must contain.
    pub files: Vec<BootstrapFile>,
}

/// One file in a sealed archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapFile {
    /// The canonical relative path, with `/` separators.
    pub path: String,
    /// The file size in bytes.
    pub size: u64,
}

impl Manifest {
    /// Build a manifest for `archive` from its file list.
    pub fn new(version: impl Into<String>, archive: &[u8], files: Vec<BootstrapFile>) -> Self {
        let digest = Sha256::digest(archive);
        Manifest {
            version: version.into(),
            schema_version: SCHEMA_VERSION,
            archive_sha256: hex(&digest[..]),
            files,
        }
    }

    /// Parse a manifest from JSON.
    pub fn parse(text: &str) -> Result<Self, BootstrapError> {
        serde_json::from_str(text).map_err(|error| BootstrapError::ManifestJson {
            source: error.to_string(),
        })
    }

    /// Serialize the manifest as pretty JSON.
    pub fn to_json(&self) -> Result<String, BootstrapError> {
        serde_json::to_string_pretty(self).map_err(|error| BootstrapError::ManifestJson {
            source: error.to_string(),
        })
    }

    /// Read a manifest stored at `path`.
    pub fn load(path: &Path) -> Result<Self, BootstrapError> {
        let text =
            fs::read_to_string(path).map_err(|source| BootstrapError::io(path, "read", source))?;
        Self::parse(&text)
    }

    /// Write the manifest to `path`.
    pub fn save(&self, path: &Path) -> Result<(), BootstrapError> {
        let text = self.to_json()?;
        fs::write(path, text).map_err(|source| BootstrapError::io(path, "write", source))
    }

    /// The decoded archive SHA-256.
    pub fn archive_hash(&self) -> Result<[u8; 32], BootstrapError> {
        parse_sha256(&self.archive_sha256)
    }

    /// The sum of the file sizes, saturating at `u64::MAX`.
    pub fn total_size(&self) -> u64 {
        self.files
            .iter()
            .fold(0u64, |total, file| total.saturating_add(file.size))
    }

    /// Check the schema, version, hash format and file list.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        check_schema(self.schema_version)?;
        check_version(&self.version)?;
        self.archive_hash()?;
        let mut seen = BTreeSet::new();
        for file in &self.files {
            let normalized =
                normalize_relative(&file.path).ok_or_else(|| BootstrapError::ManifestPath {
                    path: file.path.clone(),
                    reason: "expected a relative path with no `..`".to_string(),
                })?;
            if normalized != file.path {
                return Err(BootstrapError::ManifestPath {
                    path: file.path.clone(),
                    reason: "expected a canonical path without `./`, `//` or a trailing slash"
                        .to_string(),
                });
            }
            if file.path == MANIFEST_FILE {
                return Err(BootstrapError::ManifestPath {
                    path: file.path.clone(),
                    reason: "the path is reserved for the stored manifest".to_string(),
                });
            }
            if !seen.insert(file.path.as_str()) {
                return Err(BootstrapError::ManifestPath {
                    path: file.path.clone(),
                    reason: "duplicate path".to_string(),
                });
            }
        }
        Ok(())
    }

    /// Check that `archive` matches the sealed hash.
    pub fn verify_archive(&self, archive: &[u8]) -> Result<(), BootstrapError> {
        let expected = self.archive_hash()?;
        let found = Sha256::digest(archive);
        if expected[..] != found[..] {
            return Err(BootstrapError::HashMismatch {
                expected: hex(&expected),
                found: hex(&found[..]),
            });
        }
        Ok(())
    }
}

/// What [`Installer::install`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    /// The version now active.
    pub version: String,
    /// The version that was active before, kept for rollback.
    pub previous: Option<String>,
    /// Whether the archive was extracted. It is false when the version was
    /// already installed and only the pointers moved.
    pub extracted: bool,
}

/// What [`Installer::rollback`] switched between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switch {
    /// The version that was active before the switch.
    pub from: Option<String>,
    /// The version now active.
    pub to: String,
}

/// Installs, activates, rolls back and prunes bootstrap versions under a root.
///
/// The installer assumes a single writer at a time.
#[derive(Debug, Clone)]
pub struct Installer {
    root: PathBuf,
}

impl Installer {
    /// An installer rooted at `root`, typically the app's data directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Installer { root: root.into() }
    }

    /// The installation root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<root>/bootstrap`, which holds the version directories and pointers.
    pub fn bootstrap_dir(&self) -> PathBuf {
        self.root.join("bootstrap")
    }

    /// `<root>/bootstrap/<version>`.
    pub fn version_dir(&self, version: &str) -> PathBuf {
        self.bootstrap_dir().join(version)
    }

    fn current_pointer(&self) -> PathBuf {
        self.bootstrap_dir().join(CURRENT)
    }

    fn previous_pointer(&self) -> PathBuf {
        self.bootstrap_dir().join(PREVIOUS)
    }

    fn gc_root(&self, name: &str) -> PathBuf {
        self.root
            .join("gc-roots")
            .join(format!("{GC_ROOT_PREFIX}{name}"))
    }

    /// The active version, if any.
    pub fn current_version(&self) -> Result<Option<String>, BootstrapError> {
        self.read_pointer(&self.current_pointer())
    }

    /// Verify, extract, activate and GC-root `manifest`.
    ///
    /// The archive must leave at least `reserve_bytes` free on the filesystem
    /// after the extracted files. The version that was active is kept for
    /// [`Installer::rollback`].
    pub fn install(
        &self,
        manifest: &Manifest,
        archive: &[u8],
        reserve_bytes: u64,
    ) -> Result<Install, BootstrapError> {
        manifest.validate()?;
        manifest.verify_archive(archive)?;

        let version = manifest.version.clone();
        let dir = self.version_dir(&version);
        let current = self.current_version()?;
        // Reinstalling the active version must not forget the older rollback
        // target.
        let previous = if current.as_deref() == Some(version.as_str()) {
            self.read_pointer(&self.previous_pointer())?
        } else {
            current
        };

        if dir.is_dir() {
            let stored = Manifest::load(&dir.join(MANIFEST_FILE))?;
            if stored != *manifest {
                return Err(BootstrapError::VersionConflict { version });
            }
            self.activate(&version, previous.as_deref())?;
            return Ok(Install {
                version,
                previous,
                extracted: false,
            });
        }
        if dir.symlink_metadata().is_ok() {
            return Err(BootstrapError::io(
                &dir,
                "inspect",
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "the version path is not a directory",
                ),
            ));
        }

        fs::create_dir_all(self.bootstrap_dir())
            .map_err(|source| BootstrapError::io(self.bootstrap_dir(), "create", source))?;
        let available = available_space(&self.root)?;
        let required = manifest.total_size().saturating_add(reserve_bytes);
        check_space(required, available)?;

        let staging = self
            .bootstrap_dir()
            .join(format!("{STAGING_PREFIX}{version}-{}", unique_suffix()));
        if staging.symlink_metadata().is_ok() {
            return Err(BootstrapError::io(
                &staging,
                "inspect",
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "a staging directory from an earlier run is still there",
                ),
            ));
        }
        extract_verified(archive, manifest, &staging)?;
        manifest.save(&staging.join(MANIFEST_FILE))?;
        if let Err(source) = fs::rename(&staging, &dir) {
            let _ = fs::remove_dir_all(&staging);
            return Err(BootstrapError::io(&dir, "install", source));
        }
        self.activate(&version, previous.as_deref())?;
        Ok(Install {
            version,
            previous,
            extracted: true,
        })
    }

    /// Switch back to the version that was active before the last install.
    ///
    /// The pointers swap, so a second rollback returns to where it started.
    pub fn rollback(&self) -> Result<Switch, BootstrapError> {
        let current = self.current_version()?;
        let previous = self.read_pointer(&self.previous_pointer())?;
        let Some(previous) = previous else {
            return Err(BootstrapError::NoPrevious);
        };
        if !self.version_dir(&previous).is_dir() {
            return Err(BootstrapError::MissingVersion { version: previous });
        }
        self.activate(&previous, current.as_deref())?;
        Ok(Switch {
            from: current,
            to: previous,
        })
    }

    /// Remove every version that no pointer or GC root references.
    ///
    /// Stale `.staging-*` entries left by interrupted extractions are removed
    /// too, without being reported as versions. The removed versions are
    /// returned sorted. A GC root whose version is gone is removed too.
    ///
    /// Do not run cleanup while an install is extracting: the installer
    /// assumes a single writer at a time.
    pub fn cleanup(&self) -> Result<Vec<String>, BootstrapError> {
        let referenced = self.referenced_versions()?;
        let dir = self.bootstrap_dir();
        let mut removed = Vec::new();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(removed),
            Err(source) => return Err(BootstrapError::io(&dir, "read", source)),
        };
        for entry in entries {
            let entry = entry.map_err(|source| BootstrapError::io(&dir, "read", source))?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with(STAGING_PREFIX) {
                let path = entry.path();
                let file_type = entry
                    .file_type()
                    .map_err(|source| BootstrapError::io(&path, "inspect", source))?;
                if file_type.is_dir() {
                    fs::remove_dir_all(&path)
                        .map_err(|source| BootstrapError::io(&path, "remove", source))?;
                } else {
                    fs::remove_file(&path)
                        .map_err(|source| BootstrapError::io(&path, "remove", source))?;
                }
                continue;
            }
            if name == CURRENT || name == PREVIOUS || name.starts_with('.') {
                continue;
            }
            if referenced.contains(&name) {
                continue;
            }
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|source| BootstrapError::io(&path, "inspect", source))?;
            if !file_type.is_dir() {
                continue;
            }
            fs::remove_dir_all(&path)
                .map_err(|source| BootstrapError::io(&path, "remove", source))?;
            removed.push(name);
        }
        removed.sort();
        Ok(removed)
    }

    /// Point `current` at `version` and remember `previous` for rollback.
    fn activate(&self, version: &str, previous: Option<&str>) -> Result<(), BootstrapError> {
        // The GC roots move first: a version a pointer may name is never
        // collectable.
        self.set_link(
            &self.gc_root(CURRENT),
            &Path::new("../bootstrap").join(version),
        )?;
        match previous {
            Some(previous) => self.set_link(
                &self.gc_root(PREVIOUS),
                &Path::new("../bootstrap").join(previous),
            )?,
            None => self.remove_link(&self.gc_root(PREVIOUS))?,
        }
        self.set_link(&self.current_pointer(), Path::new(version))?;
        match previous {
            Some(previous) => self.set_link(&self.previous_pointer(), Path::new(previous))?,
            None => self.remove_link(&self.previous_pointer())?,
        }
        Ok(())
    }

    /// The versions kept alive by the pointers and the GC roots.
    fn referenced_versions(&self) -> Result<BTreeSet<String>, BootstrapError> {
        let mut versions = BTreeSet::new();
        for pointer in [self.current_pointer(), self.previous_pointer()] {
            if let Some(version) = self.read_pointer(&pointer)? {
                versions.insert(version);
            }
        }
        let dir = self.root.join("gc-roots");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(versions),
            Err(source) => return Err(BootstrapError::io(&dir, "read", source)),
        };
        for entry in entries {
            let entry = entry.map_err(|source| BootstrapError::io(&dir, "read", source))?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Some(version) = name.strip_prefix(GC_ROOT_PREFIX) else {
                continue;
            };
            if self.version_dir(version).is_dir() {
                versions.insert(version.to_string());
            } else {
                let path = entry.path();
                fs::remove_file(&path)
                    .map_err(|source| BootstrapError::io(&path, "remove", source))?;
            }
        }
        Ok(versions)
    }

    fn read_pointer(&self, link: &Path) -> Result<Option<String>, BootstrapError> {
        match fs::read_link(link) {
            Ok(target) => {
                let mut components = target.components();
                let version = match (components.next(), components.next()) {
                    (Some(Component::Normal(name)), None) => name.to_str().map(str::to_string),
                    _ => None,
                };
                version.map(Some).ok_or_else(|| BootstrapError::BadPointer {
                    path: link.to_path_buf(),
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(BootstrapError::io(link, "read", source)),
        }
    }

    /// Replace `link` with a symlink to `target` atomically.
    fn set_link(&self, link: &Path, target: &Path) -> Result<(), BootstrapError> {
        let parent = link.parent().expect("a link always has a parent");
        fs::create_dir_all(parent)
            .map_err(|source| BootstrapError::io(parent, "create", source))?;
        let name = link
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("link");
        let tmp = parent.join(format!(".{name}.tmp-{}", unique_suffix()));
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(BootstrapError::io(&tmp, "remove", source)),
        }
        std::os::unix::fs::symlink(target, &tmp)
            .map_err(|source| BootstrapError::io(&tmp, "create", source))?;
        fs::rename(&tmp, link).map_err(|source| BootstrapError::io(link, "replace", source))
    }

    fn remove_link(&self, link: &Path) -> Result<(), BootstrapError> {
        match fs::remove_file(link) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(BootstrapError::io(link, "remove", source)),
        }
    }
}

/// Verify, extract into `staging`, and remove the staging directory on error.
fn extract_verified(
    archive: &[u8],
    manifest: &Manifest,
    staging: &Path,
) -> Result<(), BootstrapError> {
    fs::create_dir_all(staging).map_err(|source| BootstrapError::io(staging, "create", source))?;
    let result = extract_entries(archive, manifest, staging);
    if result.is_err() {
        let _ = fs::remove_dir_all(staging);
    }
    result
}

/// Extract the archive entries and check them against the manifest file list.
fn extract_entries(
    archive: &[u8],
    manifest: &Manifest,
    staging: &Path,
) -> Result<(), BootstrapError> {
    let expected: BTreeMap<&str, u64> = manifest
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.size))
        .collect();
    let mut found: BTreeMap<String, u64> = BTreeMap::new();
    let mut tar = tar::Archive::new(Cursor::new(archive));
    let entries = tar.entries().map_err(|source| BootstrapError::Archive {
        source: source.to_string(),
    })?;
    for entry in entries {
        let mut entry = entry.map_err(|source| BootstrapError::Archive {
            source: source.to_string(),
        })?;
        let kind = entry.header().entry_type();
        // A global pax header is metadata for the entries after it.
        if kind == tar::EntryType::XGlobalHeader {
            continue;
        }
        let raw = entry.path().map_err(|source| BootstrapError::Archive {
            source: source.to_string(),
        })?;
        let Some(raw) = raw.to_str() else {
            return Err(BootstrapError::UnsafeEntry {
                path: format!("{raw:?}"),
            });
        };
        // `tar -C dir -cf - .` starts with the extraction root itself.
        if kind == tar::EntryType::Directory && (raw == "." || raw == "./") {
            continue;
        }
        let path = normalize_relative(raw).ok_or_else(|| BootstrapError::UnsafeEntry {
            path: raw.to_string(),
        })?;
        match kind {
            tar::EntryType::Directory => {
                let dir = staging.join(&path);
                fs::create_dir_all(&dir)
                    .map_err(|source| BootstrapError::io(&dir, "create", source))?;
            }
            tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::GNUSparse => {
                if found.contains_key(&path) {
                    return Err(BootstrapError::DuplicateEntry { path });
                }
                let mode = entry.header().mode().unwrap_or(0o644);
                let mut data = Vec::new();
                entry
                    .read_to_end(&mut data)
                    .map_err(|source| BootstrapError::Archive {
                        source: source.to_string(),
                    })?;
                let target = staging.join(&path);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|source| BootstrapError::io(parent, "create", source))?;
                }
                fs::write(&target, &data)
                    .map_err(|source| BootstrapError::io(&target, "write", source))?;
                use std::os::unix::fs::PermissionsExt;
                let permissions = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
                fs::set_permissions(&target, fs::Permissions::from_mode(permissions))
                    .map_err(|source| BootstrapError::io(&target, "chmod", source))?;
                found.insert(path, data.len() as u64);
            }
            other => {
                return Err(BootstrapError::UnsupportedEntry {
                    path,
                    kind: format!("{other:?}"),
                });
            }
        }
    }
    for (path, size) in &expected {
        match found.get(*path) {
            None => {
                return Err(BootstrapError::MissingFile {
                    path: (*path).to_string(),
                })
            }
            Some(found_size) if found_size != size => {
                return Err(BootstrapError::FileSize {
                    path: (*path).to_string(),
                    expected: *size,
                    found: *found_size,
                });
            }
            Some(_) => {}
        }
    }
    for path in found.keys() {
        if !expected.contains_key(path.as_str()) {
            return Err(BootstrapError::UnexpectedFile { path: path.clone() });
        }
    }
    Ok(())
}

/// Reject an extraction that does not fit.
fn check_space(required: u64, available: u64) -> Result<(), BootstrapError> {
    if available < required {
        return Err(BootstrapError::NoSpace {
            required,
            available,
        });
    }
    Ok(())
}

/// Free bytes for unprivileged users on the filesystem holding `path`.
fn available_space(path: &Path) -> Result<u64, BootstrapError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        BootstrapError::io(
            path,
            "stat",
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the path contains a NUL byte",
            ),
        )
    })?;
    // Safety: c_path is a valid NUL-terminated string and stat is a valid
    // out-parameter for statvfs.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if result != 0 {
        return Err(BootstrapError::io(
            path,
            "stat",
            std::io::Error::last_os_error(),
        ));
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    Ok((stat.f_bavail as u64).saturating_mul(block_size as u64))
}

fn check_schema(found: u32) -> Result<(), BootstrapError> {
    if found == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(BootstrapError::SchemaMismatch {
            found,
            supported: SCHEMA_VERSION,
        })
    }
}

fn check_version(version: &str) -> Result<(), BootstrapError> {
    let reason = if version.is_empty() {
        Some("it is empty")
    } else if version.len() > MAX_VERSION_LEN {
        Some("it is too long")
    } else if version == CURRENT || version == PREVIOUS {
        Some("it is reserved for a pointer")
    } else if version.starts_with('.') {
        Some("it starts with a dot")
    } else if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        Some("it may only contain ASCII letters, digits, `.`, `-`, `_` and `+`")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(BootstrapError::InvalidVersion {
            version: version.to_string(),
            reason: reason.to_string(),
        }),
        None => Ok(()),
    }
}

/// Normalize a relative `/`-separated path, rejecting anything that could
/// escape the extraction root.
fn normalize_relative(path: &str) -> Option<String> {
    if path.is_empty() || path.contains('\0') || path.contains('\\') {
        return None;
    }
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str()?;
                if part.is_empty() {
                    return None;
                }
                parts.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn parse_sha256(value: &str) -> Result<[u8; 32], BootstrapError> {
    let invalid = || BootstrapError::HashFormat {
        value: value.to_string(),
    };
    if value.len() != 64 {
        return Err(invalid());
    }
    let mut hash = [0u8; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
        hash[index] = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
    }
    Ok(hash)
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// One bootstrap error.
#[derive(Debug)]
pub enum BootstrapError {
    /// The manifest schema is not the one this build reads.
    SchemaMismatch { found: u32, supported: u32 },
    /// The version is not a safe directory name.
    InvalidVersion { version: String, reason: String },
    /// The archive hash in the manifest is not 64 hex characters.
    HashFormat { value: String },
    /// The archive does not match the manifest hash.
    HashMismatch { expected: String, found: String },
    /// The manifest file list names an unsafe, reserved or duplicate path.
    ManifestPath { path: String, reason: String },
    /// The manifest is not valid JSON.
    ManifestJson { source: String },
    /// An archive entry path could escape the extraction root.
    UnsafeEntry { path: String },
    /// An archive entry is not a regular file or directory.
    UnsupportedEntry { path: String, kind: String },
    /// A file appears twice in the archive.
    DuplicateEntry { path: String },
    /// The archive omitted a file the manifest lists.
    MissingFile { path: String },
    /// The archive has a file the manifest does not list.
    UnexpectedFile { path: String },
    /// An extracted file has the wrong size.
    FileSize {
        path: String,
        expected: u64,
        found: u64,
    },
    /// The archive is not a readable tar.
    Archive { source: String },
    /// A filesystem operation failed.
    Io {
        path: PathBuf,
        action: &'static str,
        source: std::io::Error,
    },
    /// The version is already installed with a different manifest.
    VersionConflict { version: String },
    /// There is not enough free space for the extraction.
    NoSpace { required: u64, available: u64 },
    /// There is no previous version to roll back to.
    NoPrevious,
    /// A pointer names a version that is not installed.
    MissingVersion { version: String },
    /// A pointer is not a single version name.
    BadPointer { path: PathBuf },
}

impl BootstrapError {
    fn io(path: impl AsRef<Path>, action: &'static str, source: std::io::Error) -> Self {
        BootstrapError::Io {
            path: path.as_ref().to_path_buf(),
            action,
            source,
        }
    }
}

impl fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootstrapError::SchemaMismatch { found, supported } => write!(
                f,
                "bootstrap manifest schema {found} is not supported; this build reads schema {supported}"
            ),
            BootstrapError::InvalidVersion { version, reason } => {
                write!(f, "invalid bootstrap version {version:?}: {reason}")
            }
            BootstrapError::HashFormat { value } => write!(
                f,
                "invalid archive SHA-256 {value:?}: expected 64 hex characters"
            ),
            BootstrapError::HashMismatch { expected, found } => write!(
                f,
                "bootstrap archive does not match the manifest: expected SHA-256 {expected}, found {found}"
            ),
            BootstrapError::ManifestPath { path, reason } => {
                write!(f, "invalid manifest file path {path:?}: {reason}")
            }
            BootstrapError::ManifestJson { source } => {
                write!(f, "invalid bootstrap manifest: {source}")
            }
            BootstrapError::UnsafeEntry { path } => write!(
                f,
                "bootstrap archive entry {path:?} is not a safe relative path"
            ),
            BootstrapError::UnsupportedEntry { path, kind } => write!(
                f,
                "bootstrap archive entry {path:?} has the unsupported type {kind}"
            ),
            BootstrapError::DuplicateEntry { path } => {
                write!(f, "bootstrap archive contains {path:?} twice")
            }
            BootstrapError::MissingFile { path } => {
                write!(f, "bootstrap archive is missing {path:?}")
            }
            BootstrapError::UnexpectedFile { path } => write!(
                f,
                "bootstrap archive contains {path:?}, which the manifest does not list"
            ),
            BootstrapError::FileSize {
                path,
                expected,
                found,
            } => write!(
                f,
                "bootstrap archive has {path:?} at {found} bytes; the manifest says {expected}"
            ),
            BootstrapError::Archive { source } => {
                write!(f, "bootstrap archive is not a readable tar: {source}")
            }
            BootstrapError::Io {
                path,
                action,
                source,
            } => write!(f, "could not {action} {}: {source}", path.display()),
            BootstrapError::VersionConflict { version } => write!(
                f,
                "bootstrap version {version} is already installed with a different manifest"
            ),
            BootstrapError::NoSpace {
                required,
                available,
            } => write!(
                f,
                "not enough space for the bootstrap: {required} bytes required, {available} available"
            ),
            BootstrapError::NoPrevious => {
                write!(f, "there is no previous bootstrap version to roll back to")
            }
            BootstrapError::MissingVersion { version } => {
                write!(f, "bootstrap version {version} is not installed")
            }
            BootstrapError::BadPointer { path } => write!(
                f,
                "bootstrap pointer {} does not name a version",
                path.display()
            ),
        }
    }
}

impl std::error::Error for BootstrapError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BootstrapError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
