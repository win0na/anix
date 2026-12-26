use super::*;

const BECH32: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn recipient(tag: usize) -> Recipient {
    let mut payload = "q".repeat(57);
    payload.push(BECH32.chars().nth(tag % BECH32.len()).unwrap());
    Recipient::parse(format!("age1{payload}")).unwrap()
}

fn file(path: &str, recipients: &[Recipient]) -> SopsFileMetadata {
    SopsFileMetadata::new(path, recipients.to_vec())
}

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn consistent_setup() -> (Vec<String>, Vec<SopsFileMetadata>, SopsConfig) {
    let shared = recipient(20);
    let host_a = recipient(0);
    let host_b = recipient(1);
    let files = vec![
        file("secrets/awsl.yaml", &[shared.clone(), host_a.clone()]),
        file("secrets/amac.yaml", &[shared.clone(), host_b.clone()]),
    ];
    let config = SopsConfig::new(vec![
        CreationRule::new("secrets/awsl.yaml", vec![host_a, shared.clone()]),
        CreationRule::new("secrets/amac.yaml", vec![shared, host_b]),
    ]);
    (
        names(&["secrets/awsl.yaml", "secrets/amac.yaml"]),
        files,
        config,
    )
}

#[test]
fn ownership_mapping_matches_the_plan() {
    assert_eq!(KNOWN_SECRET_NAMES.len(), 6);
    let base: &[&str] = &["awsl", "amac", "amac-intel", "apc"];
    for secret in [
        "hcli-api-key",
        "apify-api-key",
        "cachix-token",
        "tailscale-authkey",
    ] {
        assert_eq!(secret_hosts(secret).unwrap(), base);
    }
    assert_eq!(
        secret_hosts("mac-builder-key").unwrap(),
        &["awsl", "amac", "amac-intel"]
    );
    assert_eq!(
        secret_hosts("mac-login-password").unwrap(),
        &["amac", "amac-intel"]
    );
    assert!(is_public_key_file("mac-builder.pub"));
    assert!(is_public_key_file("local/mac-builder.pub"));
    assert!(!is_public_key_file("mac-builder-key"));
    assert!(!KNOWN_SECRET_NAMES.contains(&"mac-builder.pub"));
}

#[test]
fn migration_plan_maps_secrets_to_target_hosts() {
    let legacy = [
        "hcli-api-key",
        "apify-api-key",
        "cachix-token",
        "tailscale-authkey",
        "mac-builder-key",
        "mac-login-password",
    ];
    let plan = plan_migration(&legacy, DEFAULT_MIGRATION_HOSTS).unwrap();
    assert_eq!(plan.files().len(), 3);

    let awsl = plan.file_for_host("awsl").unwrap();
    assert_eq!(awsl.path, "secrets/awsl.yaml");
    assert_eq!(
        awsl.secret_names,
        names(&[
            "hcli-api-key",
            "apify-api-key",
            "cachix-token",
            "tailscale-authkey",
            "mac-builder-key",
        ])
    );

    let amac = plan.file_for_host("amac").unwrap();
    assert_eq!(amac.path, "secrets/amac.yaml");
    assert_eq!(amac.secret_names, names(&legacy));

    let amac_intel = plan.file_for_host("amac-intel").unwrap();
    assert_eq!(amac_intel.path, "secrets/amac-intel.yaml");
    assert_eq!(amac_intel.secret_names, names(&legacy));

    let with_apc = plan_migration(&legacy, &["awsl", "amac", "amac-intel", "apc"]).unwrap();
    let apc = with_apc.file_for_host("apc").unwrap();
    assert_eq!(apc.path, "secrets/apc.yaml");
    assert_eq!(
        apc.secret_names,
        names(&[
            "hcli-api-key",
            "apify-api-key",
            "cachix-token",
            "tailscale-authkey",
        ])
    );

    let password_only = plan_migration(&["mac-login-password"], &["awsl", "amac"]).unwrap();
    assert!(password_only.file_for_host("awsl").unwrap().secret_names.is_empty());
    assert_eq!(
        password_only.file_for_host("amac").unwrap().secret_names,
        names(&["mac-login-password"])
    );
}

