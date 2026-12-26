use std::fs;
use std::path::{Path, PathBuf};

use super::*;

fn append_file(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8], mode: u32) {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_cksum();
    builder.append_data(&mut header, path, data).unwrap();
}

fn tar_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, data) in files {
        append_file(&mut builder, path, data, 0o644);
    }
    builder.into_inner().unwrap()
}

fn tar_symlink(path: &str, target: &str) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_mtime(0);
    header.set_cksum();
    builder.append_link(&mut header, path, target).unwrap();
    builder.into_inner().unwrap()
}

fn sealed(version: &str, files: &[(&str, &[u8])]) -> (Manifest, Vec<u8>) {
    let archive = tar_bytes(files);
    let manifest = Manifest::new(
        version,
        &archive,
        files
            .iter()
            .map(|(path, data)| BootstrapFile {
                path: (*path).to_string(),
                size: data.len() as u64,
            })
            .collect(),
    );
    (manifest, archive)
}

fn temp_root(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("anix-host-bootstrap-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn done(root: &Path) {
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_manifest_round_trips_through_json() {
    let (manifest, _) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    let text = manifest.to_json().unwrap();
    assert_eq!(Manifest::parse(&text).unwrap(), manifest);
    assert_eq!(manifest.total_size(), 4);
}

#[test]
fn a_corrupt_archive_is_rejected() {
    let root = temp_root("corrupt");
    let installer = Installer::new(&root);
    let (manifest, mut archive) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    archive[20] ^= 0xff;
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::HashMismatch { .. }),
        "{error}"
    );
    assert!(!installer.version_dir("1.0.0").exists());
    done(&root);
}

#[test]
fn a_mismatched_hash_is_rejected() {
    let root = temp_root("mismatch");
    let installer = Installer::new(&root);
    let (manifest, _) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    let other = tar_bytes(&[("bin/tool", b"other")]);
    let error = installer.install(&manifest, &other, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::HashMismatch { .. }),
        "{error}"
    );
    done(&root);
}

#[test]
fn a_malformed_hash_is_rejected() {
    let root = temp_root("hash-format");
    let installer = Installer::new(&root);
    let (mut manifest, archive) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    manifest.archive_sha256 = "not-a-hash".to_string();
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::HashFormat { .. }),
        "{error}"
    );
    done(&root);
}

#[test]
fn a_schema_mismatch_is_rejected() {
    let root = temp_root("schema");
    let installer = Installer::new(&root);
    let (mut manifest, archive) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    manifest.schema_version = SCHEMA_VERSION + 1;
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(
            error,
            BootstrapError::SchemaMismatch {
                found: 2,
                supported: 1
            }
        ),
        "{error}"
    );
    done(&root);
}

#[test]
fn an_unsafe_version_is_rejected() {
    let root = temp_root("version");
    let installer = Installer::new(&root);
    for version in ["", "..", "../escape", "current", ".hidden", "a/b"] {
        let (manifest, archive) = sealed(version, &[("bin/tool", b"tool")]);
        let error = installer.install(&manifest, &archive, 0).unwrap_err();
        assert!(
            matches!(error, BootstrapError::InvalidVersion { .. }),
            "{version:?}: {error}"
        );
    }
    done(&root);
}

#[test]
fn a_quota_check_failure_leaves_nothing_behind() {
    let root = temp_root("quota");
    let installer = Installer::new(&root);
    let (manifest, archive) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    let error = installer
        .install(&manifest, &archive, u64::MAX)
        .unwrap_err();
    assert!(matches!(error, BootstrapError::NoSpace { .. }), "{error}");
    assert!(!installer.version_dir("1.0.0").exists());
    done(&root);
}

#[test]
fn install_extracts_and_activates() {
    let root = temp_root("extract");
    let installer = Installer::new(&root);
    let (manifest, archive) = sealed("1.0.0", &[("bin/tool", b"hello"), ("share/doc", b"doc")]);
    let install = installer.install(&manifest, &archive, 0).unwrap();
    assert_eq!(
        install,
        Install {
            version: "1.0.0".to_string(),
            previous: None,
            extracted: true,
        }
    );
    assert_eq!(
        installer.current_version().unwrap().as_deref(),
        Some("1.0.0")
    );
    assert_eq!(
        fs::read(root.join("bootstrap/1.0.0/bin/tool")).unwrap(),
        b"hello"
    );
    assert_eq!(
        Manifest::load(&root.join("bootstrap/1.0.0/manifest.json")).unwrap(),
        manifest
    );
    assert_eq!(
        fs::read_link(root.join("bootstrap/current")).unwrap(),
        Path::new("1.0.0")
    );
    assert_eq!(
        fs::read_link(root.join("gc-roots/bootstrap-current")).unwrap(),
        Path::new("../bootstrap/1.0.0")
    );
    done(&root);
}

