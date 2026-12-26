//! One-time join tokens.
//!
//! A join token authorizes one host to join: the installer presents the
//! secret, and the redeemer checks it against the stored token. The token
//! keeps only the SHA-256 hash of the secret, so a stolen token store does not
//! yield usable secrets.
//!
//! A token is bound to one host name, one purpose, and the enrollment public
//! keys the joining host should install. It is valid once and expires.
//! Redemption checks expiry, then single use, then host, then purpose, and
//! finally the secret. A failed attempt does not consume the token.

use std::fmt;

use crate::broker::capability::{Entropy, OsEntropy};

use super::{hex_encode, sha256};

/// The length of a join secret in bytes (256 bits).
pub const JOIN_SECRET_BYTES: usize = 32;

/// What a join token authorizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoinPurpose {
    /// The first installation of a host.
    Install,
    /// Re-enrollment of a host that already exists.
    Reenroll,
}

impl JoinPurpose {
    /// The stable name for logs and bundles.
    pub fn as_str(self) -> &'static str {
        match self {
            JoinPurpose::Install => "install",
            JoinPurpose::Reenroll => "reenroll",
        }
    }
}

impl fmt::Display for JoinPurpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A one-time join secret: 256 random bits as 64 lowercase hex characters.
///
/// It is handed to the installer once. [`JoinToken`] stores only its hash.
/// `Debug` and `Display` redact it.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinSecret(String);

impl JoinSecret {
    /// Parse a presented secret: exactly 64 hex characters.
    ///
    /// Hex digits are normalized to lowercase.
    pub fn parse(text: &str) -> Result<Self, TokenError> {
        if text.len() != JOIN_SECRET_BYTES * 2 {
            return Err(TokenError::SecretFormat {
                reason: "expected 64 hex characters",
            });
        }
        if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(TokenError::SecretFormat {
                reason: "expected only hex characters",
            });
        }
        Ok(JoinSecret(text.to_ascii_lowercase()))
    }

    /// The secret text to transmit to the installer.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for JoinSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JoinSecret(<redacted>)")
    }
}

impl fmt::Display for JoinSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted join secret>")
    }
}

/// A stored join token: hash, binding, expiry, and use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinToken {
    secret_hash: [u8; 32],
    host: String,
    purpose: JoinPurpose,
    expires_at: u64,
    used: bool,
    public_keys: Vec<String>,
}

impl JoinToken {
    /// Generate a token from the host entropy source.
    pub fn generate(
        host: &str,
        purpose: JoinPurpose,
        expires_at: u64,
        public_keys: Vec<String>,
    ) -> Result<(JoinToken, JoinSecret), TokenError> {
        Self::generate_with(&mut OsEntropy, host, purpose, expires_at, public_keys)
    }

    /// Generate a token from `entropy`.
    ///
    /// Tests pass a fixed source; the host uses [`OsEntropy`].
    pub fn generate_with(
        entropy: &mut dyn Entropy,
        host: &str,
        purpose: JoinPurpose,
        expires_at: u64,
        public_keys: Vec<String>,
    ) -> Result<(JoinToken, JoinSecret), TokenError> {
        if host.is_empty() {
            return Err(TokenError::EmptyHost);
        }
        let mut bytes = [0u8; JOIN_SECRET_BYTES];
        entropy
            .fill(&mut bytes)
            .map_err(|error| TokenError::Entropy(error.to_string()))?;
        let secret = JoinSecret(hex_encode(&bytes));
        let token = JoinToken {
            secret_hash: sha256(secret.0.as_bytes()),
            host: host.to_string(),
            purpose,
            expires_at,
            used: false,
            public_keys,
        };
        Ok((token, secret))
    }

    /// The host this token is bound to.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The purpose this token is bound to.
    pub fn purpose(&self) -> JoinPurpose {
        self.purpose
    }

    /// The expiry, in seconds since the Unix epoch.
    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }

    /// Whether the token was redeemed.
    pub fn is_used(&self) -> bool {
        self.used
    }

    /// The enrollment public keys bound to the token.
    pub fn public_keys(&self) -> &[String] {
        &self.public_keys
    }

    /// The SHA-256 hash of the secret as 64 lowercase hex characters.
    pub fn token_hash(&self) -> String {
        hex_encode(&self.secret_hash)
    }

    /// Whether the token has expired at `now`.
    ///
    /// A token is valid while `now < expires_at`; it is expired at
    /// `now == expires_at`.
    pub fn is_expired(&self, now: u64) -> bool {
        now >= self.expires_at
    }

    /// Redeem the token for `host` and `purpose` at `now`.
    ///
    /// A successful redemption marks the token used. Every failure leaves it
    /// unused, so a wrong host or secret does not burn it.
    pub fn redeem(
        &mut self,
        secret: &JoinSecret,
        host: &str,
        purpose: JoinPurpose,
        now: u64,
    ) -> RedeemOutcome {
        if self.is_expired(now) {
            return RedeemOutcome::Expired;
        }
        if self.used {
            return RedeemOutcome::AlreadyUsed;
        }
        if host != self.host {
            return RedeemOutcome::WrongHost;
        }
        if purpose != self.purpose {
            return RedeemOutcome::WrongPurpose;
        }
        if sha256(secret.0.as_bytes()) != self.secret_hash {
            return RedeemOutcome::Rejected;
        }
        self.used = true;
        RedeemOutcome::Redeemed(Redeemed {
            host: self.host.clone(),
            purpose: self.purpose,
            public_keys: self.public_keys.clone(),
        })
    }
}

/// A successful redemption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redeemed {
    /// The host that was joined.
    pub host: String,
    /// The purpose that was authorized.
    pub purpose: JoinPurpose,
    /// The enrollment public keys the host should install.
    pub public_keys: Vec<String>,
}

/// The result of redeeming a join token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedeemOutcome {
    /// The secret matched and the token is now used.
    Redeemed(Redeemed),
    /// The token expired before this attempt.
    Expired,
    /// The token was already redeemed.
    AlreadyUsed,
    /// The token is bound to another host.
    WrongHost,
    /// The token is bound to another purpose.
    WrongPurpose,
    /// The secret does not match the stored hash.
    Rejected,
}

impl RedeemOutcome {
    /// Whether the token was redeemed.
    pub fn is_redeemed(&self) -> bool {
        matches!(self, RedeemOutcome::Redeemed(_))
    }

    /// The redemption, if any.
    pub fn redeemed(self) -> Option<Redeemed> {
        match self {
            RedeemOutcome::Redeemed(redeemed) => Some(redeemed),
            _ => None,
        }
    }
}

/// One join token error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// The entropy source failed.
    Entropy(String),
    /// The secret is not 64 hex characters.
    SecretFormat { reason: &'static str },
    /// The token needs a host name.
    EmptyHost,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenError::Entropy(error) => write!(f, "cannot draw a join secret: {error}"),
            TokenError::SecretFormat { reason } => write!(f, "invalid join secret: {reason}"),
            TokenError::EmptyHost => write!(f, "the join token needs a host name"),
        }
    }
}

impl std::error::Error for TokenError {}