#[test]
fn migration_plan_deduplicates_names_and_preserves_host_order() {
    let plan = plan_migration(
        &["hcli-api-key", "hcli-api-key", "mac-builder-key"],
        &["amac", "awsl"],
    )
    .unwrap();
    assert_eq!(
        plan.files().iter().map(|file| file.host.as_str()).collect::<Vec<_>>(),
        vec!["amac", "awsl"]
    );
    assert_eq!(
        plan.file_for_host("awsl").unwrap().secret_names,
        names(&["hcli-api-key", "mac-builder-key"])
    );
    assert_eq!(
        plan.file_for_host("amac").unwrap().secret_names,
        names(&["hcli-api-key", "mac-builder-key"])
    );
}

#[test]
fn migration_rejects_unknown_keys_and_hosts() {
    assert_eq!(
        plan_migration(&["unknown-key"], &["awsl"]).unwrap_err(),
        SecretsError::UnknownSecret {
            name: "unknown-key".to_string()
        }
    );
    assert_eq!(
        plan_migration(&["mac-builder.pub"], &["awsl"]).unwrap_err(),
        SecretsError::UnknownSecret {
            name: "mac-builder.pub".to_string()
        }
    );
    assert_eq!(
        plan_migration(&["hcli-api-key"], &["linux"]).unwrap_err(),
        SecretsError::UnknownHost {
            host: "linux".to_string()
        }
    );
    assert_eq!(
        plan_migration(&["hcli-api-key"], &["awsl", "awsl"]).unwrap_err(),
        SecretsError::DuplicateHost {
            host: "awsl".to_string()
        }
    );
}

#[test]
fn recipient_validation_accepts_age_keys_and_rejects_malformed() {
    let valid = recipient(0);
    assert_eq!(valid.as_str().len(), AGE_RECIPIENT_LEN);
    assert!(valid.as_str().starts_with("age1"));
    assert_eq!(Recipient::parse(valid.as_str()).unwrap(), valid);
    assert_eq!(valid.as_str().parse::<Recipient>().unwrap(), valid);

    for malformed in [
        format!("age1{}", "q".repeat(57)),
        format!("age1{}", "q".repeat(59)),
        format!("not1{}", "q".repeat(58)),
        format!("age1{}b", "q".repeat(57)),
        format!("age1{}", "Q".repeat(58)),
        String::new(),
    ] {
        assert!(
            matches!(
                Recipient::parse(malformed),
                Err(SecretsError::InvalidRecipient { .. })
            ),
            "malformed recipient should be rejected"
        );
    }

    let json = serde_json::to_string(&valid).unwrap();
    assert_eq!(serde_json::from_str::<Recipient>(&json).unwrap(), valid);
    assert!(serde_json::from_str::<Recipient>("\"age1short\"").is_err());
}

#[test]
fn validate_secret_files_accepts_consistent_files_and_rules() {
    let (inventory, files, config) = consistent_setup();
    assert!(validate_secret_files(&inventory, &files, &config).is_ok());

    let recipient = recipient(2);
    let files = vec![
        file("secrets/awsl.yaml", &[recipient.clone()]),
        file("secrets/apc.yaml", &[recipient.clone()]),
    ];
    let config = SopsConfig::new(vec![CreationRule::new(
        "secrets/*.yaml",
        vec![recipient],
    )]);
    assert!(
        validate_secret_files(&names(&["secrets/awsl.yaml", "secrets/apc.yaml"]), &files, &config)
            .is_ok()
    );
    assert!(CreationRule::new("secrets/*.yaml", vec![]).matches("secrets/awsl.yaml"));
    assert!(!CreationRule::new("secrets/*.yaml", vec![]).matches("secrets/sub/awsl.yaml"));
}

#[test]
fn validate_secret_files_reports_recipient_mismatch() {
    let (inventory, mut files, config) = consistent_setup();
    files[0].recipients = vec![recipient(3), recipient(4)];
    let errors = validate_secret_files(&inventory, &files, &config).unwrap_err();
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::RecipientMismatch { path, rule_pattern, .. }
            if path == "secrets/awsl.yaml" && rule_pattern == "secrets/awsl.yaml"
    )));
}

