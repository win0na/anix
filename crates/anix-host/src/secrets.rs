//! Secret ownership, migration planning, sops validation, and key lifecycle.
//!
//! Secrets move from the gitignored legacy `local/secrets/secrets.yaml` into
//! tracked per-host files `secrets/<host>.yaml`. [`plan_migration`] maps the
//! legacy secret names to their target host files without carrying ciphertext:
//! migration decrypts the legacy file and creates fresh encrypted files.
//!
//! [`Recipient`] is a validated age X25519 public key. [`SopsFileMetadata`],
//! [`CreationRule`], and [`SopsConfig`] model sops metadata and `.sops.yaml`
//! creation rules so [`validate_secret_files`] can check that inventory secret
//! paths, sops metadata, and creation rules agree.
//!
//! [`RotationPlan`], [`RevocationPlan`], and [`MigrationCompletion`] model the
//! key lifecycle. They validate their preconditions and list the files to
//! rewrap; actual rewrap, authorized-key editing, and audit persistence belong
//! to the caller. Audit records contain only action, actor, time placeholder,
//! host, and file names, never secret values.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::inventory::check_host_name;

/// The known secret entry names.
pub const KNOWN_SECRET_NAMES: &[&str] = &[
    "hcli-api-key",
    "apify-api-key",
    "cachix-token",
    "tailscale-authkey",
    "mac-builder-key",
    "mac-login-password",
];

/// The known hosts that own a per-host secret file.
///
/// `apc` is optional in a migration target list; the other three are the
/// default targets.
pub const KNOWN_SECRET_HOSTS: &[&str] = &["awsl", "amac", "amac-intel", "apc"];

/// The default migration target hosts.
pub const DEFAULT_MIGRATION_HOSTS: &[&str] = &["awsl", "amac", "amac-intel"];

/// Public key files that stay tracked as public files, never secret entries.
pub const PUBLIC_KEY_FILES: &[&str] = &["mac-builder.pub"];

/// The length of an age X25519 public key in characters.
pub const AGE_RECIPIENT_LEN: usize = 62;

/// The placeholder recorded in an audit record until execution fills it in.
pub const AUDIT_TIME_PLACEHOLDER: &str = "<timestamp>";

const BECH32_CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BASE_SECRET_HOSTS: &[&str] = &["awsl", "amac", "amac-intel", "apc"];
const BUILDER_KEY_HOSTS: &[&str] = &["awsl", "amac", "amac-intel"];
const MAC_PASSWORD_HOSTS: &[&str] = &["amac", "amac-intel"];

/// One secret lifecycle or validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretsError {
    /// A legacy secret name is not one of [`KNOWN_SECRET_NAMES`].
    UnknownSecret { name: String },
    /// A target host is not one of [`KNOWN_SECRET_HOSTS`].
    UnknownHost { host: String },
    /// A host appears twice in a host or target list.
    DuplicateHost { host: String },
    /// A host name is not a valid host name.
    InvalidHostName { host: String, reason: String },
    /// An age recipient is malformed.
    InvalidRecipient { recipient: String, reason: String },
    /// A secret path is not exactly `secrets/<host>.yaml`.
    InvalidSecretPath { path: String, reason: String },
    /// A secret file path appears more than once.
    DuplicateSecretFile { path: String },
    /// A recipient appears more than once in one metadata or rule list.
    DuplicateRecipient {
        context: String,
        recipient: Recipient,
    },
    /// An inventory secret file has no sops metadata.
    MissingSopsMetadata { path: String },
    /// Sops metadata names a file missing from the inventory secret list.
    UnexpectedSopsMetadata { path: String },
    /// No creation rule matches a secret file.
    MissingCreationRule { path: String },
    /// A creation rule and sops metadata disagree on recipients.
    RecipientMismatch {
        path: String,
        rule_pattern: String,
        metadata_recipients: Vec<Recipient>,
        rule_recipients: Vec<Recipient>,
    },
    /// A declared host key is missing from sops metadata or creation rules.
    HostKeyNotEnrolled {
        host: String,
        file: String,
        recipient: Recipient,
        location: EnrollmentLocation,
    },
    /// A lifecycle action names a recipient that appears in no sops file.
    RecipientNotFound { recipient: Recipient },
    /// A rotation must replace a recipient with a different one.
    RecipientNotDistinct,
    /// A rotation did not include authorized-key update info.
    MissingAuthorizedKeyUpdate,
    /// An authorized-key update entry is incomplete.
    InvalidAuthorizedKeyUpdate { reason: String },
    /// Revocation would leave a host file without any recipient.
    WouldLeaveEmptyFile { path: String },
    /// A migration target has no host or device recipient of its own.
    MissingOwnRecipient { file: String },
    /// A target's own recipient is absent from its sops metadata.
    OwnRecipientNotEnrolled { file: String, recipient: Recipient },
    /// A target file has no recorded verified decryption.
    DecryptionNotVerified { file: String },
    /// A decryption record names a file outside the migration targets.
    UnknownTargetFile { file: String },
    /// Migration completion has no target hosts.
    NoMigrationTargets,
}

