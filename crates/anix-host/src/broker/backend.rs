//! The key backend: where private keys live and operations happen.
//!
//! A [`KeyBackend`] performs decryption and signing with keys it owns. It
//! deliberately has no method that returns private key material: the broker
//! can only receive a [`SecretBytes`] plaintext or a [`Signature`].
//!
//! [`MemoryKeyBackend`] is a deterministic test double. The real iOS backend
//! is implemented in `anix-ios` on top of Keychain and the Secure Enclave
//! (P-256), and is not part of this crate.

use std::collections::BTreeMap;
use std::fmt;

use sha2::{Digest, Sha256};

/// The longest key identifier, in bytes.
pub const MAX_KEY_ID_BYTES: usize = 128;

/// The name of one key inside a backend.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyId(String);

impl KeyId {
    /// Validate and wrap a key identifier.
    ///
    /// Identifiers are 1 to [`MAX_KEY_ID_BYTES`] bytes of ASCII letters,
    /// digits, `-`, `_`, `.`, `:`, or `@`.
    pub fn new(value: impl Into<String>) -> Result<Self, KeyIdError> {
        let value = value.into();
        if value.is_empty() {
            return Err(KeyIdError::Empty);
        }
        if value.len() > MAX_KEY_ID_BYTES {
            return Err(KeyIdError::TooLong);
        }
        if !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'@')
        }) {
            return Err(KeyIdError::InvalidCharacter);
        }
        Ok(KeyId(value))
    }

    /// The identifier as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A key identifier failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyIdError {
    /// The identifier is empty.
    Empty,
    /// The identifier is longer than [`MAX_KEY_ID_BYTES`].
    TooLong,
    /// The identifier has a character outside the allowed set.
    InvalidCharacter,
}

impl fmt::Display for KeyIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyIdError::Empty => write!(f, "the key identifier is empty"),
            KeyIdError::TooLong => {
                write!(
                    f,
                    "the key identifier is longer than {MAX_KEY_ID_BYTES} bytes"
                )
            }
            KeyIdError::InvalidCharacter => write!(
                f,
                "the key identifier has a character outside [A-Za-z0-9-_.:@]"
            ),
        }
    }
}

impl std::error::Error for KeyIdError {}

/// The kind of key behind a [`KeyId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyKind {
    /// An age X25519 key.
    AgeX25519,
    /// A P-256 ECDSA SSH key.
    SshP256,
}

impl KeyKind {
    /// A stable name for logs and prompts.
    pub fn as_str(self) -> &'static str {
        match self {
            KeyKind::AgeX25519 => "age-x25519",
            KeyKind::SshP256 => "ssh-p256",
        }
    }
}

/// The public half of a key. It holds no private material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    /// The key it belongs to.
    pub key_id: KeyId,
    /// The key algorithm.
    pub kind: KeyKind,
    /// The encoded public key: an `age1...` recipient or an
    /// `ecdsa-sha2-nistp256 AAAA...` authorized-key line.
    pub encoded: String,
}

/// Decrypted plaintext. Its `Debug` form is redacted and its bytes are
/// zeroized on drop.
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// Wrap plaintext.
    pub fn new(bytes: Vec<u8>) -> Self {
        SecretBytes(bytes)
    }

    /// Borrow the plaintext.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// The plaintext length.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the plaintext is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Release the plaintext without zeroizing it. The caller becomes
    /// responsible for it.
    pub fn into_inner(self) -> Vec<u8> {
        let mut this = std::mem::ManuallyDrop::new(self);
        std::mem::take(&mut this.0)
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretBytes(<redacted, {} bytes>)", self.0.len())
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

/// A signature produced by a backend.
#[derive(Clone, PartialEq, Eq)]
pub struct Signature(Vec<u8>);

impl Signature {
    /// Wrap signature bytes.
    pub fn new(bytes: Vec<u8>) -> Self {
        Signature(bytes)
    }

    /// Borrow the signature.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The signature length.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the signature is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Release the signature bytes.
    pub fn into_inner(self) -> Vec<u8> {
        self.0
    }
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Signature(<{} bytes>)", self.0.len())
    }
}

/// Key operations the broker can perform without releasing private keys.
pub trait KeyBackend {
    /// The public half of `key`.
    fn public_key(&self, key: &KeyId) -> Result<PublicKey, BackendError>;

    /// Decrypt an age ciphertext with the X25519 key `key`.
    fn decrypt_age(&mut self, key: &KeyId, ciphertext: &[u8]) -> Result<SecretBytes, BackendError>;

    /// Sign `data` with the SSH key `key`.
    ///
    /// The broker uses this for SSH agent requests, Git commit signing, and
    /// deploy challenges; the backend decides the signature format.
    fn ssh_sign(&mut self, key: &KeyId, data: &[u8]) -> Result<Signature, BackendError>;
}

