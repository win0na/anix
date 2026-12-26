//! The host inventory shared by the CLI, the native core, and the app.
//!
//! [`Inventory`] is the committed `hosts/inventory.toml`: a schema version and
//! the host entries. [`Registry`] is `hosts/registry.toml`: the roles and
//! modules an entry may name. Every host entry is self-contained; nothing in
//! one entry depends on another at runtime.
//!
//! # Layers and merge
//!
//! Layers merge lowest to highest precedence: the committed
//! `hosts/inventory.toml` first, then the optional `local/inventory.toml`, and
//! on a device its local storage last. [`merge`] matches entries by host
//! `name` and is deterministic:
//!
//! - A host that appears only in a later layer is appended in layer order.
//! - Scalar fields (`class`, `system`, `deploy.transport`, ...) take the later
//!   value. An optional field the later layer omits keeps the earlier value.
//! - Nested tables such as `deploy` merge field by field, the later value
//!   winning.
//! - Lists (`roles`, `tags`, `modules`, `secrets`) replace wholesale, even
//!   with an empty list. TOML has no way to say "keep the earlier list": an
//!   omitted list deserializes as empty, so a local override repeats every
//!   list it keeps.
//!
//! [`merge_validated`] validates every layer and then the merged result. A
//! duplicate name inside one layer fails before merging could collapse it.
//! `null` is invalid because TOML has no null.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

/// The only inventory schema version this crate reads.
pub const SCHEMA_VERSION: u32 = 1;
/// The longest host name, in bytes.
pub const MAX_HOST_NAME_LEN: usize = 32;
/// The app and project name is not a host name.
pub const RESERVED_HOST_NAME: &str = "anix";

/// The committed host manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub version: u32,
    #[serde(default)]
    pub hosts: Vec<Host>,
}

impl Default for Inventory {
    fn default() -> Self {
        Inventory {
            version: SCHEMA_VERSION,
            hosts: Vec::new(),
        }
    }
}

impl Inventory {
    /// Validate the schema and every entry against the registry.
    pub fn validate(&self, registry: &Registry) -> Result<(), Vec<InventoryError>> {
        self.validate_optional(Some(registry))
    }

    /// Validate without a registry, skipping the role and module checks.
    pub fn validate_optional(
        &self,
        registry: Option<&Registry>,
    ) -> Result<(), Vec<InventoryError>> {
        let mut errors = Vec::new();
        if self.version != SCHEMA_VERSION {
            errors.push(InventoryError::Version {
                found: self.version,
            });
        }
        let mut seen = BTreeSet::new();
        for host in &self.hosts {
            host.validate(registry, &mut errors);
            if !seen.insert(host.name.as_str()) {
                errors.push(InventoryError::DuplicateHost {
                    name: host.name.clone(),
                });
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// The entry named `name`, if any.
    pub fn host(&self, name: &str) -> Option<&Host> {
        self.hosts.iter().find(|host| host.name == name)
    }

    /// The inventory as JSON, for the app and native bridges.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// One host entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    pub class: Class,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// Required, but may be empty.
    pub roles: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub modules: Vec<String>,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy: Option<Deploy>,
}

impl Host {
    fn validate(&self, registry: Option<&Registry>, errors: &mut Vec<InventoryError>) {
        if let Err(error) = check_host_name(&self.name) {
            errors.push(error);
        }
        if self.class == Class::Windows {
            if self.system.is_some() {
                errors.push(InventoryError::UnexpectedSystem {
                    name: self.name.clone(),
                    class: self.class,
                });
            }
        } else {
            match self.system.as_deref() {
                Some(system) if !system.is_empty() => {}
                _ => errors.push(InventoryError::MissingSystem {
                    name: self.name.clone(),
                    class: self.class,
                }),
            }
        }
        if let Some(registry) = registry {
            for role in &self.roles {
                if !registry.has_role(role) {
                    errors.push(InventoryError::UnknownRole {
                        host: self.name.clone(),
                        role: role.clone(),
                    });
                }
            }
            for module in &self.modules {
                if !registry.has_module(module) {
                    errors.push(InventoryError::UnknownModule {
                        host: self.name.clone(),
                        module: module.clone(),
                    });
                }
            }
        }
        for secret in &self.secrets {
            if !valid_secret_path(secret) {
                errors.push(InventoryError::InvalidSecret {
                    host: self.name.clone(),
                    secret: secret.clone(),
                });
            }
        }
        match &self.deploy {
            Some(deploy) => {
                if !self.class.supports_deploy() {
                    errors.push(InventoryError::DeployUnsupported {
                        host: self.name.clone(),
                        class: self.class,
                    });
                }
                match deploy.transport.as_deref() {
                    Some("ssh") => {}
                    Some(transport) => errors.push(InventoryError::InvalidTransport {
                        host: self.name.clone(),
                        transport: transport.to_string(),
                    }),
                    None => errors.push(InventoryError::MissingTransport {
                        host: self.name.clone(),
                    }),
                }
                if let Some(key) = &deploy.host_key {
                    if !valid_host_key(key) {
                        errors.push(InventoryError::InvalidHostKey {
                            host: self.name.clone(),
                            key: key.clone(),
                        });
                    }
                }
            }
            None => {}
        }
    }

    /// Merge a higher-precedence entry with the same name into this one.
    fn merge(&mut self, higher: &Host) {
        self.class = higher.class;
        if higher.system.is_some() {
            self.system = higher.system.clone();
        }
        self.roles = higher.roles.clone();
        self.tags = higher.tags.clone();
        self.modules = higher.modules.clone();
        self.secrets = higher.secrets.clone();
        match (&mut self.deploy, &higher.deploy) {
            (Some(lower), Some(higher)) => lower.merge(higher),
            (None, Some(higher)) => self.deploy = Some(higher.clone()),
            _ => {}
        }
    }
}

/// What kind of machine an entry describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    Nixos,
    NixosWsl,
    Darwin,
    Ios,
    Windows,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Nixos => "nixos",
            Class::NixosWsl => "nixos-wsl",
            Class::Darwin => "darwin",
            Class::Ios => "ios",
            Class::Windows => "windows",
        }
    }