#[test]
fn validate_secret_files_rejects_duplicate_files_and_recipients() {
    let r1 = recipient(0);
    let r2 = recipient(1);
    let inventory = names(&["secrets/awsl.yaml", "secrets/awsl.yaml"]);
    let files = vec![
        file("secrets/awsl.yaml", &[r1.clone(), r1.clone(), r2.clone()]),
        file("secrets/awsl.yaml", &[r1.clone(), r2.clone()]),
    ];
    let config = SopsConfig::new(vec![CreationRule::new(
        "secrets/awsl.yaml",
        vec![r1.clone(), r1, r2],
    )]);
    let errors = validate_secret_files(&inventory, &files, &config).unwrap_err();
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::DuplicateSecretFile { path } if path == "secrets/awsl.yaml"
    )));
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::DuplicateRecipient { context, .. }
            if context == "sops metadata for secrets/awsl.yaml"
    )));
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::DuplicateRecipient { context, .. }
            if context == "creation rule secrets/awsl.yaml"
    )));
}

#[test]
fn validate_secret_files_rejects_bad_paths_and_missing_records() {
    let r = recipient(0);
    let files = vec![file("secrets/awsl.yaml", &[r.clone()])];
    let config = SopsConfig::new(vec![CreationRule::new("secrets/other.yaml", vec![r.clone()])]);
    let inventory = names(&[
        "secrets/nested/awsl.yaml",
        "secrets/awsl.yaml",
        "secrets/mac-builder.pub",
    ]);
    let errors = validate_secret_files(&inventory, &files, &config).unwrap_err();
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::InvalidSecretPath { path, .. }
            if path == "secrets/nested/awsl.yaml" || path == "secrets/mac-builder.pub"
    )));
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::MissingCreationRule { path } if path == "secrets/awsl.yaml"
    )));

    let empty_config = SopsConfig::new(vec![]);
    let errors = validate_secret_files(
        &names(&["secrets/awsl.yaml", "secrets/amac.yaml"]),
        &files,
        &empty_config,
    )
    .unwrap_err();
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::MissingSopsMetadata { path } if path == "secrets/amac.yaml"
    )));
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::MissingCreationRule { path } if path == "secrets/awsl.yaml"
    )));

    let extra_files = vec![
        file("secrets/awsl.yaml", &[r.clone()]),
        file("secrets/apc.yaml", &[r.clone()]),
    ];
    let config = SopsConfig::new(vec![CreationRule::new("secrets/*.yaml", vec![r])]);
    let errors = validate_secret_files(&names(&["secrets/awsl.yaml"]), &extra_files, &config)
        .unwrap_err();
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::UnexpectedSopsMetadata { path } if path == "secrets/apc.yaml"
    )));
}

#[test]
fn host_key_enrollment_requires_metadata_and_rule_recipients() {
    let (_, files, config) = consistent_setup();
    let declarations = vec![
        HostKeyDeclaration::new("awsl", recipient(0)),
        HostKeyDeclaration::new("amac", recipient(1)),
    ];
    assert!(validate_host_key_enrollment(&declarations, &files, &config).is_ok());

    let missing_metadata = vec![file("secrets/awsl.yaml", &[recipient(20)])];
    let errors =
        validate_host_key_enrollment(&declarations[..1], &missing_metadata, &config).unwrap_err();
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::HostKeyNotEnrolled {
            host,
            location: EnrollmentLocation::SopsMetadata,
            ..
        } if host == "awsl"
    )));

    let shared_only_config = SopsConfig::new(vec![CreationRule::new(
        "secrets/awsl.yaml",
        vec![recipient(20)],
    )]);
    let errors =
        validate_host_key_enrollment(&declarations[..1], &files, &shared_only_config).unwrap_err();
    assert!(errors.iter().any(|error| matches!(
        error,
        SecretsError::HostKeyNotEnrolled {
            host,
            location: EnrollmentLocation::CreationRule,
            ..
        } if host == "awsl"
    )));
}

#[test]
fn rotation_plan_validates_inputs_and_lists_affected_files() {
    let old = recipient(0);
    let new = recipient(1);
    let shared = recipient(20);
    let files = vec![
        file("secrets/awsl.yaml", &[old.clone(), shared.clone()]),
        file("secrets/amac.yaml", &[shared.clone()]),
        file("secrets/amac-intel.yaml", &[old.clone(), shared.clone()]),
    ];
    let update = AuthorizedKeyUpdate::for_host(
        "awsl",
        "hosts/awsl/authorized_keys",
        "ssh-ed25519 AAAA test",
    );
    let plan = RotationPlan::new(
        "awsl",
        old.as_str(),
        new.as_str(),
        &files,
        vec![update.clone()],
        "ios-app",
    )
    .unwrap();
    assert_eq!(plan.host(), "awsl");
    assert_eq!(plan.old_recipient(), &old);
    assert_eq!(plan.new_recipient(), &new);
    assert_eq!(
        plan.files_to_rewrap().to_vec(),
        vec!["secrets/awsl.yaml", "secrets/amac-intel.yaml"]
    );
    assert_eq!(plan.authorized_key_updates(), &[update]);
    let audit = plan.audit();
    assert_eq!(audit.action, AuditAction::RotateRecipient);
    assert_eq!(audit.actor, "ios-app");
    assert_eq!(audit.time, AUDIT_TIME_PLACEHOLDER);
    assert_eq!(audit.host, "awsl");
    assert_eq!(audit.files, plan.files_to_rewrap());
}

