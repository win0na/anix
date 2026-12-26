//! SSH host key pinning.
//!
//! A pin is a SHA-256 fingerprint of the SSH host key blob, the same value
//! OpenSSH prints as `SHA256:...`. It can be parsed from that fingerprint or
//! from a `known_hosts` line, which also names the host and the key type.
//!
//! Trust on first use: an unpinned host yields [`HostKeyVerdict::FirstUse`],
//! and the caller pins the key after the user confirms. Once pinned, the same
//! key is [`HostKeyVerdict::Match`] and any other key is
//! [`HostKeyVerdict::Mismatch`] - a hard refusal, not a prompt. Replacing a
//! pin requires [`ReplacePin::Confirmed`].

use std::collections::BTreeMap;
use std::fmt;

use super::sha256;

/// The SSH host key algorithms a pin may name.
///
/// `ssh-ed25519`, `ecdsa-sha2-nistp256`, and `ssh-rsa` are accepted by
/// default. `ssh-dss` is obsolete and only accepted when the caller explicitly
/// allows legacy keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HostKeyType {
    /// `ssh-ed25519`
    Ed25519,
    /// `ecdsa-sha2-nistp256`
    EcdsaP256,
    /// `ssh-rsa`
    Rsa,
    /// `ssh-dss`, obsolete and refused unless explicitly allowed.
    Dss,
}

impl HostKeyType {
    /// Every key type, in preference order.
    pub const ALL: [HostKeyType; 4] = [
        HostKeyType::Ed25519,
        HostKeyType::EcdsaP256,
        HostKeyType::Rsa,
        HostKeyType::Dss,
    ];

    /// The OpenSSH algorithm name.
    pub fn as_str(self) -> &'static str {
        match self {
            HostKeyType::Ed25519 => "ssh-ed25519",
            HostKeyType::EcdsaP256 => "ecdsa-sha2-nistp256",
            HostKeyType::Rsa => "ssh-rsa",
            HostKeyType::Dss => "ssh-dss",
        }
    }

    /// Parse an OpenSSH algorithm name.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "ssh-ed25519" => Some(HostKeyType::Ed25519),
            "ecdsa-sha2-nistp256" => Some(HostKeyType::EcdsaP256),
            "ssh-rsa" => Some(HostKeyType::Rsa),
            "ssh-dss" => Some(HostKeyType::Dss),
            _ => None,
        }
    }

    /// Whether this algorithm is obsolete and needs explicit allowance.
    pub fn is_legacy(self) -> bool {
        matches!(self, HostKeyType::Dss)
    }
}

impl fmt::Display for HostKeyType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A SHA-256 host key fingerprint: `SHA256:` plus 43 unpadded base64
/// characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// The fingerprint of a raw SSH public key blob.
    pub fn of_key(key: &[u8]) -> Self {
        Fingerprint(sha256(key))
    }

    /// Parse `SHA256:<43 base64 characters>`.
    ///
    /// One trailing `=` padding character is tolerated, matching the
    /// inventory's host key validation.
    pub fn parse(text: &str) -> Result<Self, HostKeyError> {
        let Some(rest) = text.strip_prefix("SHA256:") else {
            return Err(HostKeyError::FingerprintFormat {
                reason: "expected the SHA256: prefix",
            });
        };
        let body = rest.strip_suffix('=').unwrap_or(rest);
        if body.len() != 43 {
            return Err(HostKeyError::FingerprintFormat {
                reason: "expected 43 base64 characters after SHA256:",
            });
        }
        let bytes = base64_decode(body)
            .map_err(|reason| HostKeyError::FingerprintFormat { reason })?;
        let hash: [u8; 32] = bytes
            .try_into()
            .map_err(|_| HostKeyError::FingerprintFormat {
                reason: "it does not decode to 32 bytes",
            })?;
        Ok(Fingerprint(hash))
    }

    /// The raw SHA-256 digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SHA256:{}", base64_encode(&self.0))
    }
}

/// A pinned host key.
///
/// A fingerprint pin has no host or key type. A `known_hosts` pin carries
/// both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyPin {
    fingerprint: Fingerprint,
    host: Option<String>,
    key_type: Option<HostKeyType>,
}

impl HostKeyPin {
    /// Parse a bare `SHA256:` fingerprint.
    pub fn from_fingerprint(text: &str) -> Result<Self, HostKeyError> {
        Ok(HostKeyPin {
            fingerprint: Fingerprint::parse(text)?,
            host: None,
            key_type: None,
        })
    }

    /// Parse one `known_hosts` line: `host keytype base64`.
    ///
    /// Obsolete `ssh-dss` keys are refused.
    pub fn from_known_hosts(line: &str) -> Result<Self, HostKeyError> {
        Self::parse_known_hosts(line, false)
    }

    /// Parse one `known_hosts` line, allowing obsolete `ssh-dss` keys when
    /// `allow_ssh_dss` is true.
    pub fn from_known_hosts_with_legacy(
        line: &str,
        allow_ssh_dss: bool,
    ) -> Result<Self, HostKeyError> {
        Self::parse_known_hosts(line, allow_ssh_dss)
    }

