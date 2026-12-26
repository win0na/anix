//! Operation-bound, single-use capabilities.
//!
//! A capability is a bearer token with 256 random bits issued by the broker.
//! The store keeps only SHA-256 digests of tokens: the raw token exists in the
//! guest and in the [`IssuedCapability`] returned once by
//! [`CapabilityStore::issue`].
//!
//! A capability is bound to one [`Operation`], an optional scope, an issue
//! time, and an expiry. Requests are refused when the token is unknown,
//! expired, bound to another operation, or bound to another scope. Scope
//! matching is exact, including absence: a capability issued without a scope
//! only matches a request without one.
//!
//! Expiry is checked first, then the operation, then the scope. A token is
//! valid while `now < expires_at`; it is expired at `now == expires_at`.
//! Failed uses do not consume a token; only a fully matching
//! [`CapabilityStore::consume`] removes it.

use std::collections::HashMap;
use std::fmt;
use std::io;

use sha2::{Digest, Sha256};

/// The length of a capability token in bytes (256 bits).
pub const TOKEN_BYTES: usize = 32;
/// The shortest accepted capability lifetime.
pub const MIN_TTL_SECS: u64 = 1;
/// The longest accepted capability lifetime, 15 minutes.
pub const MAX_TTL_SECS: u64 = 15 * 60;
/// The suggested lifetime for an interactively approved capability.
pub const DEFAULT_TTL_SECS: u64 = 2 * 60;
/// The longest accepted scope, in bytes.
pub const MAX_SCOPE_BYTES: usize = 256;

/// The operations a capability can authorize.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    /// Decrypt an age ciphertext with the device X25519 key.
    Decrypt,
    /// Sign data as an SSH agent (`ssh_sign`).
    SshSign,
    /// Sign a Git commit.
    GitSign,
    /// Sign a deploy challenge.
    DeployAuth,
}

impl Operation {
    /// Every operation, in wire order.
    pub const ALL: [Operation; 4] = [
        Operation::Decrypt,
        Operation::SshSign,
        Operation::GitSign,
        Operation::DeployAuth,
    ];

    /// The stable name used in audit records and approval prompts.
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Decrypt => "decrypt",
            Operation::SshSign => "ssh_sign",
            Operation::GitSign => "git_sign",
            Operation::DeployAuth => "deploy_auth",
        }
    }

    /// Every operation releases plaintext or a usable signature, so every
    /// operation requires native approval.
    pub fn is_sensitive(self) -> bool {
        true
    }

    pub(crate) fn wire_code(self) -> u8 {
        match self {
            Operation::Decrypt => 1,
            Operation::SshSign => 2,
            Operation::GitSign => 3,
            Operation::DeployAuth => 4,
        }
    }

    pub(crate) fn from_wire(code: u8) -> Option<Self> {
        match code {
            1 => Some(Operation::Decrypt),
            2 => Some(Operation::SshSign),
            3 => Some(Operation::GitSign),
            4 => Some(Operation::DeployAuth),
            _ => None,
        }
    }
}

/// A capability token. Its `Debug` and `Display` forms are redacted; only
/// [`TokenId::as_bytes`] reveals it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TokenId([u8; TOKEN_BYTES]);

impl TokenId {
    /// Draw a token from `entropy`.
    pub fn generate(entropy: &mut dyn Entropy) -> io::Result<Self> {
        let mut bytes = [0u8; TOKEN_BYTES];
        entropy.fill(&mut bytes)?;
        Ok(TokenId(bytes))
    }

    pub(crate) fn from_bytes(bytes: [u8; TOKEN_BYTES]) -> Self {
        TokenId(bytes)
    }

    /// The raw token bytes. This is the bearer secret: hand it only to the
    /// guest that should use it, and never persist it in the guest filesystem.
    pub fn as_bytes(&self) -> &[u8; TOKEN_BYTES] {
        &self.0
    }

    /// A hashed, truncated reference for approval prompts and audit records.
    pub fn reference(&self) -> TokenRef {
        TokenRef::of(self)
    }

    fn digest(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.0);
        let digest = hasher.finalize();
        let mut out = [0u8; 32];
        for (slot, byte) in out.iter_mut().zip(digest.iter()) {
            *slot = *byte;
        }
        out
    }
}

impl fmt::Debug for TokenId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TokenId({})", self.reference())
    }
}