#[test]
fn rotation_plan_rejects_invalid_replacement_and_missing_key_info() {
    let old = recipient(0);
    let new = recipient(1);
    let files = vec![file("secrets/awsl.yaml", &[old.clone()])];
    let update = AuthorizedKeyUpdate::for_host(
        "awsl",
        "hosts/awsl/authorized_keys",
        "ssh-ed25519 AAAA test",
    );
    assert_eq!(
        RotationPlan::new(
            "awsl",
            old.as_str(),
            old.as_str(),
            &files,
            vec![update.clone()],
            "actor",
        )
        .unwrap_err(),
        SecretsError::RecipientNotDistinct
    );
    assert!(matches!(
        RotationPlan::new(
            "awsl",
            old.as_str(),
            "age1bad",
            &files,
            vec![update.clone()],
            "actor",
        ),
        Err(SecretsError::InvalidRecipient { .. })
    ));
    let missing = recipient(9);
    assert_eq!(
        RotationPlan::new(
            "awsl",
            missing.as_str(),
            new.as_str(),
            &files,
            vec![update.clone()],
            "actor",
        )
        .unwrap_err(),
        SecretsError::RecipientNotFound { recipient: missing }
    );
    assert_eq!(
        RotationPlan::new(
            "awsl",
            old.as_str(),
            new.as_str(),
            &files,
            vec![],
            "actor",
        )
        .unwrap_err(),
        SecretsError::MissingAuthorizedKeyUpdate
    );
    let bad_update = AuthorizedKeyUpdate::for_host("awsl", "", "ssh-ed25519 AAAA test");
    assert!(matches!(
        RotationPlan::new(
            "awsl",
            old.as_str(),
            new.as_str(),
            &files,
            vec![bad_update],
            "actor",
        ),
        Err(SecretsError::InvalidAuthorizedKeyUpdate { .. })
    ));
    assert!(matches!(
        RotationPlan::new(
            "",
            old.as_str(),
            new.as_str(),
            &files,
            vec![update],
            "actor",
        ),
        Err(SecretsError::InvalidHostName { .. })
    ));
}

#[test]
fn audit_record_is_redacted_and_serializes_only_metadata() {
    let old = recipient(2);
    let new = recipient(3);
    let files = vec![file("secrets/awsl.yaml", &[old.clone(), recipient(20)])];
    let update = AuthorizedKeyUpdate::for_host(
        "awsl",
        "hosts/awsl/authorized_keys",
        "ssh-ed25519 AAAA test",
    );
    let plan = RotationPlan::new(
        "awsl",
        old.as_str(),
        new.as_str(),
        &files,
        vec![update],
        "tester",
    )
    .unwrap();
    let audit = plan.audit();
    let value = serde_json::to_value(audit).unwrap();
    let object = value.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["action", "actor", "files", "host", "time"]);
    assert_eq!(value["action"], "rotate_recipient");
    assert_eq!(value["actor"], "tester");
    assert_eq!(value["time"], AUDIT_TIME_PLACEHOLDER);
    assert_eq!(value["host"], "awsl");
    assert_eq!(value["files"], serde_json::json!(["secrets/awsl.yaml"]));

    let json = serde_json::to_string(audit).unwrap();
    assert!(!json.contains(old.as_str()));
    assert!(!json.contains(new.as_str()));
    assert!(!json.contains("authorized_keys"));
    assert!(!json.contains("ssh-ed25519"));

    assert_eq!(
        AuditRecord::new(AuditAction::RotateRecipient, "a", "awsl", vec![])
            .with_time("2026-01-01T00:00:00Z")
            .time,
        "2026-01-01T00:00:00Z"
    );
}