    /// Whether the class can carry a `deploy` table.
    pub fn supports_deploy(self) -> bool {
        matches!(self, Class::Nixos | Class::NixosWsl | Class::Darwin)
    }
}

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deployment settings for a host. `transport` is required and must be
/// `ssh`; the remaining fields are optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deploy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The pinned SHA-256 host key fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    /// The full base64 host public key for `buildMachines.publicHostKey`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_host_key: Option<String>,
}

impl Deploy {
    fn merge(&mut self, higher: &Deploy) {
        if higher.transport.is_some() {
            self.transport = higher.transport.clone();
        }
        if higher.port.is_some() {
            self.port = higher.port;
        }
        if higher.user.is_some() {
            self.user = higher.user.clone();
        }
        if higher.host_key.is_some() {
            self.host_key = higher.host_key.clone();
        }
        if higher.public_host_key.is_some() {
            self.public_host_key = higher.public_host_key.clone();
        }
    }
}

/// The roles and modules a config repository allows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    #[serde(default)]
    pub roles: Vec<String>,
    /// Module name to its relative path in the Nix configuration.
    #[serde(default)]
    pub modules: BTreeMap<String, String>,
}

impl Registry {
    pub fn parse(text: &str) -> Result<Self, InventoryError> {
        toml::from_str(text).map_err(|error| InventoryError::Parse {
            source: error.to_string(),
        })
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|known| known == role)
    }

    pub fn has_module(&self, module: &str) -> bool {
        self.modules.contains_key(module)
    }
}

/// Parse one inventory layer from TOML.
pub fn parse(text: &str) -> Result<Inventory, InventoryError> {
    toml::from_str(text).map_err(|error| InventoryError::Parse {
        source: error.to_string(),
    })
}

/// Merge layers lowest to highest precedence without validating.
///
/// The result keeps the highest layer's schema version. Validate it with
/// [`Inventory::validate`], or use [`merge_validated`].
pub fn merge(layers: &[Inventory]) -> Inventory {
    let mut merged = Inventory {
        version: layers.last().map_or(SCHEMA_VERSION, |layer| layer.version),
        hosts: Vec::new(),
    };
    for layer in layers {
        for host in &layer.hosts {
            match merged
                .hosts
                .iter_mut()
                .find(|existing| existing.name == host.name)
            {
                Some(existing) => existing.merge(host),
                None => merged.hosts.push(host.clone()),
            }
        }
    }
    merged
}

/// Merge layers and validate every layer and the merged result.
pub fn merge_validated(
    layers: &[Inventory],
    registry: Option<&Registry>,
) -> Result<Inventory, Vec<InventoryError>> {
    let mut errors = Vec::new();
    for layer in layers {
        if let Err(layer_errors) = layer.validate_optional(registry) {
            errors.extend(layer_errors);
        }
    }
    let merged = merge(layers);
    if let Err(merged_errors) = merged.validate_optional(registry) {
        errors.extend(merged_errors);
    }
    // A layer error usually reappears on the merged entry; report it once.
    let mut unique: Vec<InventoryError> = Vec::new();
    for error in errors {
        if !unique.contains(&error) {
            unique.push(error);
        }
    }
    if unique.is_empty() {
        Ok(merged)
    } else {
        Err(unique)
    }
}