impl fmt::Display for TokenId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.reference())
    }
}

/// A hashed, truncated token reference: the first four bytes of SHA-256 of the
/// token, shown as `cap-` plus eight hex digits.
///
/// It is safe for approval prompts and audit records: it neither reveals the
/// token nor lets a reader derive it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenRef([u8; 4]);

impl TokenRef {
    pub(crate) fn of(token: &TokenId) -> Self {
        let digest = token.digest();
        TokenRef([digest[0], digest[1], digest[2], digest[3]])
    }
}

impl fmt::Debug for TokenRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for TokenRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cap-{}", crate::broker::hex_encode(&self.0))
    }
}

/// The metadata of a stored capability. It never holds the raw token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    token: TokenRef,
    operation: Operation,
    scope: Option<String>,
    issued_at: u64,
    expires_at: u64,
}

impl Capability {
    /// The hashed reference of the token.
    pub fn token_ref(&self) -> TokenRef {
        self.token
    }

    /// The operation this capability is bound to.
    pub fn operation(&self) -> Operation {
        self.operation
    }

    /// The scope this capability is bound to, if any.
    pub fn scope(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    /// The issue time, in seconds since the Unix epoch.
    pub fn issued_at(&self) -> u64 {
        self.issued_at
    }

    /// The expiry time, in seconds since the Unix epoch.
    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }

    /// Whether `now` is at or past the expiry.
    pub fn is_expired(&self, now: u64) -> bool {
        now >= self.expires_at
    }
}

/// A freshly issued capability: the raw token and its metadata.
#[derive(Debug)]
pub struct IssuedCapability {
    token: TokenId,
    capability: Capability,
}

impl IssuedCapability {
    /// The raw bearer token. It is shown once; the store keeps only a digest.
    pub fn token(&self) -> &TokenId {
        &self.token
    }

    /// The stored metadata.
    pub fn capability(&self) -> &Capability {
        &self.capability
    }

    /// The expiry time, in seconds since the Unix epoch.
    pub fn expires_at(&self) -> u64 {
        self.capability.expires_at
    }
}

/// One capability failure.
#[derive(Debug)]
pub enum CapabilityError {
    /// No capability is stored for the token.
    UnknownToken,
    /// The capability expired.
    ExpiredToken {
        /// The expiry time.
        expires_at: u64,
        /// The time of the request.
        now: u64,
    },
    /// The capability is bound to another operation.
    OperationMismatch {
        /// The operation the capability was issued for.
        issued: Operation,
        /// The operation the request asked for.
        requested: Operation,
    },
    /// The capability is bound to another scope.
    ScopeMismatch,
    /// The lifetime is outside `MIN_TTL_SECS..=MAX_TTL_SECS`.
    InvalidTtl {
        /// The rejected lifetime.
        ttl_secs: u64,
    },
    /// The scope is empty, too long, or contains control characters.
    InvalidScope,
    /// The token collided with one already stored. This is unreachable in
    /// practice with 256-bit tokens.
    DuplicateToken,
    /// The entropy source failed while drawing a token.
    Entropy(io::Error),
}

impl fmt::Display for CapabilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CapabilityError::UnknownToken => write!(f, "the capability is unknown or already used"),
            CapabilityError::ExpiredToken { expires_at, now } => write!(
                f,
                "the capability expired at {expires_at}, the request is at {now}"
            ),
            CapabilityError::OperationMismatch { issued, requested } => write!(
                f,
                "the capability is for {}, not {}",
                issued.as_str(),
                requested.as_str()
            ),
            CapabilityError::ScopeMismatch => {
                write!(f, "the capability is bound to another scope")
            }
            CapabilityError::InvalidTtl { ttl_secs } => write!(
                f,
                "the lifetime {ttl_secs}s is outside {MIN_TTL_SECS}..={MAX_TTL_SECS}"
            ),
            CapabilityError::InvalidScope => {
                write!(f, "the scope is empty, too long, or has control characters")
            }
            CapabilityError::DuplicateToken => write!(f, "the capability already exists"),
            CapabilityError::Entropy(error) => write!(f, "cannot draw a capability token: {error}"),
        }
    }
}

impl std::error::Error for CapabilityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CapabilityError::Entropy(error) => Some(error),
            _ => None,
        }
    }
}

/// A store of live capabilities, keyed by token digest.
#[derive(Debug, Default)]
pub struct CapabilityStore {
    entries: HashMap<[u8; 32], Capability>,
}