/// Where a declared host key must be enrolled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentLocation {
    /// The file's sops metadata recipient list.
    SopsMetadata,
    /// The matching `.sops.yaml` creation rule.
    CreationRule,
}

impl fmt::Display for EnrollmentLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnrollmentLocation::SopsMetadata => f.write_str("sops metadata"),
            EnrollmentLocation::CreationRule => f.write_str("the .sops.yaml creation rule"),
        }
    }
}

impl fmt::Display for SecretsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretsError::UnknownSecret { name } => write!(f, "unknown secret name {name}"),
            SecretsError::UnknownHost { host } => write!(f, "unknown secret host {host}"),
            SecretsError::DuplicateHost { host } => write!(f, "duplicate host {host}"),
            SecretsError::InvalidHostName { host, reason } => {
                write!(f, "invalid host name {host}: {reason}")
            }
            SecretsError::InvalidRecipient { recipient, reason } => {
                write!(f, "invalid age recipient {recipient}: {reason}")
            }
            SecretsError::InvalidSecretPath { path, reason } => {
                write!(f, "invalid secret path {path}: {reason}")
            }
            SecretsError::DuplicateSecretFile { path } => {
                write!(f, "duplicate secret file {path}")
            }
            SecretsError::DuplicateRecipient { context, recipient } => {
                write!(f, "duplicate recipient {recipient} in {context}")
            }
            SecretsError::MissingSopsMetadata { path } => {
                write!(f, "missing sops metadata for {path}")
            }
            SecretsError::UnexpectedSopsMetadata { path } => {
                write!(f, "sops metadata for {path} has no inventory secret reference")
            }
            SecretsError::MissingCreationRule { path } => {
                write!(f, "no .sops.yaml creation rule matches {path}")
            }
            SecretsError::RecipientMismatch {
                path,
                rule_pattern,
                metadata_recipients,
                rule_recipients,
            } => write!(
                f,
                "recipients for {path} do not match creation rule {rule_pattern}: metadata [{}], rule [{}]",
                join_recipients(metadata_recipients),
                join_recipients(rule_recipients)
            ),
            SecretsError::HostKeyNotEnrolled {
                host,
                file,
                recipient,
                location,
            } => write!(
                f,
                "host {host} recipient {recipient} is not enrolled in {file} ({location})"
            ),
            SecretsError::RecipientNotFound { recipient } => {
                write!(f, "recipient {recipient} does not appear in any sops file")
            }
            SecretsError::RecipientNotDistinct => {
                f.write_str("the new recipient must differ from the old recipient")
            }
            SecretsError::MissingAuthorizedKeyUpdate => {
                f.write_str("rotation requires authorized-key update info")
            }
            SecretsError::InvalidAuthorizedKeyUpdate { reason } => {
                write!(f, "invalid authorized-key update: {reason}")
            }
            SecretsError::WouldLeaveEmptyFile { path } => {
                write!(f, "removing the recipient would leave {path} with no recipients")
            }
            SecretsError::MissingOwnRecipient { file } => {
                write!(f, "target file {file} has no host or device recipient of its own")
            }
            SecretsError::OwnRecipientNotEnrolled { file, recipient } => {
                write!(f, "target recipient {recipient} is not enrolled in {file}")
            }
            SecretsError::DecryptionNotVerified { file } => {
                write!(f, "decryption has not been verified for {file}")
            }
            SecretsError::UnknownTargetFile { file } => {
                write!(f, "{file} is not a target file of this migration")
            }
            SecretsError::NoMigrationTargets => {
                f.write_str("migration completion has no target hosts")
            }
        }
    }
}

impl std::error::Error for SecretsError {}

fn join_recipients(recipients: &[Recipient]) -> String {
    recipients
        .iter()
        .map(Recipient::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// Age recipients
// ---------------------------------------------------------------------------

/// A validated age X25519 public recipient.
///
/// Validation is deliberately basic: it requires the `age1` prefix, exactly
/// [`AGE_RECIPIENT_LEN`] characters, and only the lowercase bech32 data
/// charset after the prefix. It does not verify the bech32 checksum.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Recipient(String);

impl Recipient {
    /// Parse and validate an age X25519 public key.
    pub fn parse(text: impl Into<String>) -> Result<Self, SecretsError> {
        let text = text.into();
        if !text.starts_with("age1") {
            return Err(SecretsError::InvalidRecipient {
                recipient: text,
                reason: "it must start with age1".to_string(),
            });
        }
        if text.len() != AGE_RECIPIENT_LEN {
            return Err(SecretsError::InvalidRecipient {
                recipient: text,
                reason: format!("it must be exactly {AGE_RECIPIENT_LEN} characters"),
            });
        }
        let payload = &text.as_bytes()[4..];
        if payload.iter().any(|byte| !BECH32_CHARSET.contains(byte)) {
            return Err(SecretsError::InvalidRecipient {
                recipient: text,
                reason: "the payload must use only the lowercase bech32 charset".to_string(),
            });
        }
        Ok(Recipient(text))
    }

    /// The recipient as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Recipient {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Recipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Recipient {
    type Err = SecretsError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Recipient::parse(text)
    }
}

impl TryFrom<String> for Recipient {
    type Error = SecretsError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Recipient::parse(text)
    }
}

