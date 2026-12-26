use super::*;

fn sha() -> String {
    "a".repeat(64)
}

fn entry(path: &str, kind: EntryKind) -> BackupEntry {
    BackupEntry {
        path: path.to_string(),
        size: 10,
        sha256: sha(),
        kind,
    }
}

fn manifest(created_at: &str, entries: Vec<BackupEntry>) -> BackupManifest {
    BackupManifest {
        version: BACKUP_VERSION,
        device: "aphone".to_string(),
        created_at: created_at.to_string(),
        entries,
    }
}

fn snapshot(path: &str) -> BackupEntry {
    entry(path, EntryKind::ConfigSnapshot)
}

fn home(path: &str) -> BackupEntry {
    entry(
        path,
        EntryKind::GuestHomeFile {
            guest: "aphone".to_string(),
        },
    )
}

#[test]
fn a_well_formed_manifest_validates() {
    let manifest = manifest(
        "2026-01-01T00:00:00Z",
        vec![
            snapshot("checkout/hosts/inventory.toml"),
            entry("settings/preferences.toml", EntryKind::Settings),
            home("guests/aphone/home/notes.txt"),
        ],
    );
    manifest.validate().unwrap();
    assert_eq!(manifest.total_size(), 30);
}

#[test]
fn the_manifest_round_trips_through_json() {
    let manifest = manifest(
        "2026-01-01T00:00:00Z",
        vec![
            snapshot("checkout/hosts/inventory.toml"),
            home("guests/aphone/home/notes.txt"),
        ],
    );
    let json = serde_json::to_string(&manifest).unwrap();
    assert!(json.contains("\"kind\":\"config-snapshot\""));
    assert!(json.contains("\"kind\":\"guest-home-file\""));
    assert_eq!(serde_json::from_str::<BackupManifest>(&json).unwrap(), manifest);
}

#[test]
fn the_store_rootfs_and_secrets_are_never_backed_up() {
    let manifest = manifest(
        "2026-01-01T00:00:00Z",
        vec![
            snapshot("checkout/hosts/inventory.toml"),
            home("guests/aphone/home/notes.txt"),
            snapshot("nix/store/abc-nix/bin/nix"),
            home("guests/aphone/rootfs/etc/passwd"),
            snapshot("checkout/secrets/aphone.yaml"),
            entry("logs/anix.log", EntryKind::Settings),
        ],
    );
    let plan = plan_backup(&manifest);
    let included: Vec<&str> = plan
        .included
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(
        included,
        [
            "checkout/hosts/inventory.toml",
            "guests/aphone/home/notes.txt"
        ]
    );
    let excluded: Vec<(&str, PathProblem)> = plan
        .excluded
        .iter()
        .map(|entry| (entry.path.as_str(), entry.problem))
        .collect();
    assert_eq!(
        excluded,
        [
            ("nix/store/abc-nix/bin/nix", PathProblem::NixStore),
            ("guests/aphone/rootfs/etc/passwd", PathProblem::Rootfs),
            ("checkout/secrets/aphone.yaml", PathProblem::Secrets),
            ("logs/anix.log", PathProblem::OutsideAllowedRoot),
        ]
    );
}

#[test]
fn traversal_and_absolute_paths_are_refused() {
    let manifest = manifest(
        "2026-01-01T00:00:00Z",
        vec![
            snapshot("../checkout/x"),
            snapshot("/checkout/x"),
            snapshot("checkout/../x"),
            snapshot("checkout//x"),
            snapshot("./checkout/x"),
            snapshot("checkout/nix/store/x"),
            snapshot("settings/preferences.toml"),
        ],
    );
    let errors = manifest.validate().unwrap_err();
    for expected in [
        BackupError::InvalidPath {
            path: "../checkout/x".to_string(),
            problem: PathProblem::ParentSegment,
        },
        BackupError::InvalidPath {
            path: "/checkout/x".to_string(),
            problem: PathProblem::Absolute,
        },
        BackupError::InvalidPath {
            path: "checkout/../x".to_string(),
            problem: PathProblem::ParentSegment,
        },
        BackupError::InvalidPath {
            path: "checkout//x".to_string(),
            problem: PathProblem::NotNormalized,
        },
        BackupError::InvalidPath {
            path: "./checkout/x".to_string(),
            problem: PathProblem::NotNormalized,
        },
        BackupError::InvalidPath {
            path: "checkout/nix/store/x".to_string(),
            problem: PathProblem::NixStore,
        },
    ] {
        assert!(errors.contains(&expected), "missing {expected:?}: {errors:?}");
    }
}

