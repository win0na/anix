//! Production bootstrap installer exposed through the C ABI.
//!
//! The caller supplies a manifest JSON document and a gzip-compressed sealed
//! tar archive. The manifest is parsed and validated first so its file list
//! bounds the decompressed archive, then the archive is verified, extracted
//! and activated by the `anix-host` installer.

use std::io::Read;
use std::path::Path;

use anix_host::bootstrap::{BootstrapError, Installer, Manifest};
use flate2::read::GzDecoder;

use crate::abi::AnixStatus;

/// Slack added to the decompressed archive bound for tar padding.
const ARCHIVE_SLACK_BYTES: u64 = 32 * 1024 * 1024;
/// Tar header and padding allowance for each manifest file entry.
const ENTRY_OVERHEAD_BYTES: u64 = 1024;
/// Hard cap on the decompressed archive size accepted for installation.
const MAX_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;

/// Derives the decompressed archive bound from the manifest.
///
/// Returns `BootstrapManifest` when the manifest sizes overflow `u64` or
/// exceed [`MAX_DECOMPRESSED_BYTES`], before any decoding or allocation.
fn decompression_limit(manifest: &Manifest) -> Result<u64, AnixStatus> {
    let overhead = (manifest.files.len() as u64)
        .checked_mul(ENTRY_OVERHEAD_BYTES)
        .ok_or(AnixStatus::BootstrapManifest)?;
    let mut total = overhead;
    for file in &manifest.files {
        total = total
            .checked_add(file.size)
            .ok_or(AnixStatus::BootstrapManifest)?;
    }
    let limit = total
        .checked_add(ARCHIVE_SLACK_BYTES)
        .ok_or(AnixStatus::BootstrapManifest)?;
    if limit > MAX_DECOMPRESSED_BYTES {
        return Err(AnixStatus::BootstrapManifest);
    }
    Ok(limit)
}

/// Parses `manifest_json`, decompresses `archive_gz` within a bound derived
/// from the manifest, and installs the sealed archive under `root`.
pub(crate) fn install_archive(
    root: &Path,
    manifest_json: &[u8],
    archive_gz: &[u8],
    reserve_bytes: u64,
) -> Result<(), AnixStatus> {
    let text = std::str::from_utf8(manifest_json).map_err(|_| AnixStatus::BootstrapManifest)?;
    let manifest = Manifest::parse(text).map_err(map_error)?;
    manifest.validate().map_err(map_error)?;

    let limit = decompression_limit(&manifest)?;
    let mut tar = Vec::new();
    // `limit` is at most 512 MiB, so `limit + 1` cannot overflow.
    GzDecoder::new(archive_gz)
        .take(limit + 1)
        .read_to_end(&mut tar)
        .map_err(|_| AnixStatus::BootstrapArchive)?;
    if tar.len() as u64 > limit {
        return Err(AnixStatus::BootstrapArchive);
    }

    Installer::new(root)
        .install(&manifest, &tar, reserve_bytes)
        .map(|_| ())
        .map_err(map_error)
}