impl Serialize for Recipient {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Recipient {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Recipient::parse(text).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// Secret ownership and migration planning
// ---------------------------------------------------------------------------

/// The hosts that may read `secret_name`, or [`SecretsError::UnknownSecret`].
///
/// The base four secrets go to every target host file that reads them. The
/// Mac builder key goes to `awsl` and both Mac host files. The Mac login
/// password goes to both Mac host files only.
pub fn secret_hosts(secret_name: &str) -> Result<&'static [&'static str], SecretsError> {
    match secret_name {
        "hcli-api-key" | "apify-api-key" | "cachix-token" | "tailscale-authkey" => {
            Ok(BASE_SECRET_HOSTS)
        }
        "mac-builder-key" => Ok(BUILDER_KEY_HOSTS),
        "mac-login-password" => Ok(MAC_PASSWORD_HOSTS),
        other => Err(SecretsError::UnknownSecret {
            name: other.to_string(),
        }),
    }
}

/// Whether `value` names a tracked public key file rather than a secret.
///
/// Public keys such as `mac-builder.pub` move to tracked public files and must
/// never be secret entries.
pub fn is_public_key_file(value: &str) -> bool {
    let base = value.rsplit('/').next().unwrap_or(value);
    PUBLIC_KEY_FILES.contains(&base)
}

/// The tracked secret path `secrets/<host>.yaml` for a valid host name.
pub fn host_secret_path(host: &str) -> Result<String, SecretsError> {
    validate_host_name(host)?;
    Ok(format!("secrets/{host}.yaml"))
}

/// Parse `path` as `secrets/<host>.yaml` and return `<host>`.
///
/// Requires exactly one path component after `secrets/` and a valid host name.
pub fn parse_host_secret_path(path: &str) -> Result<&str, SecretsError> {
    let invalid = |reason: &str| SecretsError::InvalidSecretPath {
        path: path.to_string(),
        reason: reason.to_string(),
    };
    let Some(rest) = path.strip_prefix("secrets/") else {
        return Err(invalid("expected secrets/<host>.yaml"));
    };
    let Some(host) = rest.strip_suffix(".yaml") else {
        return Err(invalid("expected a .yaml file directly under secrets/"));
    };
    if host.is_empty() || host.contains('/') || host.contains('\\') {
        return Err(invalid("expected exactly secrets/<host>.yaml"));
    }
    if let Err(error) = check_host_name(host) {
        return Err(SecretsError::InvalidSecretPath {
            path: path.to_string(),
            reason: error.to_string(),
        });
    }
    Ok(host)
}

fn validate_host_name(host: &str) -> Result<(), SecretsError> {
    check_host_name(host).map_err(|error| SecretsError::InvalidHostName {
        host: host.to_string(),
        reason: error.to_string(),
    })
}

/// The secrets planned for one target host file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFilePlan {
    /// The target host name.
    pub host: String,
    /// The tracked file path `secrets/<host>.yaml`.
    pub path: String,
    /// The legacy secret names to encrypt into the fresh file.
    pub secret_names: Vec<String>,
}

/// A per-host migration plan.
///
/// The plan lists file paths and secret names only. Migration decrypts the
/// legacy file and creates fresh encrypted files, so no ciphertext or secret
/// value is carried in this plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPlan {
    files: Vec<SecretFilePlan>,
}

impl MigrationPlan {
    /// The target files in target-host order.
    pub fn files(&self) -> &[SecretFilePlan] {
        &self.files
    }

    /// The plan for `host`, if it is a target host.
    pub fn file_for_host(&self, host: &str) -> Option<&SecretFilePlan> {
        self.files.iter().find(|file| file.host == host)
    }
}