#[test]
fn install_keeps_the_executable_bit() {
    let root = temp_root("exec");
    let installer = Installer::new(&root);
    let mut builder = tar::Builder::new(Vec::new());
    append_file(&mut builder, "bin/tool", b"#!/bin/sh\n", 0o755);
    append_file(&mut builder, "share/data", b"data", 0o644);
    let archive = builder.into_inner().unwrap();
    let manifest = Manifest::new(
        "1.0.0",
        &archive,
        vec![
            BootstrapFile {
                path: "bin/tool".to_string(),
                size: 10,
            },
            BootstrapFile {
                path: "share/data".to_string(),
                size: 4,
            },
        ],
    );
    installer.install(&manifest, &archive, 0).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let tool = fs::metadata(root.join("bootstrap/1.0.0/bin/tool"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(tool & 0o111, 0);
    let data = fs::metadata(root.join("bootstrap/1.0.0/share/data"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(data & 0o111, 0);
    done(&root);
}

#[test]
fn rollback_switches_to_the_previous_version_and_back() {
    let root = temp_root("rollback");
    let installer = Installer::new(&root);
    let (v1, a1) = sealed("1.0.0", &[("bin/tool", b"one")]);
    let (v2, a2) = sealed("2.0.0", &[("bin/tool", b"two")]);
    installer.install(&v1, &a1, 0).unwrap();
    let install = installer.install(&v2, &a2, 0).unwrap();
    assert_eq!(install.previous.as_deref(), Some("1.0.0"));
    assert_eq!(
        installer.current_version().unwrap().as_deref(),
        Some("2.0.0")
    );

    let switched = installer.rollback().unwrap();
    assert_eq!(
        switched,
        Switch {
            from: Some("2.0.0".to_string()),
            to: "1.0.0".to_string(),
        }
    );
    assert_eq!(
        installer.current_version().unwrap().as_deref(),
        Some("1.0.0")
    );
    assert_eq!(
        fs::read(root.join("bootstrap/1.0.0/bin/tool")).unwrap(),
        b"one"
    );

    // The pointers swap, so a second rollback goes forward again.
    let switched = installer.rollback().unwrap();
    assert_eq!(switched.to, "2.0.0");
    done(&root);
}

#[test]
fn rollback_without_a_previous_version_fails() {
    let root = temp_root("no-previous");
    let installer = Installer::new(&root);
    let (manifest, archive) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    installer.install(&manifest, &archive, 0).unwrap();
    assert!(matches!(
        installer.rollback().unwrap_err(),
        BootstrapError::NoPrevious
    ));
    done(&root);
}

#[test]
fn reinstalling_a_version_only_moves_the_pointers() {
    let root = temp_root("reinstall");
    let installer = Installer::new(&root);
    let (v1, a1) = sealed("1.0.0", &[("bin/tool", b"one")]);
    let (v2, a2) = sealed("2.0.0", &[("bin/tool", b"two")]);
    installer.install(&v1, &a1, 0).unwrap();
    installer.install(&v2, &a2, 0).unwrap();
    let install = installer.install(&v1, &a1, 0).unwrap();
    assert!(!install.extracted);
    assert_eq!(install.previous.as_deref(), Some("2.0.0"));
    assert_eq!(
        installer.current_version().unwrap().as_deref(),
        Some("1.0.0")
    );
    done(&root);
}

#[test]
fn reinstalling_with_a_different_manifest_is_a_conflict() {
    let root = temp_root("conflict");
    let installer = Installer::new(&root);
    let (v1, a1) = sealed("1.0.0", &[("bin/tool", b"one")]);
    installer.install(&v1, &a1, 0).unwrap();
    let (changed, archive) = sealed("1.0.0", &[("bin/tool", b"two")]);
    let error = installer.install(&changed, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::VersionConflict { .. }),
        "{error}"
    );
    done(&root);
}

#[test]
fn cleanup_removes_versions_without_gc_roots() {
    let root = temp_root("cleanup");
    let installer = Installer::new(&root);
    for version in ["1.0.0", "2.0.0", "3.0.0"] {
        let (manifest, archive) = sealed(version, &[("bin/tool", version.as_bytes())]);
        installer.install(&manifest, &archive, 0).unwrap();
    }
    // current is 3.0.0 and previous is 2.0.0.
    assert_eq!(installer.cleanup().unwrap(), vec!["1.0.0".to_string()]);
    assert!(!installer.version_dir("1.0.0").exists());
    assert!(installer.version_dir("2.0.0").exists());
    assert!(installer.version_dir("3.0.0").exists());
    // Rollback makes 2.0.0 current and 3.0.0 previous: nothing to remove.
    installer.rollback().unwrap();
    assert!(installer.cleanup().unwrap().is_empty());

    // A GC root whose version is gone is removed too.
    std::os::unix::fs::symlink("../bootstrap/9.9.9", root.join("gc-roots/bootstrap-stale"))
        .unwrap();
    assert!(installer.cleanup().unwrap().is_empty());
    assert!(!root.join("gc-roots/bootstrap-stale").exists());
    done(&root);
}

#[test]
fn cleanup_removes_stale_staging_entries_and_unreferenced_versions() {
    let root = temp_root("stale-staging");
    let installer = Installer::new(&root);
    let bootstrap = root.join("bootstrap");
    fs::create_dir_all(&bootstrap).unwrap();

    let stale_dir = bootstrap.join(".staging-1.0.0-999999-old");
    fs::create_dir_all(stale_dir.join("bin")).unwrap();
    fs::write(stale_dir.join("bin/tool"), b"partial").unwrap();
    let stale_file = bootstrap.join(".staging-1.0.0-999999-file");
    fs::write(&stale_file, b"leftover").unwrap();
    let other_dot = bootstrap.join(".keep-me");
    fs::write(&other_dot, b"keep").unwrap();
    let unreferenced = installer.version_dir("0.9.0");
    fs::create_dir_all(&unreferenced).unwrap();

    let (manifest, archive) = sealed("1.0.0", &[("bin/tool", b"tool")]);
    let install = installer.install(&manifest, &archive, 0).unwrap();
    assert!(install.extracted);
    assert!(installer.version_dir("1.0.0").is_dir());
    assert!(stale_dir.exists());

    assert_eq!(installer.cleanup().unwrap(), vec!["0.9.0".to_string()]);
    assert!(!stale_dir.exists());
    assert!(!stale_file.exists());
    assert!(!unreferenced.exists());
    assert!(other_dot.exists());
    assert!(installer.version_dir("1.0.0").is_dir());
    assert_eq!(
        installer.current_version().unwrap().as_deref(),
        Some("1.0.0")
    );
    done(&root);
}

#[test]
fn a_failed_extraction_removes_staging_and_leaves_no_version_or_current() {
    let root = temp_root("failed-extract");
    let installer = Installer::new(&root);
    let mut archive = tar_bytes(&[("bin/tool", b"tool")]);
    archive[20] ^= 0xff;
    let manifest = Manifest::new(
        "1.0.0",
        &archive,
        vec![BootstrapFile {
            path: "bin/tool".to_string(),
            size: 4,
        }],
    );
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(matches!(error, BootstrapError::Archive { .. }), "{error}");
    let leftovers: Vec<String> = fs::read_dir(root.join("bootstrap"))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.starts_with(".staging-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "leftover staging entries: {leftovers:?}"
    );
    assert!(!installer.version_dir("1.0.0").exists());
    assert!(!root.join("bootstrap/current").exists());
    done(&root);
}

#[test]
fn the_archive_file_list_must_match_the_manifest() {
    let root = temp_root("file-list");
    let installer = Installer::new(&root);

    // Extra file.
    let archive = tar_bytes(&[("a", b"a"), ("b", b"b")]);
    let manifest = Manifest::new(
        "1.0.0",
        &archive,
        vec![BootstrapFile {
            path: "a".to_string(),
            size: 1,
        }],
    );
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::UnexpectedFile { ref path } if path == "b"),
        "{error}"
    );

    // Missing file.
    let archive = tar_bytes(&[("a", b"a")]);
    let manifest = Manifest::new(
        "1.0.0",
        &archive,
        vec![
            BootstrapFile {
                path: "a".to_string(),
                size: 1,
            },
            BootstrapFile {
                path: "b".to_string(),
                size: 1,
            },
        ],
    );
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::MissingFile { ref path } if path == "b"),
        "{error}"
    );

    // Wrong size.
    let archive = tar_bytes(&[("a", b"a")]);
    let mut manifest = Manifest::new(
        "1.0.0",
        &archive,
        vec![BootstrapFile {
            path: "a".to_string(),
            size: 1,
        }],
    );
    manifest.files[0].size = 2;
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::FileSize { ref path, expected: 2, found: 1 } if path == "a"),
        "{error}"
    );
    done(&root);
}

