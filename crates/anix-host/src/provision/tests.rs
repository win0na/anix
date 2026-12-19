use std::io;
use std::path::{Path, PathBuf};

use crate::broker::capability::Entropy;

use super::hostkey::base64_encode;
use super::*;

fn offered(seed: &[u8]) -> HostKeyPin {
    HostKeyPin::from_key(HostKeyType::Ed25519, &base64_encode(seed)).unwrap()
}

fn known_hosts_line(host: &str, key_type: &str, key: &[u8]) -> String {
    format!("{host} {key_type} {}", base64_encode(key))
}

struct FixedEntropy(u8);

impl Entropy for FixedEntropy {
    fn fill(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        for byte in buffer {
            *byte = self.0;
            self.0 = self.0.wrapping_add(1);
        }
        Ok(())
    }
}

struct FailingEntropy;

impl Entropy for FailingEntropy {
    fn fill(&mut self, _buffer: &mut [u8]) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Other, "no entropy"))
    }
}

fn join_token_seeded(host: &str, seed: u8) -> (JoinToken, JoinSecret) {
    JoinToken::generate_with(
        &mut FixedEntropy(seed),
        host,
        JoinPurpose::Install,
        100,
        vec!["ssh-ed25519 AAAA test".to_string()],
    )
    .unwrap()
}

fn join_token(host: &str) -> (JoinToken, JoinSecret) {
    join_token_seeded(host, 7)
}

// Host key pinning

#[test]
fn a_fingerprint_is_stable_for_the_same_key() {
    let key = b"the same key blob";
    let first = Fingerprint::of_key(key);
    assert_eq!(first, Fingerprint::of_key(key));
    assert_ne!(first, Fingerprint::of_key(b"another key"));

    let text = first.to_string();
    assert!(text.starts_with("SHA256:"), "{text}");
    assert_eq!(text.len(), "SHA256:".len() + 43);
    assert_eq!(Fingerprint::parse(&text).unwrap(), first);
}

#[test]
fn a_fingerprint_may_carry_one_padding_character() {
    let fingerprint = Fingerprint::of_key(b"key");
    let padded = format!("{fingerprint}=");
    assert_eq!(Fingerprint::parse(&padded).unwrap(), fingerprint);
}

#[test]
fn fingerprint_parsing_rejects_bad_input() {
    assert!(matches!(
        Fingerprint::parse("SHA1:abc"),
        Err(HostKeyError::FingerprintFormat { .. })
    ));
    assert!(matches!(
        Fingerprint::parse("SHA256:short"),
        Err(HostKeyError::FingerprintFormat { .. })
    ));
    assert!(matches!(
        Fingerprint::parse(&format!("SHA256:{}", "!".repeat(43))),
        Err(HostKeyError::FingerprintFormat { .. })
    ));
    // 43 base64 characters that leave non-zero trailing bits.
    assert!(matches!(
        Fingerprint::parse(&format!("SHA256:{}B", "A".repeat(42))),
        Err(HostKeyError::FingerprintFormat { .. })
    ));
    assert!(matches!(
        Fingerprint::parse(&format!("SHA256:{}", "A".repeat(42))),
        Err(HostKeyError::FingerprintFormat { .. })
    ));
}

#[test]
fn a_known_hosts_line_names_the_host_and_key_type() {
    let key = b"host key blob";
    let line = known_hosts_line("example.test", "ssh-ed25519", key);
    let pin = HostKeyPin::from_known_hosts(&line).unwrap();
    assert_eq!(pin.host(), Some("example.test"));
    assert_eq!(pin.key_type(), Some(HostKeyType::Ed25519));
    assert_eq!(pin.fingerprint(), Fingerprint::of_key(key));
}