/// Plan the migration of `legacy_secret_names` into fresh per-host sops files.
///
/// Each legacy name must be known and each target host must be one of
/// [`KNOWN_SECRET_HOSTS`]. Duplicate target hosts are rejected. Every target
/// host gets a [`SecretFilePlan`], in the order given, with the legacy secrets
/// that host reads. Migration creates fresh encrypted files; it never copies
/// old ciphertext.
pub fn plan_migration<S, H>(
    legacy_secret_names: &[S],
    target_hosts: &[H],
) -> Result<MigrationPlan, SecretsError>
where
    S: AsRef<str>,
    H: AsRef<str>,
{
    let mut seen_secrets = BTreeSet::new();
    let mut named_ownership = Vec::new();
    for raw in legacy_secret_names {
        let name = raw.as_ref();
        let owners = secret_hosts(name)?;
        if seen_secrets.insert(name.to_string()) {
            named_ownership.push((name.to_string(), owners));
        }
    }

    let mut seen_hosts = BTreeSet::new();
    let mut hosts = Vec::new();
    for raw in target_hosts {
        let host = raw.as_ref();
        if !KNOWN_SECRET_HOSTS.contains(&host) {
            return Err(SecretsError::UnknownHost {
                host: host.to_string(),
            });
        }
        if !seen_hosts.insert(host.to_string()) {
            return Err(SecretsError::DuplicateHost {
                host: host.to_string(),
            });
        }
        hosts.push(host.to_string());
    }

    let mut files = Vec::with_capacity(hosts.len());
    for host in hosts {
        let mut secret_names = Vec::new();
        for (name, owners) in &named_ownership {
            if owners.contains(&host.as_str()) {
                secret_names.push(name.clone());
            }
        }
        files.push(SecretFilePlan {
            path: host_secret_path(&host)?,
            host,
            secret_names,
        });
    }
    Ok(MigrationPlan { files })
}

// ---------------------------------------------------------------------------
// Sops metadata and creation rules
// ---------------------------------------------------------------------------

/// The sops metadata for one tracked secret file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SopsFileMetadata {
    /// The file path, normally `secrets/<host>.yaml`.
    pub path: String,
    /// The recipients encrypted into the file. Validation rejects duplicates.
    pub recipients: Vec<Recipient>,
}

impl SopsFileMetadata {
    /// Metadata for `path` with `recipients`.
    pub fn new(path: impl Into<String>, recipients: Vec<Recipient>) -> Self {
        SopsFileMetadata {
            path: path.into(),
            recipients,
        }
    }
}

/// One `.sops.yaml` creation rule.
///
/// `path_pattern` is an exact path or a glob where `*` matches any characters
/// except `/`, such as `secrets/*.yaml` or `secrets/awsl.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreationRule {
    /// The path pattern the rule applies to.
    pub path_pattern: String,
    /// The recipients declared for matching files.
    pub recipients: Vec<Recipient>,
}

impl CreationRule {
    /// A creation rule for `path_pattern` with `recipients`.
    pub fn new(path_pattern: impl Into<String>, recipients: Vec<Recipient>) -> Self {
        CreationRule {
            path_pattern: path_pattern.into(),
            recipients,
        }
    }

    /// Whether this rule matches `path`.
    pub fn matches(&self, path: &str) -> bool {
        wildcard_match(&self.path_pattern, path)
    }
}

/// The `.sops.yaml` creation rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SopsConfig {
    /// Creation rules in evaluation order; the first matching rule applies.
    pub creation_rules: Vec<CreationRule>,
}

impl SopsConfig {
    /// A config with `creation_rules`.
    pub fn new(creation_rules: Vec<CreationRule>) -> Self {
        SopsConfig { creation_rules }
    }