#[test]
fn revocation_plan_rewraps_only_affected_files_and_lists_removals() {
    let revoked = recipient(0);
    let other = recipient(1);
    let shared = recipient(20);
    let files = vec![
        file("secrets/awsl.yaml", &[revoked.clone(), shared.clone()]),
        file("secrets/amac.yaml", &[shared.clone(), other.clone()]),
        file(
            "secrets/amac-intel.yaml",
            &[revoked.clone(), other.clone(), shared.clone()],
        ),
    ];
    let removal = AuthorizedKeyUpdate::for_host(
        "awsl",
        "hosts/awsl/authorized_keys",
        "ssh-ed25519 AAAA old",
    );
    let plan = RevocationPlan::new(
        "awsl",
        revoked.as_str(),
        &files,
        vec![removal.clone()],
        "ios-app",
    )
    .unwrap();
    assert_eq!(plan.host(), "awsl");
    assert_eq!(plan.recipient(), &revoked);
    assert_eq!(
        plan.files_to_rewrap().to_vec(),
        vec!["secrets/awsl.yaml", "secrets/amac-intel.yaml"]
    );
    assert_eq!(plan.authorized_key_removals(), &[removal]);
    assert_eq!(plan.audit().action, AuditAction::RevokeRecipient);
    assert_eq!(plan.audit().actor, "ios-app");
    assert_eq!(plan.audit().host, "awsl");
    assert_eq!(plan.audit().files, plan.files_to_rewrap());
}

#[test]
fn revocation_refuses_to_leave_a_file_with_zero_recipients() {
    let revoked = recipient(0);
    let only = vec![file("secrets/awsl.yaml", &[revoked.clone()])];
    assert_eq!(
        RevocationPlan::new("awsl", revoked.as_str(), &only, vec![], "actor").unwrap_err(),
        SecretsError::WouldLeaveEmptyFile {
            path: "secrets/awsl.yaml".to_string()
        }
    );
    let duplicated_only = vec![file("secrets/awsl.yaml", &[revoked.clone(), revoked.clone()])];
    assert_eq!(
        RevocationPlan::new(
            "awsl",
            revoked.as_str(),
            &duplicated_only,
            vec![],
            "actor",
        )
        .unwrap_err(),
        SecretsError::WouldLeaveEmptyFile {
            path: "secrets/awsl.yaml".to_string()
        }
    );
    assert!(matches!(
        RevocationPlan::new("awsl", "not-an-age-key", &only, vec![], "actor"),
        Err(SecretsError::InvalidRecipient { .. })
    ));
    let absent = recipient(9);
    assert_eq!(
        RevocationPlan::new("awsl", absent.as_str(), &only, vec![], "actor").unwrap_err(),
        SecretsError::RecipientNotFound { recipient: absent }
    );
}

#[test]
fn shared_recipient_retirement_is_gated_until_complete() {
    let shared = recipient(20);
    let host_a = recipient(0);
    let host_b = recipient(1);
    let files = vec![
        file("secrets/awsl.yaml", &[shared.clone(), host_a.clone()]),
        file("secrets/amac.yaml", &[host_b.clone()]),
    ];
    let targets = vec![
        MigrationTarget::new("awsl", vec![host_a.clone()]),
        MigrationTarget::new("amac", vec![host_b.clone()]),
    ];
    let mut completion = MigrationCompletion::new(shared.as_str(), targets).unwrap();
    assert_eq!(completion.shared_recipient(), &shared);
    assert_eq!(
        completion.check_retirement(&files).unwrap_err(),
        SecretsError::DecryptionNotVerified {
            file: "secrets/awsl.yaml".to_string()
        }
    );
    completion
        .record_verified_decryption("secrets/awsl.yaml")
        .unwrap();
    assert_eq!(
        completion.check_retirement(&files).unwrap_err(),
        SecretsError::DecryptionNotVerified {
            file: "secrets/amac.yaml".to_string()
        }
    );
    completion
        .record_verified_decryption("secrets/amac.yaml")
        .unwrap();
    // Recording again is idempotent.
    completion
        .record_verified_decryption("secrets/amac.yaml")
        .unwrap();
    assert_eq!(
        completion
            .record_verified_decryption("secrets/other.yaml")
            .unwrap_err(),
        SecretsError::UnknownTargetFile {
            file: "secrets/other.yaml".to_string()
        }
    );
    let retirement = completion.check_retirement(&files).unwrap();
    assert_eq!(retirement.shared_recipient(), &shared);
    assert_eq!(retirement.files_to_rewrap().to_vec(), vec!["secrets/awsl.yaml"]);

    let orphan = vec![
        files[0].clone(),
        files[1].clone(),
        file("secrets/apc.yaml", &[shared.clone()]),
    ];
    assert_eq!(
        completion.check_retirement(&orphan).unwrap_err(),
        SecretsError::WouldLeaveEmptyFile {
            path: "secrets/apc.yaml".to_string()
        }
    );
}