#[test]
fn known_hosts_refuses_unknown_and_legacy_key_types() {
    let key = base64_encode(b"blob");
    assert!(matches!(
        HostKeyPin::from_known_hosts(&format!("host ssh-foo {key}")),
        Err(HostKeyError::UnsupportedKeyType { .. })
    ));
    assert!(matches!(
        HostKeyPin::from_known_hosts(&format!("host ssh-dss {key}")),
        Err(HostKeyError::LegacyKeyType { .. })
    ));
    let pin = HostKeyPin::from_known_hosts_with_legacy(&format!("host ssh-dss {key}"), true).unwrap();
    assert_eq!(pin.key_type(), Some(HostKeyType::Dss));
}

#[test]
fn known_hosts_rejects_malformed_lines() {
    for line in [
        "",
        "# a comment",
        "host ssh-ed25519",
        "host ssh-ed25519 AAAA extra",
        "@revoked host ssh-ed25519 AAAA",
    ] {
        assert!(
            matches!(
                HostKeyPin::from_known_hosts(line),
                Err(HostKeyError::KnownHostsFormat { .. })
            ),
            "{line:?}"
        );
    }
}

#[test]
fn known_hosts_rejects_invalid_base64() {
    assert!(matches!(
        HostKeyPin::from_known_hosts("host ssh-ed25519 not-base64!"),
        Err(HostKeyError::KeyMaterial { .. })
    ));
}

#[test]
fn verify_reports_first_use_match_and_mismatch() {
    let pin = offered(b"first");
    let same = offered(b"first");
    let other = offered(b"other");

    assert_eq!(verify_host_key(None, &same), HostKeyVerdict::FirstUse);
    assert_eq!(verify_host_key(Some(&pin), &same), HostKeyVerdict::Match);
    assert_eq!(verify_host_key(Some(&pin), &other), HostKeyVerdict::Mismatch);

    assert!(HostKeyVerdict::FirstUse.accepts());
    assert!(HostKeyVerdict::FirstUse.is_first_use());
    assert!(HostKeyVerdict::Match.accepts());
    assert!(!HostKeyVerdict::Mismatch.accepts());
}

#[test]
fn a_store_refuses_an_unconfirmed_replacement() {
    let mut store = HostKeyStore::new();
    let pin = offered(b"first");

    assert_eq!(store.verify("ahost", &pin).unwrap(), HostKeyVerdict::FirstUse);
    store.accept("ahost", pin.clone(), ReplacePin::Refuse).unwrap();
    assert_eq!(store.verify("ahost", &pin).unwrap(), HostKeyVerdict::Match);

    let replacement = offered(b"second");
    let error = store
        .accept("ahost", replacement.clone(), ReplacePin::Refuse)
        .unwrap_err();
    assert!(matches!(error, HostKeyError::ReplaceNotConfirmed { .. }));
    // A mismatch is a hard error, not a verdict.
    assert!(matches!(
        store.verify("ahost", &replacement),
        Err(HostKeyError::PinMismatch { .. })
    ));
    assert_eq!(store.pin("ahost").unwrap(), &pin);
}

#[test]
fn a_confirmed_replacement_changes_the_pin() {
    let mut store = HostKeyStore::new();
    store
        .accept("ahost", offered(b"first"), ReplacePin::Refuse)
        .unwrap();
    let replacement = offered(b"second");
    store
        .accept("ahost", replacement.clone(), ReplacePin::Confirmed)
        .unwrap();
    assert_eq!(store.pin("ahost"), Some(&replacement));
    assert_eq!(
        store.verify("ahost", &replacement).unwrap(),
        HostKeyVerdict::Match
    );
}

#[test]
fn an_empty_host_is_refused() {
    let mut store = HostKeyStore::new();
    assert!(matches!(
        store.accept("", offered(b"first"), ReplacePin::Refuse),
        Err(HostKeyError::EmptyHost)
    ));
}

// Preflight and typed confirmation