#[test]
fn tar_root_and_global_headers_are_ignored() {
    let root = temp_root("tar-root");
    let installer = Installer::new(&root);
    let mut builder = tar::Builder::new(Vec::new());
    // The root directory entry of `tar -C userland -cf - .`.
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_size(0);
    header.set_mode(0o755);
    header.set_mtime(0);
    builder
        .append_data(&mut header, ".", std::io::empty())
        .unwrap();
    // A global pax header is metadata, not a file.
    let metadata = b"comment=sealed";
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::XGlobalHeader);
    header.set_size(metadata.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    builder
        .append_data(&mut header, "pax_global_header", &metadata[..])
        .unwrap();
    append_file(&mut builder, "bin/tool", b"tool", 0o644);
    let archive = builder.into_inner().unwrap();
    let manifest = Manifest::new(
        "1.0.0",
        &archive,
        vec![BootstrapFile {
            path: "bin/tool".to_string(),
            size: 4,
        }],
    );
    installer.install(&manifest, &archive, 0).unwrap();
    assert_eq!(
        fs::read(root.join("bootstrap/1.0.0/bin/tool")).unwrap(),
        b"tool"
    );
    done(&root);
}

#[test]
fn duplicate_and_special_entries_are_rejected() {
    let root = temp_root("entries");
    let installer = Installer::new(&root);

    let archive = tar_bytes(&[("a", b"1"), ("a", b"2")]);
    let manifest = Manifest::new(
        "1.0.0",
        &archive,
        vec![BootstrapFile {
            path: "a".to_string(),
            size: 1,
        }],
    );
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::DuplicateEntry { ref path } if path == "a"),
        "{error}"
    );

    let archive = tar_symlink("link", "/etc/passwd");
    let manifest = Manifest::new("1.0.0", &archive, Vec::new());
    let error = installer.install(&manifest, &archive, 0).unwrap_err();
    assert!(
        matches!(error, BootstrapError::UnsupportedEntry { ref path, .. } if path == "link"),
        "{error}"
    );
    done(&root);
}

