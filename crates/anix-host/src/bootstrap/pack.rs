//! Deterministic packing for a sealed bootstrap archive.
//!
//! [`pack`] walks a source directory and produces the exact archive shape
//! [`Installer`](super::Installer) verifies: a GNU tar with sorted entries,
//! fixed metadata, and only regular files and directories. The manifest pins
//! the archive SHA-256 and the same file list, so a packed archive installs
//! without a second pass.
//!
//! Packing is reproducible: the same source tree always yields the same
//! archive bytes, whatever the file timestamps, owners or modes on the host.
//! File modes are reduced to the policy the installer itself applies: an
//! executable file is `0755`, everything else is `0644`, and directories are
//! `0755`.

use std::fs;
use std::io::Write as _;
use std::path::Path;

use super::{check_version, BootstrapError, BootstrapFile, Manifest, MANIFEST_FILE};

/// What [`pack`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    /// The sealed archive, as a GNU tar.
    pub archive: Vec<u8>,
    /// The manifest that describes `archive`.
    pub manifest: Manifest,
}

/// Pack `source` into a sealed archive and manifest.
///
/// `version` becomes the manifest version, and `schema_version` the manifest
/// schema. `source` may be any readable directory. Entries are sorted by
/// path; symlinks, devices, FIFOs and sockets are rejected, as is a file
/// named [`MANIFEST_FILE`] at the root, because the installer reserves it for
/// the stored manifest.
pub fn pack(source: &Path, version: &str, schema_version: u32) -> Result<Packed, BootstrapError> {
    check_version(version)?;
    let root =
        fs::canonicalize(source).map_err(|error| BootstrapError::io(source, "read", error))?;
    if !root.is_dir() {
        return Err(BootstrapError::io(
            &root,
            "read",
            std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "the bootstrap source is not a directory",
            ),
        ));
    }

    let mut entries = Vec::new();
    walk(&root, &root, "", &mut entries)?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));

    let mut builder = tar::Builder::new(Vec::new());
    let mut files = Vec::new();
    for entry in &entries {
        match entry.kind {
            Kind::Directory => append_directory(&mut builder, &entry.path)?,
            Kind::File => {
                let data = fs::read(&entry.full)
                    .map_err(|source| BootstrapError::io(&entry.full, "read", source))?;
                let executable = is_executable(&entry.full)?;
                append_file(&mut builder, &entry.path, &data, executable)?;
                files.push(BootstrapFile {
                    path: entry.path.clone(),
                    size: data.len() as u64,
                });
            }
        }
    }
    let archive = builder
        .into_inner()
        .map_err(|source| BootstrapError::Archive {
            source: source.to_string(),
        })?;
    let mut manifest = Manifest::new(version, &archive, files);
    manifest.schema_version = schema_version;
    Ok(Packed { archive, manifest })
}

/// Pack `source` and write the archive and manifest to `archive_path` and
/// `manifest_path`.
pub fn pack_to(
    source: &Path,
    version: &str,
    schema_version: u32,
    archive_path: &Path,
    manifest_path: &Path,
) -> Result<Packed, BootstrapError> {
    let packed = pack(source, version, schema_version)?;
    write_file(archive_path, &packed.archive)?;
    packed.manifest.save(manifest_path)?;
    Ok(packed)
}

struct Entry {
    path: String,
    full: std::path::PathBuf,
    kind: Kind,
}

enum Kind {
    Directory,
    File,
}

fn walk(
    root: &Path,
    dir: &Path,
    prefix: &str,
    entries: &mut Vec<Entry>,
) -> Result<(), BootstrapError> {
    use std::os::unix::fs::FileTypeExt;

    let read = fs::read_dir(dir).map_err(|source| BootstrapError::io(dir, "read", source))?;
    for entry in read {
        let entry = entry.map_err(|source| BootstrapError::io(dir, "read", source))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(BootstrapError::UnsafeEntry {
                path: format!("{name:?}"),
            });
        };
        if name.contains('\\') {
            return Err(BootstrapError::UnsafeEntry {
                path: name.to_string(),
            });
        }
        let path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        if path == MANIFEST_FILE {
            return Err(BootstrapError::ManifestPath {
                path,
                reason: "the path is reserved for the stored manifest".to_string(),
            });
        }
        let full = dir.join(name);
        let metadata = fs::symlink_metadata(&full)
            .map_err(|source| BootstrapError::io(&full, "inspect", source))?;
        let file_type = metadata.file_type();
        if file_type.is_dir() {
            entries.push(Entry {
                path: path.clone(),
                full: full.clone(),
                kind: Kind::Directory,
            });
            walk(root, &full, &path, entries)?;
        } else if file_type.is_file() {
            entries.push(Entry {
                path,
                full,
                kind: Kind::File,
            });
        } else if file_type.is_symlink() {
            // Resolve the link: one that leaves the source tree is unsafe,
            // and one that stays inside cannot be represented because the
            // installer only accepts files and directories.
            let target = fs::canonicalize(&full);
            if let Ok(target) = target {
                if !target.starts_with(root) {
                    return Err(BootstrapError::UnsafeEntry { path });
                }
            }
            return Err(BootstrapError::UnsupportedEntry {
                path,
                kind: "symlink".to_string(),
            });
        } else {
            let kind = if file_type.is_fifo() {
                "fifo"
            } else if file_type.is_socket() {
                "socket"
            } else if file_type.is_block_device() {
                "block device"
            } else if file_type.is_char_device() {
                "char device"
            } else {
                "special file"
            };
            return Err(BootstrapError::UnsupportedEntry {
                path,
                kind: kind.to_string(),
            });
        }
    }
    Ok(())
}

fn is_executable(path: &Path) -> Result<bool, BootstrapError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata =
        fs::metadata(path).map_err(|source| BootstrapError::io(path, "inspect", source))?;
    Ok(metadata.permissions().mode() & 0o111 != 0)
}

fn append_directory(
    builder: &mut tar::Builder<Vec<u8>>,
    path: &str,
) -> Result<(), BootstrapError> {
    let mut header = sealed_header();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_size(0);
    header.set_mode(0o755);
    builder
        .append_data(&mut header, path, std::io::empty())
        .map_err(|source| BootstrapError::Archive {
            source: source.to_string(),
        })
}

fn append_file(
    builder: &mut tar::Builder<Vec<u8>>,
    path: &str,
    data: &[u8],
    executable: bool,
) -> Result<(), BootstrapError> {
    let mut header = sealed_header();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(data.len() as u64);
    header.set_mode(if executable { 0o755 } else { 0o644 });
    builder
        .append_data(&mut header, path, data)
        .map_err(|source| BootstrapError::Archive {
            source: source.to_string(),
        })
}

/// A GNU header with every host-dependent field pinned.
fn sealed_header() -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header
}

fn write_file(path: &Path, data: &[u8]) -> Result<(), BootstrapError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|source| BootstrapError::io(parent, "create", source))?;
        }
    }
    let mut file = fs::File::create(path)
        .map_err(|source| BootstrapError::io(path, "create", source))?;
    file.write_all(data)
        .map_err(|source| BootstrapError::io(path, "write", source))
}

#[cfg(test)]
mod tests;