    fn parse_known_hosts(line: &str, allow_ssh_dss: bool) -> Result<Self, HostKeyError> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return Err(HostKeyError::KnownHostsFormat {
                reason: "expected host, key type, and base64 key",
            });
        }
        let mut fields = trimmed.split_whitespace();
        let host = fields.next().ok_or(HostKeyError::KnownHostsFormat {
            reason: "expected host, key type, and base64 key",
        })?;
        if host.starts_with('@') {
            return Err(HostKeyError::KnownHostsFormat {
                reason: "markers such as @cert-authority and @revoked are not supported",
            });
        }
        let key_type_name = fields.next().ok_or(HostKeyError::KnownHostsFormat {
            reason: "expected host, key type, and base64 key",
        })?;
        let key_base64 = fields.next().ok_or(HostKeyError::KnownHostsFormat {
            reason: "expected host, key type, and base64 key",
        })?;
        if fields.next().is_some() {
            return Err(HostKeyError::KnownHostsFormat {
                reason: "expected exactly host, key type, and base64 key",
            });
        }
        let key_type =
            HostKeyType::parse(key_type_name).ok_or_else(|| HostKeyError::UnsupportedKeyType {
                key_type: key_type_name.to_string(),
            })?;
        if key_type.is_legacy() && !allow_ssh_dss {
            return Err(HostKeyError::LegacyKeyType {
                key_type: key_type.to_string(),
            });
        }
        let pin = HostKeyPin::from_key(key_type, key_base64)?;
        Ok(HostKeyPin {
            host: Some(host.to_string()),
            ..pin
        })
    }

    /// Build a pin from a key type and its base64 SSH public key blob.
    ///
    /// Passing [`HostKeyType::Dss`] is the explicit allowance for the legacy
    /// algorithm.
    pub fn from_key(key_type: HostKeyType, key_base64: &str) -> Result<Self, HostKeyError> {
        let blob =
            base64_decode(key_base64).map_err(|reason| HostKeyError::KeyMaterial { reason })?;
        if blob.is_empty() {
            return Err(HostKeyError::KeyMaterial {
                reason: "the key is empty",
            });
        }
        Ok(HostKeyPin {
            fingerprint: Fingerprint::of_key(&blob),
            host: None,
            key_type: Some(key_type),
        })
    }

    /// The pinned fingerprint.
    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }

    /// The host from a `known_hosts` line, if any.
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// The key type from a `known_hosts` line, if any.
    pub fn key_type(&self) -> Option<HostKeyType> {
        self.key_type
    }

    /// Whether both pins name the same key.
    pub fn matches(&self, other: &HostKeyPin) -> bool {
        self.fingerprint == other.fingerprint
    }
}

/// The result of comparing an offered host key with the stored pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyVerdict {
    /// The offered key is the pinned key.
    Match,
    /// The offered key differs from the pin. Trust must be refused.
    Mismatch,
    /// The host has no pin yet. Pin the key only after the user confirms.
    FirstUse,
}

impl HostKeyVerdict {
    /// Whether the offered key may be trusted.
    pub fn accepts(self) -> bool {
        !matches!(self, HostKeyVerdict::Mismatch)
    }

    /// Whether this is a first use that still needs confirmation.
    pub fn is_first_use(self) -> bool {
        matches!(self, HostKeyVerdict::FirstUse)
    }
}

/// Compare an offered host key with an optional stored pin.
///
/// This is the pure decision. [`HostKeyStore::verify`] turns a mismatch into
/// an error.
pub fn verify_host_key(pinned: Option<&HostKeyPin>, offered: &HostKeyPin) -> HostKeyVerdict {
    match pinned {
        None => HostKeyVerdict::FirstUse,
        Some(pin) if pin.matches(offered) => HostKeyVerdict::Match,
        Some(_) => HostKeyVerdict::Mismatch,
    }
}

/// Whether an existing pin may be replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplacePin {
    /// Refuse a different key.
    Refuse,
    /// Replace the pin after the user explicitly confirmed it.
    Confirmed,
}

/// Per-host pins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostKeyStore {
    pins: BTreeMap<String, HostKeyPin>,
}