    /// The first creation rule matching `path`, if any.
    pub fn creation_rule_for(&self, path: &str) -> Option<&CreationRule> {
        self.creation_rules
            .iter()
            .find(|rule| rule.matches(path))
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut reachable = vec![vec![false; text.len() + 1]; pattern.len() + 1];
    reachable[0][0] = true;
    for i in 0..pattern.len() {
        if pattern[i] == '*' {
            for j in 0..=text.len() {
                if reachable[i][j] {
                    reachable[i + 1][j] = true;
                }
            }
            for j in 0..text.len() {
                if reachable[i + 1][j] && text[j] != '/' {
                    reachable[i + 1][j + 1] = true;
                }
            }
        } else {
            for j in 0..text.len() {
                if reachable[i][j] && pattern[i] == text[j] {
                    reachable[i + 1][j + 1] = true;
                }
            }
        }
    }
    reachable[pattern.len()][text.len()]
}

fn check_duplicate_recipients(
    context: impl Into<String>,
    recipients: &[Recipient],
    errors: &mut Vec<SecretsError>,
) {
    let context = context.into();
    let mut seen = BTreeSet::new();
    for recipient in recipients {
        if !seen.insert(recipient) {
            errors.push(SecretsError::DuplicateRecipient {
                context: context.clone(),
                recipient: recipient.clone(),
            });
        }
    }
}

/// Validate inventory secret paths, sops metadata, and creation rules.
///
/// Checks that every inventory path is exactly `secrets/<host>.yaml`, that no
/// host file is duplicated, that every inventory file has sops metadata, that
/// each metadata file has a matching creation rule with the same recipient set,
/// and that no recipient is repeated in a metadata list or creation rule.
/// Reports every problem instead of stopping at the first one.
pub fn validate_secret_files<S: AsRef<str>>(
    inventory_secrets: &[S],
    sops_files: &[SopsFileMetadata],
    config: &SopsConfig,
) -> Result<(), Vec<SecretsError>> {
    let mut errors = Vec::new();

    let mut inventory_paths = BTreeSet::new();
    for raw in inventory_secrets {
        let path = raw.as_ref();
        match parse_host_secret_path(path) {
            Ok(_) => {
                if !inventory_paths.insert(path.to_string()) {
                    errors.push(SecretsError::DuplicateSecretFile {
                        path: path.to_string(),
                    });
                }
            }
            Err(error) => errors.push(error),
        }
    }

    let mut metadata_by_path: BTreeMap<String, &SopsFileMetadata> = BTreeMap::new();
    for file in sops_files {
        match parse_host_secret_path(&file.path) {
            Ok(_) => {
                if metadata_by_path.insert(file.path.clone(), file).is_some() {
                    errors.push(SecretsError::DuplicateSecretFile {
                        path: file.path.clone(),
                    });
                }
            }
            Err(error) => errors.push(error),
        }
        check_duplicate_recipients(
            format!("sops metadata for {}", file.path),
            &file.recipients,
            &mut errors,
        );
    }

    for path in &inventory_paths {
        if !metadata_by_path.contains_key(path) {
            errors.push(SecretsError::MissingSopsMetadata { path: path.clone() });
        }
    }
    for path in metadata_by_path.keys() {
        if !inventory_paths.contains(path) {
            errors.push(SecretsError::UnexpectedSopsMetadata { path: path.clone() });
        }
    }

    for rule in &config.creation_rules {
        check_duplicate_recipients(
            format!("creation rule {}", rule.path_pattern),
            &rule.recipients,
            &mut errors,
        );
    }

    for (path, file) in &metadata_by_path {
        let Some(rule) = config.creation_rule_for(path) else {
            errors.push(SecretsError::MissingCreationRule { path: path.clone() });
            continue;
        };
        let metadata_set: BTreeSet<&Recipient> = file.recipients.iter().collect();
        let rule_set: BTreeSet<&Recipient> = rule.recipients.iter().collect();
        if metadata_set != rule_set {
            let metadata_recipients: Vec<Recipient> = file
                .recipients
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let rule_recipients: Vec<Recipient> = rule
                .recipients
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            errors.push(SecretsError::RecipientMismatch {
                path: path.clone(),
                rule_pattern: rule.path_pattern.clone(),
                metadata_recipients,
                rule_recipients,
            });
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// A declared age public key for a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKeyDeclaration {
    /// The host that owns the key.
    pub host: String,
    /// The public recipient enrolled for that host.
    pub recipient: Recipient,
}

impl HostKeyDeclaration {
    /// Declare `recipient` as the host age key for `host`.
    pub fn new(host: impl Into<String>, recipient: Recipient) -> Self {
        HostKeyDeclaration {
            host: host.into(),
            recipient,
        }
    }
}

/// Validate that declared host key recipients are enrolled.
///
/// Each host's declared recipient must appear both in the sops metadata for
/// `secrets/<host>.yaml` and in the `.sops.yaml` creation rule matching that
/// file. Reports every problem instead of stopping at the first one.
pub fn validate_host_key_enrollment(
    host_keys: &[HostKeyDeclaration],
    sops_files: &[SopsFileMetadata],
    config: &SopsConfig,
) -> Result<(), Vec<SecretsError>> {
    let mut errors = Vec::new();
    let mut seen_hosts = BTreeSet::new();
    for declaration in host_keys {
        if let Err(error) = validate_host_name(&declaration.host) {
            errors.push(error);
            continue;
        }
        if !seen_hosts.insert(declaration.host.clone()) {
            errors.push(SecretsError::DuplicateHost {
                host: declaration.host.clone(),
            });
        }
        let path = match host_secret_path(&declaration.host) {
            Ok(path) => path,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        match sops_files.iter().find(|file| file.path == path) {
            Some(file) => {
                if !file.recipients.contains(&declaration.recipient) {
                    errors.push(SecretsError::HostKeyNotEnrolled {
                        host: declaration.host.clone(),
                        file: path.clone(),
                        recipient: declaration.recipient.clone(),
                        location: EnrollmentLocation::SopsMetadata,
                    });
                }
            }
            None => errors.push(SecretsError::MissingSopsMetadata { path: path.clone() }),
        }
        match config.creation_rule_for(&path) {
            Some(rule) => {
                if !rule.recipients.contains(&declaration.recipient) {
                    errors.push(SecretsError::HostKeyNotEnrolled {
                        host: declaration.host.clone(),
                        file: path,
                        recipient: declaration.recipient.clone(),
                        location: EnrollmentLocation::CreationRule,
                    });
                }
            }
            None => errors.push(SecretsError::MissingCreationRule { path }),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

// ---------------------------------------------------------------------------
// Lifecycle plans and audit records
// ---------------------------------------------------------------------------

/// The kind of lifecycle action recorded in the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    /// Replace one recipient with another.
    RotateRecipient,
    /// Remove a recipient.
    RevokeRecipient,
    /// Remove the shared legacy recipient after migration completes.
    RetireSharedRecipient,
}

/// A redacted audit record.
///
/// It holds the action kind, actor, time placeholder or execution time, host,
/// and affected file names. It never holds key material, recipients, or secret
/// values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    /// The action kind.
    pub action: AuditAction,
    /// Who requested the action.
    pub actor: String,
    /// The time placeholder until execution fills in the real time.
    pub time: String,
    /// The host or device the action targets.
    pub host: String,
    /// The affected file names.
    pub files: Vec<String>,
}

impl AuditRecord {
    /// Build a redacted audit record with [`AUDIT_TIME_PLACEHOLDER`].
    pub fn new(
        action: AuditAction,
        actor: impl Into<String>,
        host: impl Into<String>,
        files: Vec<String>,
    ) -> Self {
        AuditRecord {
            action,
            actor: actor.into(),
            time: AUDIT_TIME_PLACEHOLDER.to_string(),
            host: host.into(),
            files,
        }
    }

    /// Replace the time placeholder with the execution time.
    pub fn with_time(mut self, time: impl Into<String>) -> Self {
        self.time = time.into();
        self
    }
}

/// A public authorized-key file change tied to a lifecycle action.
///
/// `host` is `None` for repository-level keys. `public_key` is a public key or
/// fingerprint, never private key or secret material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizedKeyUpdate {
    /// The host whose authorized keys change, or `None` for repository keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The tracked authorized-key or public-key file path.
    pub path: String,
    /// The public key or fingerprint to add, replace, or remove.
    pub public_key: String,
}

/// An authorized-key removal is an authorized-key update entry.
pub type AuthorizedKeyRemoval = AuthorizedKeyUpdate;

impl AuthorizedKeyUpdate {
    /// An update for a host's authorized-key or public-key file.
    pub fn for_host(
        host: impl Into<String>,
        path: impl Into<String>,
        public_key: impl Into<String>,
    ) -> Self {
        AuthorizedKeyUpdate {
            host: Some(host.into()),
            path: path.into(),
            public_key: public_key.into(),
        }
    }

    /// An update for repository-level authorized keys.
    pub fn repository(path: impl Into<String>, public_key: impl Into<String>) -> Self {
        AuthorizedKeyUpdate {
            host: None,
            path: path.into(),
            public_key: public_key.into(),
        }
    }

    fn validate(&self) -> Result<(), SecretsError> {
        if let Some(host) = &self.host {
            if host.trim().is_empty() {
                return Err(SecretsError::InvalidAuthorizedKeyUpdate {
                    reason: "the host is empty".to_string(),
                });
            }
        }
        if self.path.trim().is_empty() {
            return Err(SecretsError::InvalidAuthorizedKeyUpdate {
                reason: "the path is empty".to_string(),
            });
        }
        if self.public_key.trim().is_empty() {
            return Err(SecretsError::InvalidAuthorizedKeyUpdate {
                reason: "the public key is empty".to_string(),
            });
        }
        Ok(())
    }
}

/// A plan to replace one recipient with another.
///
/// Construction validates the old recipient exists, the new recipient is valid
/// and distinct, and authorized-key update info is present. The plan lists the
/// sops files to rewrap and produces a redacted [`AuditRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationPlan {
    host: String,
    old_recipient: Recipient,
    new_recipient: Recipient,
    files_to_rewrap: Vec<String>,
    authorized_key_updates: Vec<AuthorizedKeyUpdate>,
    audit: AuditRecord,
}

impl RotationPlan {
    /// Build a rotation plan replacing `old_recipient` with `new_recipient`.
    ///
    /// Affected files are the sops files whose metadata contains the old
    /// recipient. At least one authorized-key update is required.
    pub fn new(
        host: impl Into<String>,
        old_recipient: impl AsRef<str>,
        new_recipient: impl AsRef<str>,
        sops_files: &[SopsFileMetadata],
        authorized_key_updates: Vec<AuthorizedKeyUpdate>,
        actor: impl Into<String>,
    ) -> Result<Self, SecretsError> {
        let host = host.into();
        if host.trim().is_empty() {
            return Err(SecretsError::InvalidHostName {
                host,
                reason: "the host is empty".to_string(),
            });
        }
        let old_recipient = Recipient::parse(old_recipient.as_ref().to_string())?;
        let new_recipient = Recipient::parse(new_recipient.as_ref().to_string())?;
        if old_recipient == new_recipient {
            return Err(SecretsError::RecipientNotDistinct);
        }
        if authorized_key_updates.is_empty() {
            return Err(SecretsError::MissingAuthorizedKeyUpdate);
        }
        for update in &authorized_key_updates {
            update.validate()?;
        }
        let mut files_to_rewrap = Vec::new();
        for file in sops_files {
            if file.recipients.contains(&old_recipient)
                && !files_to_rewrap.contains(&file.path)
            {
                files_to_rewrap.push(file.path.clone());
            }
        }
        if files_to_rewrap.is_empty() {
            return Err(SecretsError::RecipientNotFound {
                recipient: old_recipient,
            });
        }
        let audit = AuditRecord::new(
            AuditAction::RotateRecipient,
            actor,
            host.clone(),
            files_to_rewrap.clone(),
        );
        Ok(RotationPlan {
            host,
            old_recipient,
            new_recipient,
            files_to_rewrap,
            authorized_key_updates,
            audit,
        })
    }

    /// The host or device the rotation targets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The recipient being replaced.
    pub fn old_recipient(&self) -> &Recipient {
        &self.old_recipient
    }

    /// The replacement recipient.
    pub fn new_recipient(&self) -> &Recipient {
        &self.new_recipient
    }

    /// The sops files to rewrap.
    pub fn files_to_rewrap(&self) -> &[String] {
        &self.files_to_rewrap
    }

    /// The authorized-key updates that accompany the rotation.
    pub fn authorized_key_updates(&self) -> &[AuthorizedKeyUpdate] {
        &self.authorized_key_updates
    }

    /// The redacted audit record for the rotation.
    pub fn audit(&self) -> &AuditRecord {
        &self.audit
    }
}

/// A plan to remove one recipient from the files where it appears.
///
/// Construction refuses a removal that would leave any host file with no
/// recipients. The plan lists files to rewrap, authorized-key removals, and a
/// redacted audit record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationPlan {
    host: String,
    recipient: Recipient,
    files_to_rewrap: Vec<String>,
    authorized_key_removals: Vec<AuthorizedKeyUpdate>,
    audit: AuditRecord,
}

impl RevocationPlan {
    /// Build a revocation plan removing `recipient`.
    ///
    /// Only files whose metadata contains the recipient are rewrapped. The
    /// plan fails with [`SecretsError::WouldLeaveEmptyFile`] when removing the
    /// recipient would leave a file with zero recipients.
    pub fn new(
        host: impl Into<String>,
        recipient: impl AsRef<str>,
        sops_files: &[SopsFileMetadata],
        authorized_key_removals: Vec<AuthorizedKeyUpdate>,
        actor: impl Into<String>,
    ) -> Result<Self, SecretsError> {
        let host = host.into();
        if host.trim().is_empty() {
            return Err(SecretsError::InvalidHostName {
                host,
                reason: "the host is empty".to_string(),
            });
        }
        let recipient = Recipient::parse(recipient.as_ref().to_string())?;
        for removal in &authorized_key_removals {
            removal.validate()?;
        }
        let mut files_to_rewrap = Vec::new();
        for file in sops_files {
            if !file.recipients.contains(&recipient) {
                continue;
            }
            if !file.recipients.iter().any(|other| other != &recipient) {
                return Err(SecretsError::WouldLeaveEmptyFile {
                    path: file.path.clone(),
                });
            }
            if !files_to_rewrap.contains(&file.path) {
                files_to_rewrap.push(file.path.clone());
            }
        }
        if files_to_rewrap.is_empty() {
            return Err(SecretsError::RecipientNotFound { recipient });
        }
        let audit = AuditRecord::new(
            AuditAction::RevokeRecipient,
            actor,
            host.clone(),
            files_to_rewrap.clone(),
        );
        Ok(RevocationPlan {
            host,
            recipient,
            files_to_rewrap,
            authorized_key_removals,
            audit,
        })
    }

    /// The host or device the revocation targets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The recipient being removed.
    pub fn recipient(&self) -> &Recipient {
        &self.recipient
    }

    /// The sops files to rewrap after removing the recipient.
    pub fn files_to_rewrap(&self) -> &[String] {
        &self.files_to_rewrap
    }

    /// The authorized-key removals that accompany the revocation.
    pub fn authorized_key_removals(&self) -> &[AuthorizedKeyUpdate] {
        &self.authorized_key_removals
    }

    /// The redacted audit record for the revocation.
    pub fn audit(&self) -> &AuditRecord {
        &self.audit
    }
}

/// One target file's own recipients for shared-recipient retirement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationTarget {
    /// The target host that owns `secrets/<host>.yaml`.
    pub host: String,
    /// The host or device recipients owned by this target.
    pub recipients: Vec<Recipient>,
}

impl MigrationTarget {
    /// A target host with its own host or device recipients.
    pub fn new(host: impl Into<String>, recipients: Vec<Recipient>) -> Self {
        MigrationTarget {
            host: host.into(),
            recipients,
        }
    }
}

/// Tracks migration completion before the shared legacy recipient retires.
///
/// Every target file must have its own host or device recipients and a recorded
/// verified decryption before [`check_retirement`](Self::check_retirement)
/// allows the shared recipient to be removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationCompletion {
    shared_recipient: Recipient,
    targets: Vec<MigrationTarget>,
    verified_decryption: BTreeSet<String>,
}