fn map_error(error: BootstrapError) -> AnixStatus {
    match error {
        BootstrapError::SchemaMismatch { .. }
        | BootstrapError::InvalidVersion { .. }
        | BootstrapError::HashFormat { .. }
        | BootstrapError::ManifestPath { .. }
        | BootstrapError::ManifestJson { .. } => AnixStatus::BootstrapManifest,
        BootstrapError::HashMismatch { .. }
        | BootstrapError::UnsafeEntry { .. }
        | BootstrapError::UnsupportedEntry { .. }
        | BootstrapError::DuplicateEntry { .. }
        | BootstrapError::MissingFile { .. }
        | BootstrapError::UnexpectedFile { .. }
        | BootstrapError::FileSize { .. }
        | BootstrapError::Archive { .. } => AnixStatus::BootstrapArchive,
        BootstrapError::NoSpace { .. } => AnixStatus::BootstrapNoSpace,
        BootstrapError::VersionConflict { .. } => AnixStatus::BootstrapConflict,
        BootstrapError::Io { .. }
        | BootstrapError::NoPrevious
        | BootstrapError::MissingVersion { .. }
        | BootstrapError::BadPointer { .. } => AnixStatus::BootstrapIo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::TempDir;
    use anix_host::bootstrap::pack::pack;
    use anix_host::bootstrap::{BootstrapFile, SCHEMA_VERSION};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn packed_image(version: &str, body: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let temp = TempDir::new("bootstrap-source");
        let source = temp.path().join("source");
        fs::create_dir_all(source.join("bin")).unwrap();
        let tool = source.join("bin").join("tool");
        fs::write(&tool, body).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let packed = pack(&source, version, SCHEMA_VERSION).unwrap();
        let manifest = packed.manifest.to_json().unwrap().into_bytes();
        (manifest, gzip(&packed.archive))
    }

    fn manifest_json(version: &str, files: &[(&str, u64)]) -> Vec<u8> {
        let manifest = Manifest {
            version: version.to_string(),
            schema_version: SCHEMA_VERSION,
            archive_sha256: "0".repeat(64),
            files: files
                .iter()
                .map(|(path, size)| BootstrapFile {
                    path: (*path).to_string(),
                    size: *size,
                })
                .collect(),
        };
        manifest.to_json().unwrap().into_bytes()
    }

    #[test]
    fn installs_activates_and_is_idempotent() {
        let (manifest, archive) = packed_image("1.0.0", b"test");
        let temp = TempDir::new("bootstrap-install");
        let root = temp.path().join("root");
        assert_eq!(install_archive(&root, &manifest, &archive, 0), Ok(()));

        let tool = root.join("bootstrap/current/bin/tool");
        assert_eq!(fs::read(&tool).unwrap(), b"test");
        assert!(root.join("bootstrap/1.0.0/bin/tool").is_file());
        assert_ne!(fs::metadata(&tool).unwrap().permissions().mode() & 0o111, 0);
        assert_eq!(
            fs::read_link(root.join("bootstrap/current")).unwrap(),
            Path::new("1.0.0")
        );

        assert_eq!(install_archive(&root, &manifest, &archive, 0), Ok(()));
        assert_eq!(fs::read(&tool).unwrap(), b"test");
    }

    #[test]
    fn manifest_hash_mismatch_is_bootstrap_archive() {
        let (manifest, archive) = packed_image("1.0.0", b"test");
        let mut parsed = Manifest::parse(std::str::from_utf8(&manifest).unwrap()).unwrap();
        parsed.archive_sha256 = "0".repeat(64);
        let text = parsed.to_json().unwrap();
        let temp = TempDir::new("bootstrap-mismatch");
        let root = temp.path().join("root");
        assert_eq!(
            install_archive(&root, text.as_bytes(), &archive, 0),
            Err(AnixStatus::BootstrapArchive)
        );
    }

    #[test]
    fn corrupt_gzip_is_bootstrap_archive() {
        let (manifest, mut archive) = packed_image("1.0.0", b"test");
        archive[0] ^= 0xff;
        let temp = TempDir::new("bootstrap-corrupt");
        let root = temp.path().join("root");
        assert_eq!(
            install_archive(&root, &manifest, &archive, 0),
            Err(AnixStatus::BootstrapArchive)
        );
    }

    #[test]
    fn huge_reserve_is_bootstrap_no_space() {
        let (manifest, archive) = packed_image("1.0.0", b"test");
        let temp = TempDir::new("bootstrap-space");
        let root = temp.path().join("root");
        assert_eq!(
            install_archive(&root, &manifest, &archive, u64::MAX),
            Err(AnixStatus::BootstrapNoSpace)
        );
        assert!(!root.join("bootstrap/current").exists());
    }

    #[test]
    fn invalid_manifest_is_bootstrap_manifest() {
        let (_, archive) = packed_image("1.0.0", b"test");
        let temp = TempDir::new("bootstrap-manifest");
        let root = temp.path().join("root");
        assert_eq!(
            install_archive(&root, b"not json", &archive, 0),
            Err(AnixStatus::BootstrapManifest)
        );
        assert_eq!(
            install_archive(&root, &[0xff], &archive, 0),
            Err(AnixStatus::BootstrapManifest)
        );
    }

    #[test]
    fn manifest_file_size_overflow_is_bootstrap_manifest() {
        let (_, archive) = packed_image("1.0.0", b"test");
        let manifest = manifest_json("1.0.0", &[("bin/tool", u64::MAX)]);
        let temp = TempDir::new("bootstrap-manifest-overflow");
        let root = temp.path().join("root");
        assert_eq!(
            install_archive(&root, &manifest, &archive, 0),
            Err(AnixStatus::BootstrapManifest)
        );
        assert!(!root.join("bootstrap/current").exists());
        assert!(!root.join("bootstrap").exists());
    }

    #[test]
    fn manifest_over_decompression_cap_is_bootstrap_manifest() {
        let (_, archive) = packed_image("1.0.0", b"test");
        let temp = TempDir::new("bootstrap-manifest-cap");
        let root = temp.path().join("root");
        let just_over_cap = MAX_DECOMPRESSED_BYTES - ENTRY_OVERHEAD_BYTES - ARCHIVE_SLACK_BYTES + 1;
        let over_cap = manifest_json("1.0.0", &[("bin/tool", just_over_cap)]);
        assert_eq!(
            install_archive(&root, &over_cap, &archive, 0),
            Err(AnixStatus::BootstrapManifest)
        );
        let overflow = manifest_json("1.0.0", &[("bin/a", u64::MAX), ("bin/b", 1)]);
        assert_eq!(
            install_archive(&root, &overflow, &archive, 0),
            Err(AnixStatus::BootstrapManifest)
        );
        assert!(!root.join("bootstrap").exists());
    }

    #[test]
    fn decompression_bomb_is_bootstrap_archive() {
        let manifest = manifest_json("1.0.0", &[("bin/tool", 0)]);
        let limit = ENTRY_OVERHEAD_BYTES + ARCHIVE_SLACK_BYTES;
        let size = limit + 4096;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        let chunk = [0u8; 64 * 1024];
        let mut remaining = size;
        while remaining > 0 {
            let take = remaining.min(chunk.len() as u64) as usize;
            encoder.write_all(&chunk[..take]).unwrap();
            remaining -= take as u64;
        }
        let archive = encoder.finish().unwrap();
        let temp = TempDir::new("bootstrap-bomb");
        let root = temp.path().join("root");
        assert_eq!(
            install_archive(&root, &manifest, &archive, 0),
            Err(AnixStatus::BootstrapArchive)
        );
        assert!(!root.join("bootstrap/current").exists());
        assert!(!root.join("bootstrap").exists());
    }

    #[test]
    fn changed_manifest_for_installed_version_is_bootstrap_conflict() {
        let (manifest, archive) = packed_image("1.0.0", b"test");
        let (other_manifest, other_archive) = packed_image("1.0.0", b"other");
        let temp = TempDir::new("bootstrap-conflict");
        let root = temp.path().join("root");
        assert_eq!(install_archive(&root, &manifest, &archive, 0), Ok(()));
        assert_eq!(
            install_archive(&root, &other_manifest, &other_archive, 0),
            Err(AnixStatus::BootstrapConflict)
        );
    }
}
