use std::fs;
use std::path::{Path, PathBuf};

use super::*;
use crate::bootstrap::{Installer, SCHEMA_VERSION};

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "anix-host-bootstrap-pack-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn done(root: &Path) {
    let _ = fs::remove_dir_all(root);
}

fn write(root: &Path, path: &str, data: &[u8], executable: bool) {
    use std::os::unix::fs::PermissionsExt;
    let target = root.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, data).unwrap();
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();
}

fn fixture(name: &str) -> PathBuf {
    let root = temp_root(name);
    write(&root, "bin/tool", b"#!/bin/sh\necho hi\n", true);
    write(&root, "share/data", b"data", false);
    write(&root, "share/nested/more", b"more", false);
    root
}

#[test]
fn a_packed_bootstrap_round_trips_through_the_installer() {
    let source = fixture("round-trip");
    let packed = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap();

    packed.manifest.validate().unwrap();
    packed.manifest.verify_archive(&packed.archive).unwrap();
    assert_eq!(packed.manifest.version, "1.0.0");
    assert_eq!(packed.manifest.schema_version, SCHEMA_VERSION);

    let install = temp_root("round-trip-install");
    let installer = Installer::new(&install);
    installer.install(&packed.manifest, &packed.archive, 0).unwrap();
    assert_eq!(installer.current_version().unwrap().as_deref(), Some("1.0.0"));
    assert_eq!(
        fs::read(install.join("bootstrap/1.0.0/bin/tool")).unwrap(),
        b"#!/bin/sh\necho hi\n"
    );
    assert_eq!(
        fs::read(install.join("bootstrap/1.0.0/share/nested/more")).unwrap(),
        b"more"
    );

    use std::os::unix::fs::PermissionsExt;
    let tool = fs::metadata(install.join("bootstrap/1.0.0/bin/tool"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(tool & 0o111, 0);
    let data = fs::metadata(install.join("bootstrap/1.0.0/share/data"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(data & 0o111, 0);

    done(&source);
    done(&install);
}

#[test]
fn a_tampered_archive_is_rejected() {
    let source = fixture("tampered");
    let packed = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap();
    let mut archive = packed.archive.clone();
    archive[32] ^= 0xff;

    let install = temp_root("tampered-install");
    let error = Installer::new(&install)
        .install(&packed.manifest, &archive, 0)
        .unwrap_err();
    assert!(
        matches!(error, BootstrapError::HashMismatch { .. }),
        "{error}"
    );
    assert!(!install.join("bootstrap/1.0.0").exists());

    done(&source);
    done(&install);
}

#[test]
fn the_manifest_lists_every_packed_file() {
    let source = fixture("file-list");
    let packed = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap();
    let files: Vec<(&str, u64)> = packed
        .manifest
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.size))
        .collect();
    assert_eq!(
        files,
        vec![
            ("bin/tool", 18),
            ("share/data", 4),
            ("share/nested/more", 4),
        ]
    );
    assert_eq!(packed.manifest.total_size(), 26);
    done(&source);
}

#[test]
fn an_escaping_entry_is_rejected() {
    let source = fixture("escape");
    let outside = temp_root("escape-outside");
    write(&outside, "secret", b"secret", false);
    std::os::unix::fs::symlink(outside.join("secret"), source.join("escape")).unwrap();

    let error = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap_err();
    assert!(
        matches!(error, BootstrapError::UnsafeEntry { ref path } if path == "escape"),
        "{error}"
    );

    done(&source);
    done(&outside);
}

#[test]
fn a_contained_symlink_is_rejected() {
    let source = fixture("contained");
    std::os::unix::fs::symlink("bin/tool", source.join("alias")).unwrap();
    let error = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap_err();
    assert!(
        matches!(error, BootstrapError::UnsupportedEntry { ref path, ref kind }
            if path == "alias" && kind == "symlink"),
        "{error}"
    );
    done(&source);
}

#[test]
fn packing_is_deterministic() {
    let source = fixture("deterministic");
    let first = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap();
    // Rewriting a file changes its mtime; the archive normalizes it away.
    write(&source, "share/data", b"data", false);
    let second = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap();
    assert_eq!(first, second);
    done(&source);
}

#[test]
fn an_invalid_version_is_rejected() {
    let source = fixture("version");
    for version in ["", "..", "current", ".hidden", "a/b"] {
        let error = pack(&source, version, SCHEMA_VERSION).unwrap_err();
        assert!(
            matches!(error, BootstrapError::InvalidVersion { .. }),
            "{version:?}: {error}"
        );
    }
    done(&source);
}

#[test]
fn a_reserved_manifest_path_is_rejected() {
    let source = fixture("reserved");
    write(&source, MANIFEST_FILE, b"{}", false);
    let error = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap_err();
    assert!(
        matches!(error, BootstrapError::ManifestPath { ref path, .. } if path == MANIFEST_FILE),
        "{error}"
    );
    done(&source);
}