impl HostKeyStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of pinned hosts.
    pub fn len(&self) -> usize {
        self.pins.len()
    }

    /// Whether no host is pinned.
    pub fn is_empty(&self) -> bool {
        self.pins.is_empty()
    }

    /// The pin for `host`, if any.
    pub fn pin(&self, host: &str) -> Option<&HostKeyPin> {
        self.pins.get(host)
    }

    /// Compare an offered key with the pin for `host`.
    ///
    /// A [`HostKeyVerdict::Mismatch`] is returned as
    /// [`HostKeyError::PinMismatch`]: the caller must refuse the connection.
    pub fn verify(&self, host: &str, offered: &HostKeyPin) -> Result<HostKeyVerdict, HostKeyError> {
        let verdict = verify_host_key(self.pins.get(host), offered);
        match (verdict, self.pins.get(host)) {
            (HostKeyVerdict::Mismatch, Some(pin)) => Err(HostKeyError::PinMismatch {
                host: host.to_string(),
                pinned: pin.fingerprint(),
                offered: offered.fingerprint(),
            }),
            (verdict, _) => Ok(verdict),
        }
    }

    /// Record `pin` for `host`.
    ///
    /// An identical pin is a no-op. A different pin is refused unless
    /// `replace` is [`ReplacePin::Confirmed`].
    pub fn accept(
        &mut self,
        host: &str,
        pin: HostKeyPin,
        replace: ReplacePin,
    ) -> Result<(), HostKeyError> {
        if host.is_empty() {
            return Err(HostKeyError::EmptyHost);
        }
        match self.pins.get(host) {
            None => {
                self.pins.insert(host.to_string(), pin);
                Ok(())
            }
            Some(existing) if existing.matches(&pin) => Ok(()),
            Some(existing) => {
                if replace == ReplacePin::Refuse {
                    return Err(HostKeyError::ReplaceNotConfirmed {
                        host: host.to_string(),
                        pinned: existing.fingerprint(),
                        offered: pin.fingerprint(),
                    });
                }
                self.pins.insert(host.to_string(), pin);
                Ok(())
            }
        }
    }
}

/// One host key parsing or pinning error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyError {
    /// The text is not a `SHA256:` fingerprint.
    FingerprintFormat { reason: &'static str },
    /// The line is not `host keytype base64`.
    KnownHostsFormat { reason: &'static str },
    /// The key algorithm is not one this build knows.
    UnsupportedKeyType { key_type: String },
    /// The key algorithm is obsolete and was not explicitly allowed.
    LegacyKeyType { key_type: String },
    /// The base64 key does not decode.
    KeyMaterial { reason: &'static str },
    /// The host name is empty.
    EmptyHost,
    /// An existing pin names another key.
    PinMismatch {
        host: String,
        pinned: Fingerprint,
        offered: Fingerprint,
    },
    /// A pin change was not explicitly confirmed.
    ReplaceNotConfirmed {
        host: String,
        pinned: Fingerprint,
        offered: Fingerprint,
    },
}

impl fmt::Display for HostKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostKeyError::FingerprintFormat { reason } => {
                write!(f, "invalid host key fingerprint: {reason}")
            }
            HostKeyError::KnownHostsFormat { reason } => {
                write!(f, "invalid known_hosts line: {reason}")
            }
            HostKeyError::UnsupportedKeyType { key_type } => {
                write!(f, "unsupported host key type {key_type}")
            }
            HostKeyError::LegacyKeyType { key_type } => write!(
                f,
                "the host key type {key_type} is obsolete; allow legacy keys explicitly"
            ),
            HostKeyError::KeyMaterial { reason } => {
                write!(f, "invalid host key material: {reason}")
            }
            HostKeyError::EmptyHost => write!(f, "a host key pin needs a host name"),
            HostKeyError::PinMismatch {
                host,
                pinned,
                offered,
            } => write!(
                f,
                "the host key for {host} changed: pinned {pinned}, offered {offered}; refusing to trust it"
            ),
            HostKeyError::ReplaceNotConfirmed {
                host,
                pinned,
                offered,
            } => write!(
                f,
                "the host key for {host} changed from {pinned} to {offered}; an explicit replacement confirmation is required"
            ),
        }
    }
}

impl std::error::Error for HostKeyError {}

/// The base64 alphabet used by OpenSSH.
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode bytes as unpadded standard base64.
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let mut accumulator = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            accumulator |= u32::from(*byte) << (16 - 8 * index);
        }
        let characters = match chunk.len() {
            1 => 2,
            2 => 3,
            _ => 4,
        };
        for position in 0..characters {
            let value = (accumulator >> (18 - 6 * position)) & 0x3f;
            text.push(BASE64_ALPHABET[value as usize] as char);
        }
    }
    text
}

fn base64_value(character: u8) -> Option<u8> {
    match character {
        b'A'..=b'Z' => Some(character - b'A'),
        b'a'..=b'z' => Some(character - b'a' + 26),
        b'0'..=b'9' => Some(character - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decode standard base64, with optional trailing `=` padding.
fn base64_decode(text: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = text.as_bytes();
    let padding = bytes.iter().rev().take_while(|byte| **byte == b'=').count();
    if padding > 2 {
        return Err("it has more than two padding characters");
    }
    if padding > 0 {
        if bytes.len() % 4 != 0 {
            return Err("it is not padded to a multiple of four characters");
        }
        if bytes[..bytes.len() - padding].contains(&b'=') {
            return Err("it has padding before the end");
        }
    }
    let data = &bytes[..bytes.len() - padding];
    let mut decoded = Vec::with_capacity(data.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for character in data {
        let value =
            base64_value(*character).ok_or("it has a character outside the base64 alphabet")?;
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push((accumulator >> bits) as u8);
        }
    }
    if bits >= 6 {
        return Err("it has an invalid length");
    }
    if bits > 0 && (accumulator & ((1 << bits) - 1)) != 0 {
        return Err("it has non-zero trailing bits");
    }
    Ok(decoded)
}