fn disk(path: &str) -> DiskInfo {
    DiskInfo {
        path: PathBuf::from(path),
        model: "Test Disk".to_string(),
        serial: "SN123".to_string(),
        size_bytes: 512_000_000_000,
        partitions: vec![PartitionInfo {
            path: PathBuf::from(format!("{path}1")),
            size_bytes: 1000,
            filesystem: Some("ext4".to_string()),
        }],
    }
}

fn preflight() -> Preflight {
    Preflight {
        host: "ahost".to_string(),
        os: "NixOS".to_string(),
        arch: "x86_64-linux".to_string(),
        disks: vec![disk("/dev/nvme0n1"), disk("/dev/sda")],
        dangerous_actions: vec!["erase /dev/nvme0n1".to_string()],
    }
}

#[test]
fn an_exact_confirmation_selects_the_disk() {
    let preflight = preflight();
    let confirmation = Confirmation::new("ahost", "/dev/nvme0n1");
    let selected = preflight.confirm(&confirmation).unwrap();
    assert_eq!(selected.path, PathBuf::from("/dev/nvme0n1"));
    assert_eq!(selected.serial, "SN123");
}

#[test]
fn a_host_mismatch_names_the_expected_host() {
    let error = preflight()
        .confirm(&Confirmation::new("bhost", "/dev/nvme0n1"))
        .unwrap_err();
    assert_eq!(
        error,
        PreflightError::HostMismatch {
            expected: "ahost".to_string(),
            typed: "bhost".to_string(),
        }
    );
    let text = error.to_string();
    assert!(text.contains("ahost"), "{text}");
    assert!(text.contains("bhost"), "{text}");
}

#[test]
fn an_unlisted_disk_lists_the_available_disks() {
    let error = plan_install(&preflight(), "ahost", Path::new("/dev/vda")).unwrap_err();
    assert_eq!(
        error,
        PreflightError::DiskMismatch {
            typed: PathBuf::from("/dev/vda"),
            available: vec![PathBuf::from("/dev/nvme0n1"), PathBuf::from("/dev/sda")],
        }
    );
    let text = error.to_string();
    assert!(text.contains("/dev/nvme0n1"), "{text}");
    assert!(text.contains("/dev/sda"), "{text}");
}

#[test]
fn an_empty_preflight_says_it_found_no_disks() {
    let empty = Preflight {
        disks: Vec::new(),
        ..preflight()
    };
    let error = plan_install(&empty, "ahost", Path::new("/dev/sda")).unwrap_err();
    assert!(error.to_string().contains("no disks"), "{error}");
}

#[test]
fn plan_install_refuses_a_host_mismatch() {
    assert!(matches!(
        plan_install(&preflight(), "bhost", Path::new("/dev/nvme0n1")),
        Err(PreflightError::HostMismatch { .. })
    ));
}

#[test]
fn plan_install_carries_the_dangerous_actions() {
    let plan = plan_install(&preflight(), "ahost", Path::new("/dev/sda")).unwrap();
    assert_eq!(plan.host, "ahost");
    assert_eq!(plan.disk.path, PathBuf::from("/dev/sda"));
    assert_eq!(
        plan.dangerous_actions,
        vec!["erase /dev/nvme0n1".to_string()]
    );
}

// Join tokens

#[test]
fn a_generated_token_stores_only_the_hash() {
    let (token, secret) = join_token("ahost");
    assert_ne!(token.token_hash(), secret.expose());
    assert_eq!(token.token_hash().len(), 64);
    assert_eq!(
        token.token_hash(),
        hex_encode(&sha256(secret.expose().as_bytes()))
    );
    assert!(!format!("{secret:?}").contains(secret.expose()));
    assert!(!format!("{token:?}").contains(secret.expose()));
    assert!(!format!("{secret}").contains(secret.expose()));
}