impl MigrationCompletion {
    /// Start tracking completion for `targets` and the shared legacy recipient.
    ///
    /// Target host names must be valid and unique.
    pub fn new(
        shared_recipient: impl AsRef<str>,
        targets: Vec<MigrationTarget>,
    ) -> Result<Self, SecretsError> {
        let shared_recipient = Recipient::parse(shared_recipient.as_ref().to_string())?;
        let mut seen_hosts = BTreeSet::new();
        for target in &targets {
            validate_host_name(&target.host)?;
            if !seen_hosts.insert(target.host.clone()) {
                return Err(SecretsError::DuplicateHost {
                    host: target.host.clone(),
                });
            }
        }
        Ok(MigrationCompletion {
            shared_recipient,
            targets,
            verified_decryption: BTreeSet::new(),
        })
    }

    /// The shared legacy recipient to retire.
    pub fn shared_recipient(&self) -> &Recipient {
        &self.shared_recipient
    }

    /// The migration targets.
    pub fn targets(&self) -> &[MigrationTarget] {
        &self.targets
    }

    /// Record verified decryption for one target file.
    ///
    /// `file` must be a target file `secrets/<host>.yaml`. Recording is
    /// idempotent.
    pub fn record_verified_decryption(
        &mut self,
        file: impl AsRef<str>,
    ) -> Result<(), SecretsError> {
        let file = file.as_ref();
        let known = self
            .targets
            .iter()
            .any(|target| host_secret_path(&target.host).is_ok_and(|path| path == file));
        if !known {
            return Err(SecretsError::UnknownTargetFile {
                file: file.to_string(),
            });
        }
        self.verified_decryption.insert(file.to_string());
        Ok(())
    }