/// A pinned host key is a `SHA256:` base64 fingerprint: 32 bytes, so 43
/// base64 characters, optionally padded to 44 with `=`.
fn valid_host_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix("SHA256:") else {
        return false;
    };
    let body = rest.strip_suffix('=').unwrap_or(rest);
    body.len() == 43
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
}

/// Check the name shape: `^a[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$`, at most 32
/// characters, no trailing hyphen.
pub fn check_host_name_shape(name: &str) -> Result<(), InventoryError> {
    let bytes = name.as_bytes();
    if bytes.len() > MAX_HOST_NAME_LEN {
        return Err(InventoryError::HostName {
            name: name.to_string(),
            reason: format!("it is longer than {MAX_HOST_NAME_LEN} characters"),
        });
    }
    let valid = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let shape = bytes.len() >= 2
        && bytes[0] == b'a'
        && valid(bytes[1])
        && valid(bytes[bytes.len() - 1])
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|byte| valid(*byte) || *byte == b'-');
    if shape {
        Ok(())
    } else {
        Err(InventoryError::HostName {
            name: name.to_string(),
            reason: "it must match ^a[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$".to_string(),
        })
    }
}

/// Check the name shape and reject the reserved name `anix`.
pub fn check_host_name(name: &str) -> Result<(), InventoryError> {
    check_host_name_shape(name)?;
    if name == RESERVED_HOST_NAME {
        return Err(InventoryError::ReservedName {
            name: name.to_string(),
        });
    }
    Ok(())
}

/// A tracked relative path `secrets/<name>.yaml` with no parent segments.
pub fn valid_secret_path(secret: &str) -> bool {
    let path = Path::new(secret);
    if path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    let under_secrets = matches!(
        components.next(),
        Some(Component::Normal(first)) if first == "secrets"
    );
    let rest: Vec<Component<'_>> = components.collect();
    under_secrets
        && !rest.is_empty()
        && rest
            .iter()
            .all(|component| matches!(component, Component::Normal(_)))
        && path
            .extension()
            .is_some_and(|extension| extension == "yaml")
}

/// One schema or merge error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InventoryError {
    Parse { source: String },
    Version { found: u32 },
    HostName { name: String, reason: String },
    ReservedName { name: String },
    DuplicateHost { name: String },
    MissingSystem { name: String, class: Class },
 UnexpectedSystem { name: String, class: Class },
 MissingTransport { host: String },
 InvalidTransport { host: String, transport: String },
 InvalidHostKey { host: String, key: String },
    UnknownRole { host: String, role: String },
    UnknownModule { host: String, module: String },
    InvalidSecret { host: String, secret: String },
    DeployUnsupported { host: String, class: Class },
}

impl fmt::Display for InventoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InventoryError::Parse { source } => write!(f, "not valid TOML: {source}"),
            InventoryError::Version { found } => write!(
                f,
                "unsupported inventory version {found}; this build reads version {SCHEMA_VERSION}"
            ),
            InventoryError::HostName { name, reason } => {
                write!(f, "invalid host name {name}: {reason}")
            }
            InventoryError::ReservedName { name } => {
                write!(f, "the host name {name} is reserved for the app and project")
            }
            InventoryError::DuplicateHost { name } => write!(f, "duplicate host name {name}"),
            InventoryError::MissingSystem { name, class } => {
                write!(f, "host {name} of class {class} needs a system")
            }
            InventoryError::UnexpectedSystem { name, class } => {
                write!(f, "host {name} of class {class} must not set a system")
            }
            InventoryError::MissingTransport { host } => {
                write!(f, "host {host} deploy table needs transport = \"ssh\"")
            }
            InventoryError::InvalidTransport { host, transport } => write!(
                f,
                "host {host} has the unsupported deploy transport {transport}: expected ssh"
            ),
            InventoryError::InvalidHostKey { host, key } => write!(
                f,
                "host {host} has the invalid host_key {key}: expected a SHA256: fingerprint"
            ),
            InventoryError::UnknownRole { host, role } => {
                write!(f, "host {host} uses the unknown role {role}")
            }
            InventoryError::UnknownModule { host, module } => {
                write!(f, "host {host} uses the unknown module {module}")
            }
            InventoryError::InvalidSecret { host, secret } => write!(
                f,
                "host {host} has the invalid secret reference {secret}: expected secrets/<name>.yaml"
            ),
            InventoryError::DeployUnsupported { host, class } => {
                write!(f, "host {host} of class {class} cannot have a deploy table")
            }
        }
    }
}

impl std::error::Error for InventoryError {}

#[cfg(test)]
mod tests;