#[test]
fn a_token_redeems_once() {
    let (mut token, secret) = join_token("ahost");
    let outcome = token.redeem(&secret, "ahost", JoinPurpose::Install, 50);
    let redeemed = outcome.clone().redeemed().unwrap();
    assert!(outcome.is_redeemed());
    assert_eq!(redeemed.host, "ahost");
    assert_eq!(redeemed.purpose, JoinPurpose::Install);
    assert_eq!(redeemed.public_keys, vec!["ssh-ed25519 AAAA test".to_string()]);
    assert!(token.is_used());
    assert_eq!(
        token.redeem(&secret, "ahost", JoinPurpose::Install, 50),
        RedeemOutcome::AlreadyUsed
    );
}

#[test]
fn an_expired_token_is_refused() {
    let (mut token, secret) = join_token("ahost");
    assert_eq!(token.expires_at(), 100);
    assert!(token.is_expired(100));
    assert_eq!(
        token.redeem(&secret, "ahost", JoinPurpose::Install, 100),
        RedeemOutcome::Expired
    );
    assert_eq!(
        token.redeem(&secret, "ahost", JoinPurpose::Install, 101),
        RedeemOutcome::Expired
    );
    assert!(!token.is_used());
    assert!(token
        .redeem(&secret, "ahost", JoinPurpose::Install, 99)
        .is_redeemed());
}

#[test]
fn a_token_is_bound_to_its_host_and_purpose() {
    let (mut token, secret) = join_token("ahost");
    assert_eq!(
        token.redeem(&secret, "bhost", JoinPurpose::Install, 10),
        RedeemOutcome::WrongHost
    );
    assert_eq!(
        token.redeem(&secret, "ahost", JoinPurpose::Reenroll, 10),
        RedeemOutcome::WrongPurpose
    );
    // Failed attempts do not consume the token.
    assert!(!token.is_used());
    assert!(token
        .redeem(&secret, "ahost", JoinPurpose::Install, 10)
        .is_redeemed());
}

#[test]
fn another_secret_is_rejected() {
    let (mut token, _secret) = join_token("ahost");
    let other = JoinSecret::parse(&"ab".repeat(32)).unwrap();
    assert_eq!(
        token.redeem(&other, "ahost", JoinPurpose::Install, 10),
        RedeemOutcome::Rejected
    );
    assert!(!token.is_used());
}

#[test]
fn a_secret_is_64_hex_characters() {
    assert!(JoinSecret::parse(&"a".repeat(64)).is_ok());
    assert!(JoinSecret::parse(&"A".repeat(64)).is_ok());
    for bad in ["", "abc", &"g".repeat(64), &"a".repeat(63)] {
        assert!(
            matches!(JoinSecret::parse(bad), Err(TokenError::SecretFormat { .. })),
            "{bad:?}"
        );
    }
}

#[test]
fn generation_draws_from_the_entropy_source() {
    let (first, first_secret) = join_token_seeded("ahost", 1);
    let (second, second_secret) = join_token_seeded("ahost", 2);
    assert_ne!(first_secret, second_secret);
    assert_ne!(first.token_hash(), second.token_hash());
}

#[test]
fn a_token_needs_a_host_and_entropy() {
    assert!(matches!(
        JoinToken::generate_with(
            &mut FixedEntropy(0),
            "",
            JoinPurpose::Install,
            100,
            Vec::new()
        ),
        Err(TokenError::EmptyHost)
    ));
    assert!(matches!(
        JoinToken::generate_with(
            &mut FailingEntropy,
            "ahost",
            JoinPurpose::Install,
            100,
            Vec::new()
        ),
        Err(TokenError::Entropy(_))
    ));
}

// Installer bundles

fn parameters() -> HostParameters {
    HostParameters {
        host: "ahost".to_string(),
        repo_url: "https://example.test/anix".to_string(),
        repo_ref: "main".to_string(),
        public_keys: vec!["ssh-ed25519 AAAA test".to_string()],
        token_hash: "ab".repeat(32),
    }
}

fn installer() -> InstallerRef {
    InstallerRef {
        id: "anix-installer".to_string(),
        version: "0.1.0".to_string(),
        sha256: "cd".repeat(32),
    }
}