    /// Check completion and plan the shared recipient's retirement.
    ///
    /// Every target file must have at least one own recipient other than the
    /// shared recipient, every own recipient must be enrolled in the file's
    /// sops metadata, and verified decryption must be recorded for the file.
    /// The returned plan removes the shared recipient from every metadata file
    /// where it appears, refusing if that would leave a file empty.
    pub fn check_retirement(
        &self,
        sops_files: &[SopsFileMetadata],
    ) -> Result<SharedRecipientRetirement, SecretsError> {
        if self.targets.is_empty() {
            return Err(SecretsError::NoMigrationTargets);
        }
        let mut seen_paths = BTreeSet::new();
        for file in sops_files {
            if !seen_paths.insert(file.path.as_str()) {
                return Err(SecretsError::DuplicateSecretFile {
                    path: file.path.clone(),
                });
            }
        }
        for target in &self.targets {
            let path = host_secret_path(&target.host)?;
            let mut seen_recipients = BTreeSet::new();
            for recipient in &target.recipients {
                if !seen_recipients.insert(recipient) {
                    return Err(SecretsError::DuplicateRecipient {
                        context: format!("target {}", target.host),
                        recipient: recipient.clone(),
                    });
                }
            }
            let has_own = target
                .recipients
                .iter()
                .any(|recipient| recipient != &self.shared_recipient);
            if !has_own {
                return Err(SecretsError::MissingOwnRecipient { file: path });
            }
            let file = sops_files
                .iter()
                .find(|file| file.path == path)
                .ok_or_else(|| SecretsError::MissingSopsMetadata { path: path.clone() })?;
            for recipient in &target.recipients {
                if recipient == &self.shared_recipient {
                    continue;
                }
                if !file.recipients.contains(recipient) {
                    return Err(SecretsError::OwnRecipientNotEnrolled {
                        file: path.clone(),
                        recipient: recipient.clone(),
                    });
                }
            }
            if !self.verified_decryption.contains(&path) {
                return Err(SecretsError::DecryptionNotVerified { file: path });
            }
        }
        let mut files_to_rewrap = Vec::new();
        for file in sops_files {
            if !file.recipients.contains(&self.shared_recipient) {
                continue;
            }
            if !file
                .recipients
                .iter()
                .any(|recipient| recipient != &self.shared_recipient)
            {
                return Err(SecretsError::WouldLeaveEmptyFile {
                    path: file.path.clone(),
                });
            }
            files_to_rewrap.push(file.path.clone());
        }
        Ok(SharedRecipientRetirement {
            shared_recipient: self.shared_recipient.clone(),
            files_to_rewrap,
        })
    }
}

/// The files to rewrap when retiring the shared legacy recipient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedRecipientRetirement {
    shared_recipient: Recipient,
    files_to_rewrap: Vec<String>,
}

impl SharedRecipientRetirement {
    /// The shared recipient being retired.
    pub fn shared_recipient(&self) -> &Recipient {
        &self.shared_recipient
    }

    /// The files to rewrap without the shared recipient.
    pub fn files_to_rewrap(&self) -> &[String] {
        &self.files_to_rewrap
    }
}

#[cfg(test)]
mod tests;