#[test]
fn manifest_paths_are_canonical_and_relative() {
    for (path, ok) in [
        ("bin/tool", true),
        ("share/doc/readme", true),
        ("./bin/tool", false),
        ("bin//tool", false),
        ("/bin/tool", false),
        ("../tool", false),
        ("bin/../../tool", false),
        ("bin\\tool", false),
        ("manifest.json", false),
    ] {
        let manifest = Manifest {
            version: "1.0.0".to_string(),
            schema_version: SCHEMA_VERSION,
            archive_sha256: "0".repeat(64),
            files: vec![BootstrapFile {
                path: path.to_string(),
                size: 1,
            }],
        };
        let result = manifest.validate();
        assert_eq!(result.is_ok(), ok, "{path:?}: {result:?}");
        if !ok {
            assert!(
                matches!(result, Err(BootstrapError::ManifestPath { .. })),
                "{path:?}"
            );
        }
    }
}

/// Verify a bootstrap built outside the test suite, such as the output of the
/// `anix-bootstrap` Nix derivation. The derivation writes `bootstrap.tar.gz`
/// and `manifest.json`; decompress the archive first and point the variables
/// at the files:
///
/// ```sh
/// gzip -dc bootstrap.tar.gz > bootstrap.tar
/// ANIX_BOOTSTRAP_ARCHIVE=$PWD/bootstrap.tar \
/// ANIX_BOOTSTRAP_MANIFEST=$PWD/manifest.json \
///   cargo test -p anix-host -- --ignored a_built_bootstrap_installs
/// ```
#[test]
#[ignore = "needs ANIX_BOOTSTRAP_ARCHIVE and ANIX_BOOTSTRAP_MANIFEST from a built bootstrap"]
fn a_built_bootstrap_installs() {
    let archive = std::env::var_os("ANIX_BOOTSTRAP_ARCHIVE")
        .expect("set ANIX_BOOTSTRAP_ARCHIVE to the sealed tar");
    let manifest = std::env::var_os("ANIX_BOOTSTRAP_MANIFEST")
        .expect("set ANIX_BOOTSTRAP_MANIFEST to the manifest JSON");
    let manifest = Manifest::load(Path::new(&manifest)).unwrap();
    let archive = fs::read(Path::new(&archive)).unwrap();
    let root = temp_root("built");
    let installer = Installer::new(&root);
    let install = installer.install(&manifest, &archive, 0).unwrap();
    assert!(install.extracted);
    assert_eq!(install.version, manifest.version);
    assert!(installer
        .version_dir(&manifest.version)
        .join("bin/busybox")
        .is_file());
    done(&root);
}

#[test]
fn relative_paths_are_normalized_safely() {
    for path in ["", "/etc/passwd", "../escape", "a/../../b", "a\\b", "a\0b"] {
        assert_eq!(normalize_relative(path), None, "{path:?}");
    }
    assert_eq!(
        normalize_relative("./bin/tool").as_deref(),
        Some("bin/tool")
    );
    assert_eq!(normalize_relative("a//b").as_deref(), Some("a/b"));
}