#[test]
fn a_guest_home_file_must_match_its_guest() {
    let manifest = manifest(
        "2026-01-01T00:00:00Z",
        vec![entry(
            "guests/apad/home/notes.txt",
            EntryKind::GuestHomeFile {
                guest: "aphone".to_string(),
            },
        )],
    );
    let errors = manifest.validate().unwrap_err();
    assert!(errors.contains(&BackupError::InvalidPath {
        path: "guests/apad/home/notes.txt".to_string(),
        problem: PathProblem::OutsideAllowedRoot,
    }));
}

#[test]
fn an_invalid_guest_name_is_refused() {
    let manifest = manifest(
        "2026-01-01T00:00:00Z",
        vec![entry(
            "guests/Phone/home/notes.txt",
            EntryKind::GuestHomeFile {
                guest: "Phone".to_string(),
            },
        )],
    );
    let errors = manifest.validate().unwrap_err();
    assert!(errors.contains(&BackupError::InvalidPath {
        path: "guests/Phone/home/notes.txt".to_string(),
        problem: PathProblem::InvalidGuest,
    }));
}

#[test]
fn bad_metadata_and_digests_are_refused() {
    let mut manifest = manifest(
        "yesterday",
        vec![BackupEntry {
            path: "checkout/x".to_string(),
            size: 1,
            sha256: "ABC".to_string(),
            kind: EntryKind::ConfigSnapshot,
        }],
    );
    manifest.version = 99;
    manifest.device = "  ".to_string();
    manifest.entries.push(snapshot("checkout/x"));
    let errors = manifest.validate().unwrap_err();
    for expected in [
        BackupError::Version { found: 99 },
        BackupError::EmptyDevice,
        BackupError::InvalidCreatedAt {
            value: "yesterday".to_string(),
        },
        BackupError::InvalidSha256 {
            path: "checkout/x".to_string(),
            value: "ABC".to_string(),
        },
        BackupError::DuplicatePath {
            path: "checkout/x".to_string(),
        },
    ] {
        assert!(errors.contains(&expected), "missing {expected:?}: {errors:?}");
    }
}

#[test]
fn valid_timestamps_are_recognized() {
    for valid in [
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:00.123Z",
        "2026-01-01T12:34:56+02:00",
    ] {
        assert!(valid_timestamp(valid), "{valid} should be valid");
    }
    for invalid in ["yesterday", "2026-01-01", "2026-01-01T00:00:00", "2026-01-01T00:00:00."] {
        assert!(!valid_timestamp(invalid), "{invalid} should be invalid");
    }
}

#[test]
fn conflict_copies_get_a_counter() {
    let mut taken: Vec<String> = Vec::new();
    for expected in [
        "notes (conflicted copy).txt",
        "notes (conflicted copy 2).txt",
        "notes (conflicted copy 3).txt",
    ] {
        let name = conflict_copy_name("notes.txt", |candidate| taken.iter().any(|t| t == candidate));
        assert_eq!(name, expected);
        taken.push(name);
    }
    assert_eq!(
        conflict_copy_name("checkout/hosts/inventory.toml", |_| false),
        "checkout/hosts/inventory (conflicted copy).toml"
    );
    assert_eq!(
        conflict_copy_name("README", |_| false),
        "README (conflicted copy)"
    );
    assert_eq!(
        conflict_copy_name(".env", |_| false),
        ".env (conflicted copy)"
    );
}

#[test]
fn version_selection_prefers_the_newest_or_an_exact_time() {
    let old = manifest("2026-01-01T00:00:00Z", Vec::new());
    let new = manifest("2026-02-01T00:00:00Z", Vec::new());
    let available = vec![new.clone(), old.clone()];

    assert_eq!(
        select_version(&available, &VersionChoice::Latest).unwrap(),
        &new
    );
    assert_eq!(
        select_version(
            &available,
            &VersionChoice::CreatedAt(old.created_at.clone())
        )
        .unwrap(),
        &old
    );
    assert_eq!(
        select_version(
            &available,
            &VersionChoice::CreatedAt("nope".to_string())
        )
        .unwrap_err(),
        BackupError::VersionNotFound {
            created_at: "nope".to_string()
        }
    );
    assert_eq!(
        select_version(&[], &VersionChoice::Latest).unwrap_err(),
        BackupError::NoBackups
    );
}