fn bundle() -> InstallerBundle {
    InstallerBundle {
        installer: installer(),
        parameters: parameters(),
    }
}

fn parameters_toml() -> String {
    format!(
        "host = \"ahost\"\n\
         repo_url = \"https://example.test/anix\"\n\
         repo_ref = \"main\"\n\
         public_keys = [\"ssh-ed25519 AAAA test\"]\n\
         token_hash = \"{}\"\n",
        "ab".repeat(32)
    )
}

#[test]
fn a_complete_bundle_validates() {
    bundle().validate().unwrap();
    assert_eq!(HostParameters::parse(&parameters_toml()).unwrap(), parameters());
}

#[test]
fn missing_fields_are_reported() {
    let changes: [fn(&mut HostParameters); 5] = [
        |parameters| parameters.host.clear(),
        |parameters| parameters.repo_url.clear(),
        |parameters| parameters.repo_ref.clear(),
        |parameters| parameters.public_keys.clear(),
        |parameters| parameters.token_hash.clear(),
    ];
    for change in changes {
        let mut parameters = parameters();
        change(&mut parameters);
        assert!(
            matches!(parameters.validate(), Err(BundleError::Missing { .. })),
            "{parameters:?}"
        );
    }

    let mut installer = installer();
    installer.id.clear();
    assert!(matches!(
        installer.validate(),
        Err(BundleError::Missing { field: "id" })
    ));
}

#[test]
fn invalid_hashes_are_reported() {
    let mut parameters = parameters();
    parameters.token_hash = "not-a-hash".to_string();
    assert!(matches!(
        parameters.validate(),
        Err(BundleError::Invalid {
            field: "token_hash",
            ..
        })
    ));

    for bad in ["abc".to_string(), "zz".repeat(32), "ab".repeat(31)] {
        let mut installer = installer();
        installer.sha256 = bad;
        assert!(matches!(
            installer.validate(),
            Err(BundleError::Invalid { field: "sha256", .. })
        ));
    }
}

#[test]
fn an_invalid_host_name_is_reported() {
    let mut parameters = parameters();
    parameters.host = "Invalid Host".to_string();
    assert!(matches!(
        parameters.validate(),
        Err(BundleError::Invalid { field: "host", .. })
    ));
}

#[test]
fn a_private_key_field_is_refused_before_deserialization() {
    let text = format!("{}private_key = \"secret\"\n", parameters_toml());
    assert!(matches!(
        HostParameters::parse(&text),
        Err(BundleError::PrivateKeyMaterial { field }) if field == "private_key"
    ));
}

#[test]
fn a_field_name_with_private_variants_is_refused() {
    for field in ["privateKey", "ssh_private_key", "secret", "passphrase"] {
        let text = format!("{}{field} = \"x\"\n", parameters_toml());
        assert!(
            matches!(
                HostParameters::parse(&text),
                Err(BundleError::PrivateKeyMaterial { .. })
            ),
            "{field}"
        );
    }
}

#[test]
fn private_key_material_in_a_value_is_refused() {
    let mut parameters = parameters();
    parameters.public_keys =
        vec!["-----BEGIN OPENSSH PRIVATE KEY-----AAAA".to_string()];
    assert!(matches!(
        parameters.validate(),
        Err(BundleError::PrivateKeyMaterial { .. })
    ));
}

#[test]
fn unknown_parameter_fields_fail_to_parse() {
    let text = format!("{}extra = \"x\"\n", parameters_toml());
    assert!(matches!(
        HostParameters::parse(&text),
        Err(BundleError::Parse { .. })
    ));
}

#[test]
fn a_bundle_round_trips_through_toml() {
    let bundle = bundle();
    let text = toml::to_string(&bundle).unwrap();
    let parsed: InstallerBundle = toml::from_str(&text).unwrap();
    assert_eq!(parsed, bundle);
    parsed.validate().unwrap();
}