#[test]
fn shared_recipient_retirement_rejects_missing_or_unknown_own_keys() {
    let shared = recipient(20);
    let host_a = recipient(0);
    let files = vec![file(
        "secrets/awsl.yaml",
        &[shared.clone(), host_a.clone()],
    )];

    let mut missing = MigrationCompletion::new(
        shared.as_str(),
        vec![MigrationTarget::new("awsl", vec![])],
    )
    .unwrap();
    missing
        .record_verified_decryption("secrets/awsl.yaml")
        .unwrap();
    assert_eq!(
        missing.check_retirement(&files).unwrap_err(),
        SecretsError::MissingOwnRecipient {
            file: "secrets/awsl.yaml".to_string()
        }
    );

    let mut shared_only = MigrationCompletion::new(
        shared.as_str(),
        vec![MigrationTarget::new("awsl", vec![shared.clone()])],
    )
    .unwrap();
    shared_only
        .record_verified_decryption("secrets/awsl.yaml")
        .unwrap();
    assert_eq!(
        shared_only.check_retirement(&files).unwrap_err(),
        SecretsError::MissingOwnRecipient {
            file: "secrets/awsl.yaml".to_string()
        }
    );

    let unknown_own = recipient(5);
    let mut not_enrolled = MigrationCompletion::new(
        shared.as_str(),
        vec![MigrationTarget::new("awsl", vec![unknown_own.clone()])],
    )
    .unwrap();
    not_enrolled
        .record_verified_decryption("secrets/awsl.yaml")
        .unwrap();
    assert_eq!(
        not_enrolled.check_retirement(&files).unwrap_err(),
        SecretsError::OwnRecipientNotEnrolled {
            file: "secrets/awsl.yaml".to_string(),
            recipient: unknown_own,
        }
    );

    let mut duplicated = MigrationCompletion::new(
        shared.as_str(),
        vec![MigrationTarget::new(
            "awsl",
            vec![host_a.clone(), host_a.clone()],
        )],
    )
    .unwrap();
    duplicated
        .record_verified_decryption("secrets/awsl.yaml")
        .unwrap();
    assert!(matches!(
        duplicated.check_retirement(&files),
        Err(SecretsError::DuplicateRecipient { .. })
    ));

    let empty = MigrationCompletion::new(shared.as_str(), vec![]).unwrap();
    assert_eq!(
        empty.check_retirement(&files).unwrap_err(),
        SecretsError::NoMigrationTargets
    );

    assert!(matches!(
        MigrationCompletion::new(
            shared.as_str(),
            vec![
                MigrationTarget::new("awsl", vec![]),
                MigrationTarget::new("awsl", vec![]),
            ],
        ),
        Err(SecretsError::DuplicateHost { .. })
    ));
    assert!(matches!(
        MigrationCompletion::new(
            shared.as_str(),
            vec![MigrationTarget::new("not a host", vec![])],
        ),
        Err(SecretsError::InvalidHostName { .. })
    ));
}

#[test]
fn host_secret_paths_require_one_valid_host_file() {
    assert_eq!(host_secret_path("awsl").unwrap(), "secrets/awsl.yaml");
    assert_eq!(parse_host_secret_path("secrets/awsl.yaml").unwrap(), "awsl");
    assert_eq!(parse_host_secret_path("secrets/aphone.yaml").unwrap(), "aphone");
    for bad in [
        "/secrets/awsl.yaml",
        "secrets/awsl.yml",
        "secrets/sub/awsl.yaml",
        "secrets/../awsl.yaml",
        "secrets/.yaml",
        "secrets/anix.yaml",
        "local/secrets/secrets.yaml",
    ] {
        assert!(matches!(
            parse_host_secret_path(bad),
            Err(SecretsError::InvalidSecretPath { .. })
        ));
        assert!(validate_secret_files(&[bad], &[], &SopsConfig::default()).is_err());
    }
    assert!(matches!(
        host_secret_path("not a host"),
        Err(SecretsError::InvalidHostName { .. })
    ));
}