/// A backend failure. Variants carry no key or plaintext material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendError {
    /// No key is stored under the identifier.
    UnknownKey,
    /// The key exists but is the wrong kind for the operation.
    WrongKeyKind {
        /// The kind the operation needs.
        expected: KeyKind,
        /// The kind the key has.
        found: KeyKind,
    },
    /// The ciphertext did not decrypt.
    DecryptFailed,
    /// The signing operation failed.
    SignFailed,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::UnknownKey => write!(f, "the key is unknown"),
            BackendError::WrongKeyKind { expected, found } => write!(
                f,
                "the key is {}, the operation needs {}",
                found.as_str(),
                expected.as_str()
            ),
            BackendError::DecryptFailed => write!(f, "the ciphertext did not decrypt"),
            BackendError::SignFailed => write!(f, "the signature failed"),
        }
    }
}

impl std::error::Error for BackendError {}

struct MemoryKey {
    kind: KeyKind,
    public: String,
    private: Vec<u8>,
    decrypts: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Drop for MemoryKey {
    fn drop(&mut self) {
        self.private.fill(0);
        for (_, plaintext) in &mut self.decrypts {
            plaintext.fill(0);
        }
    }
}

/// An in-memory [`KeyBackend`] for tests and demos.
///
/// It performs no cryptography: `decrypt_age` returns a scripted plaintext for
/// a scripted ciphertext, and `ssh_sign` returns a deterministic
/// `memory-signature:` tag derived from the stored key and the data. It exists
/// to exercise the broker's authorization, protocol, and audit paths.
pub struct MemoryKeyBackend {
    keys: BTreeMap<KeyId, MemoryKey>,
}

impl MemoryKeyBackend {
    /// An empty backend.
    pub fn new() -> Self {
        MemoryKeyBackend {
            keys: BTreeMap::new(),
        }
    }

    /// Add an age key. `recipient` is its public `age1...` form; `private` is
    /// kept inside the backend and never returned.
    pub fn insert_age_key(
        &mut self,
        key: KeyId,
        recipient: impl Into<String>,
        private: impl Into<Vec<u8>>,
    ) -> &mut Self {
        self.keys.insert(
            key,
            MemoryKey {
                kind: KeyKind::AgeX25519,
                public: recipient.into(),
                private: private.into(),
                decrypts: Vec::new(),
            },
        );
        self
    }

    /// Add an SSH key. `public` is its authorized-key line.
    pub fn insert_ssh_key(
        &mut self,
        key: KeyId,
        public: impl Into<String>,
        private: impl Into<Vec<u8>>,
    ) -> &mut Self {
        self.keys.insert(
            key,
            MemoryKey {
                kind: KeyKind::SshP256,
                public: public.into(),
                private: private.into(),
                decrypts: Vec::new(),
            },
        );
        self
    }

    /// Script a decryption: `ciphertext` decrypts to `plaintext` for `key`.
    ///
    /// Returns `false` when the key is unknown.
    pub fn expect_decrypt(
        &mut self,
        key: &KeyId,
        ciphertext: impl Into<Vec<u8>>,
        plaintext: impl Into<Vec<u8>>,
    ) -> bool {
        match self.keys.get_mut(key) {
            Some(entry) => {
                entry.decrypts.push((ciphertext.into(), plaintext.into()));
                true
            }
            None => false,
        }
    }

    /// The identifiers of the stored keys.
    pub fn key_ids(&self) -> impl Iterator<Item = &KeyId> {
        self.keys.keys()
    }
}

impl Default for MemoryKeyBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemoryKeyBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<(&KeyId, KeyKind)> =
            self.keys.iter().map(|(id, key)| (id, key.kind)).collect();
        f.debug_struct("MemoryKeyBackend")
            .field("keys", &keys)
            .finish()
    }
}

impl KeyBackend for MemoryKeyBackend {
    fn public_key(&self, key: &KeyId) -> Result<PublicKey, BackendError> {
        let entry = self.keys.get(key).ok_or(BackendError::UnknownKey)?;
        Ok(PublicKey {
            key_id: key.clone(),
            kind: entry.kind,
            encoded: entry.public.clone(),
        })
    }

    fn decrypt_age(&mut self, key: &KeyId, ciphertext: &[u8]) -> Result<SecretBytes, BackendError> {
        let entry = self.keys.get_mut(key).ok_or(BackendError::UnknownKey)?;
        if entry.kind != KeyKind::AgeX25519 {
            return Err(BackendError::WrongKeyKind {
                expected: KeyKind::AgeX25519,
                found: entry.kind,
            });
        }
        entry
            .decrypts
            .iter()
            .find(|(scripted, _)| scripted == ciphertext)
            .map(|(_, plaintext)| SecretBytes::new(plaintext.clone()))
            .ok_or(BackendError::DecryptFailed)
    }

    fn ssh_sign(&mut self, key: &KeyId, data: &[u8]) -> Result<Signature, BackendError> {
        let entry = self.keys.get_mut(key).ok_or(BackendError::UnknownKey)?;
        if entry.kind != KeyKind::SshP256 {
            return Err(BackendError::WrongKeyKind {
                expected: KeyKind::SshP256,
                found: entry.kind,
            });
        }
        let mut hasher = Sha256::new();
        hasher.update(&entry.private);
        hasher.update(data);
        let digest = hasher.finalize();
        let mut signature = b"memory-signature:".to_vec();
        signature.extend_from_slice(&digest);
        Ok(Signature::new(signature))
    }
}