impl CapabilityStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Store `token` for `operation`, `scope`, and `ttl_secs` from `now`.
    pub fn issue(
        &mut self,
        token: TokenId,
        operation: Operation,
        scope: Option<String>,
        now: u64,
        ttl_secs: u64,
    ) -> Result<IssuedCapability, CapabilityError> {
        if !(MIN_TTL_SECS..=MAX_TTL_SECS).contains(&ttl_secs) {
            return Err(CapabilityError::InvalidTtl { ttl_secs });
        }
        if let Some(scope) = &scope {
            check_scope(scope).map_err(|_| CapabilityError::InvalidScope)?;
        }
        let digest = token.digest();
        if self.entries.contains_key(&digest) {
            return Err(CapabilityError::DuplicateToken);
        }
        let capability = Capability {
            token: token.reference(),
            operation,
            scope,
            issued_at: now,
            expires_at: now.saturating_add(ttl_secs),
        };
        self.entries.insert(digest, capability.clone());
        Ok(IssuedCapability { token, capability })
    }

    /// Whether `token` may be used for `operation` and `scope` at `now`,
    /// without consuming it.
    pub fn peek(
        &self,
        token: &TokenId,
        operation: Operation,
        scope: Option<&str>,
        now: u64,
    ) -> Result<Capability, CapabilityError> {
        let capability = self
            .entries
            .get(&token.digest())
            .ok_or(CapabilityError::UnknownToken)?;
        check_capability(capability, operation, scope, now)?;
        Ok(capability.clone())
    }

    /// Use `token` once for `operation` and `scope` at `now`.
    ///
    /// On success the capability is removed. On failure it stays in the store
    /// (expired entries are dropped by [`CapabilityStore::prune_expired`]).
    pub fn consume(
        &mut self,
        token: &TokenId,
        operation: Operation,
        scope: Option<&str>,
        now: u64,
    ) -> Result<Capability, CapabilityError> {
        let digest = token.digest();
        {
            let capability = self
                .entries
                .get(&digest)
                .ok_or(CapabilityError::UnknownToken)?;
            check_capability(capability, operation, scope, now)?;
        }
        self.entries
            .remove(&digest)
            .ok_or(CapabilityError::UnknownToken)
    }

    /// Drop every expired capability and return how many were removed.
    pub fn prune_expired(&mut self, now: u64) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|_, capability| !capability.is_expired(now));
        before - self.entries.len()
    }

    /// The number of stored capabilities.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the store is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn check_capability(
    capability: &Capability,
    operation: Operation,
    scope: Option<&str>,
    now: u64,
) -> Result<(), CapabilityError> {
    if capability.is_expired(now) {
        return Err(CapabilityError::ExpiredToken {
            expires_at: capability.expires_at,
            now,
        });
    }
    if capability.operation != operation {
        return Err(CapabilityError::OperationMismatch {
            issued: capability.operation,
            requested: operation,
        });
    }
    if capability.scope.as_deref() != scope {
        return Err(CapabilityError::ScopeMismatch);
    }
    Ok(())
}

/// Check a scope: one to [`MAX_SCOPE_BYTES`] bytes without control characters.
pub(crate) fn check_scope(scope: &str) -> Result<(), &'static str> {
    if scope.is_empty() {
        return Err("it is empty");
    }
    if scope.len() > MAX_SCOPE_BYTES {
        return Err("it is too long");
    }
    if scope.chars().any(char::is_control) {
        return Err("it has control characters");
    }
    Ok(())
}

/// A source of time, in seconds since the Unix epoch.
pub trait Clock {
    /// The current time.
    fn now_unix(&self) -> u64;
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0)
    }
}

/// A source of random bytes.
///
/// Implementations must fill the whole buffer or return an error.
pub trait Entropy {
    /// Fill `buffer` with random bytes.
    fn fill(&mut self, buffer: &mut [u8]) -> io::Result<()>;
}

/// The host entropy source, `/dev/urandom`.
///
/// On iOS the app supplies its own `Entropy` backed by the platform RNG; this
/// default exists for the native core and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsEntropy;

impl Entropy for OsEntropy {
    fn fill(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        use std::io::Read;
        let mut source = std::fs::File::open("/dev/urandom")?;
        source.read_exact(buffer)
    }
}
