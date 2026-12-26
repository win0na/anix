//! Installer bundles: a static installer reference plus per-host parameters.
//!
//! [`InstallerBundle`] keeps the signed installer ([`InstallerRef`]: id,
//! version, and SHA-256) apart from the parameters that differ per host
//! ([`HostParameters`]: host name, repository URL and ref, enrollment public
//! keys, and the join token hash).
//!
//! Parameters never carry private key material. The typed form denies unknown
//! fields, [`HostParameters::parse`] refuses a field whose name looks private,
//! and [`HostParameters::validate`] refuses private key material in any
//! value.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::parse_sha256_hex;

/// The static installer a bundle references.
///
/// The installer is signed once; a bundle only points at it by id, version,
/// and the SHA-256 of its payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerRef {
    /// Stable installer identifier, e.g. `anix-installer`.
    pub id: String,
    /// Installer version.
    pub version: String,
    /// SHA-256 of the signed installer payload, as 64 hex characters.
    pub sha256: String,
}

impl InstallerRef {
    /// Validate the id, version, and payload hash.
    pub fn validate(&self) -> Result<(), BundleError> {
        check_required("id", &self.id)?;
        check_required("version", &self.version)?;
        check_sha256("sha256", &self.sha256)
    }
}

/// The parameters that differ per host.
///
/// This type never holds a private key. Deserialization denies unknown
/// fields, so a private key field cannot be smuggled in by name, and
/// validation rejects private key material in the values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostParameters {
    /// The host name to install.
    pub host: String,
    /// The configuration repository URL.
    pub repo_url: String,
    /// The repository ref or commit to check out.
    pub repo_ref: String,
    /// The enrollment public keys, as authorized-key lines.
    pub public_keys: Vec<String>,
    /// SHA-256 of the join secret, as 64 hex characters.
    pub token_hash: String,
}

impl HostParameters {
    /// Parse per-host parameters from TOML and validate them.
    ///
    /// A field whose name looks like private key material is refused before
    /// deserialization, so the error is [`BundleError::PrivateKeyMaterial`]
    /// rather than a generic unknown-field error.
    pub fn parse(text: &str) -> Result<Self, BundleError> {
        let table: toml::Table = toml::from_str(text).map_err(|error| BundleError::Parse {
            source: error.to_string(),
        })?;
        for field in table.keys() {
            if is_private_field(field) {
                return Err(BundleError::PrivateKeyMaterial {
                    field: field.clone(),
                });
            }
        }
        let parameters: HostParameters =
            toml::from_str(text).map_err(|error| BundleError::Parse {
                source: error.to_string(),
            })?;
        parameters.validate()?;
        Ok(parameters)
    }

    /// Validate every required field and refuse private key material.
    pub fn validate(&self) -> Result<(), BundleError> {
        check_required("host", &self.host)?;
        crate::inventory::check_host_name(&self.host).map_err(|error| {
            BundleError::Invalid {
                field: "host",
                reason: error.to_string(),
            }
        })?;
        check_required("repo_url", &self.repo_url)?;
        check_required("repo_ref", &self.repo_ref)?;
        if self.public_keys.is_empty() {
            return Err(BundleError::Missing {
                field: "public_keys",
            });
        }
        for (index, key) in self.public_keys.iter().enumerate() {
            if key.trim().is_empty() {
                return Err(BundleError::Invalid {
                    field: "public_keys",
                    reason: format!("entry {index} is empty"),
                });
            }
            if looks_private(key) {
                return Err(BundleError::PrivateKeyMaterial {
                    field: format!("public_keys[{index}]"),
                });
            }
            if key.chars().any(char::is_control) {
                return Err(BundleError::Invalid {
                    field: "public_keys",
                    reason: format!("entry {index} has control characters"),
                });
            }
        }
        check_sha256("token_hash", &self.token_hash)
    }
}

/// A static installer reference and the parameters for one host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerBundle {
    /// The signed installer.
    pub installer: InstallerRef,
    /// The per-host parameters.
    pub parameters: HostParameters,
}

impl InstallerBundle {
    /// Validate the installer reference and the host parameters.
    pub fn validate(&self) -> Result<(), BundleError> {
        self.installer.validate()?;
        self.parameters.validate()
    }
}

/// One installer bundle error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleError {
    /// A required field is empty or absent.
    Missing { field: &'static str },
    /// A field has an invalid value.
    Invalid {
        field: &'static str,
        reason: String,
    },
    /// A field carries private key material.
    PrivateKeyMaterial { field: String },
    /// The TOML did not parse.
    Parse { source: String },
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BundleError::Missing { field } => {
                write!(f, "the installer bundle is missing {field}")
            }
            BundleError::Invalid { field, reason } => {
                write!(f, "the installer bundle field {field} is invalid: {reason}")
            }
            BundleError::PrivateKeyMaterial { field } => write!(
                f,
                "{field} looks like private key material and must not be in per-host parameters"
            ),
            BundleError::Parse { source } => write!(f, "not valid TOML: {source}"),
        }
    }
}

impl std::error::Error for BundleError {}

/// Check that a required field is present and safe.
fn check_required(field: &'static str, value: &str) -> Result<(), BundleError> {
    if value.trim().is_empty() {
        return Err(BundleError::Missing { field });
    }
    if looks_private(value) {
        return Err(BundleError::PrivateKeyMaterial {
            field: field.to_string(),
        });
    }
    if value.chars().any(char::is_control) {
        return Err(BundleError::Invalid {
            field,
            reason: "it has control characters".to_string(),
        });
    }
    Ok(())
}

/// Check that a field is a 64-hex-character SHA-256.
fn check_sha256(field: &'static str, value: &str) -> Result<(), BundleError> {
    if value.is_empty() {
        return Err(BundleError::Missing { field });
    }
    if parse_sha256_hex(value).is_none() {
        return Err(BundleError::Invalid {
            field,
            reason: "expected 64 hex characters".to_string(),
        });
    }
    Ok(())
}

/// Whether a field name looks like private key material.
fn is_private_field(name: &str) -> bool {
    let normalized: String = name
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .map(|character| character.to_ascii_lowercase())
        .collect();
    normalized.contains("private")
        || normalized.contains("secret")
        || normalized.contains("passphrase")
        || normalized.contains("password")
        || normalized == "identity"
        || normalized == "seed"
        || normalized == "mnemonic"
}

/// Whether a value contains a private key marker.
fn looks_private(value: &str) -> bool {
    let upper = value.to_ascii_uppercase();
    upper.contains("PRIVATE KEY") || upper.contains("BEGIN OPENSSH")
}