#[test]
fn a_restore_that_does_not_fit_fails_with_a_quota_error() {
    let available = vec![manifest(
        "2026-01-01T00:00:00Z",
        vec![snapshot("checkout/a"), snapshot("checkout/b")],
    )];
    let request = RestoreRequest {
        available,
        choice: VersionChoice::Latest,
        icloud: ICloudAvailability::Available,
        quota: QuotaState::Available(15),
        conflicts: ConflictPolicy::ConflictCopy,
        existing: BTreeSet::new(),
    };
    assert_eq!(
        plan_restore(&request).unwrap_err(),
        BackupError::QuotaExceeded {
            needed: 20,
            limit: 15
        }
    );

    let mut reported = request;
    reported.quota = QuotaState::Exceeded {
        limit: 5,
        needed: 20,
    };
    assert_eq!(
        plan_restore(&reported).unwrap_err(),
        BackupError::QuotaExceeded {
            needed: 20,
            limit: 5
        }
    );
}

#[test]
fn an_unavailable_icloud_falls_back_to_the_local_copy() {
    let request = RestoreRequest {
        available: vec![manifest(
            "2026-01-01T00:00:00Z",
            vec![snapshot("checkout/a")],
        )],
        choice: VersionChoice::Latest,
        icloud: ICloudAvailability::Unavailable,
        quota: QuotaState::Unlimited,
        conflicts: ConflictPolicy::ConflictCopy,
        existing: BTreeSet::new(),
    };
    let plan = plan_restore(&request).unwrap();
    assert_eq!(plan.source, RestoreSource::LocalOnly);
    assert!(plan.local_only());
}

#[test]
fn restoring_over_existing_files_uses_the_conflict_policy() {
    let available = vec![manifest(
        "2026-01-01T00:00:00Z",
        vec![snapshot("checkout/a.txt"), snapshot("checkout/b.txt")],
    )];
    let existing = BTreeSet::from([
        "checkout/a.txt".to_string(),
        "checkout/a (conflicted copy).txt".to_string(),
    ]);
    let request = RestoreRequest {
        available: available.clone(),
        choice: VersionChoice::Latest,
        icloud: ICloudAvailability::Available,
        quota: QuotaState::Unlimited,
        conflicts: ConflictPolicy::ConflictCopy,
        existing: existing.clone(),
    };
    let plan = plan_restore(&request).unwrap();
    assert_eq!(plan.source, RestoreSource::ICloud);
    assert_eq!(plan.entries[0].target, "checkout/a (conflicted copy 2).txt");
    assert!(plan.entries[0].conflicted);
    assert_eq!(plan.entries[1].target, "checkout/b.txt");
    assert!(!plan.entries[1].conflicted);

    let mut replace = request.clone();
    replace.conflicts = ConflictPolicy::Replace;
    let plan = plan_restore(&replace).unwrap();
    assert_eq!(plan.entries[0].target, "checkout/a.txt");
    assert!(!plan.entries[0].conflicted);

    let mut fail = request;
    fail.conflicts = ConflictPolicy::Fail;
    assert_eq!(
        plan_restore(&fail).unwrap_err(),
        BackupError::Conflict {
            path: "checkout/a.txt".to_string()
        }
    );
}

#[test]
fn an_invalid_manifest_is_not_restored() {
    let mut invalid = manifest("2026-01-01T00:00:00Z", vec![snapshot("nix/store/x")]);
    invalid.version = 42;
    let request = RestoreRequest {
        available: vec![invalid],
        choice: VersionChoice::Latest,
        icloud: ICloudAvailability::Available,
        quota: QuotaState::Unlimited,
        conflicts: ConflictPolicy::ConflictCopy,
        existing: BTreeSet::new(),
    };
    match plan_restore(&request).unwrap_err() {
        BackupError::InvalidManifest { errors } => {
            assert!(errors.contains(&BackupError::Version { found: 42 }));
            assert!(errors.contains(&BackupError::InvalidPath {
                path: "nix/store/x".to_string(),
                problem: PathProblem::NixStore,
            }));
        }
        other => panic!("expected an invalid manifest, got {other:?}"),
    }
}
