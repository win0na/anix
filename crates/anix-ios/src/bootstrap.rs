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

    let limit = manifest
        .total_size()
        .saturating_add((manifest.files.len() as u64).saturating_mul(ENTRY_OVERHEAD_BYTES))
        .saturating_add(ARCHIVE_SLACK_BYTES);
    let mut tar = Vec::new();
    GzDecoder::new(archive_gz)
        .take(limit.saturating_add(1))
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
    use anix_host::bootstrap::SCHEMA_VERSION;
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
