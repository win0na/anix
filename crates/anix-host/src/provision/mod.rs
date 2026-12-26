//! Provisioning trust models for installing and joining a host.
//!
//! Provisioning is the destructive step: it can erase a disk and enroll a
//! host. These types keep the trust decisions explicit and testable, with no
//! network access and no SSH calls:
//!
//! - [`hostkey`]: SSH host keys are pinned by SHA-256 fingerprint. An
//!   unpinned host is [`HostKeyVerdict::FirstUse`]; after pinning, a different
//!   key is a hard error. Replacing a pin needs explicit confirmation.
//! - [`preflight`]: the facts gathered before an install, and the typed
//!   confirmation that must repeat the exact host name and disk path.
//! - [`token`]: a one-time join token. Only the SHA-256 hash of the secret is
//!   stored; it expires, is single use, and is bound to a host, a purpose, and
//!   the enrollment public keys.
//! - [`bundle`]: the static signed installer reference kept apart from the
//!   per-host parameters, which never carry private key material.

pub mod bundle;
pub mod hostkey;
pub mod preflight;
pub mod token;

pub use bundle::{BundleError, HostParameters, InstallerBundle, InstallerRef};
pub use hostkey::{
    verify_host_key, Fingerprint, HostKeyError, HostKeyPin, HostKeyStore, HostKeyType,
    HostKeyVerdict, ReplacePin,
};
pub use preflight::{
    plan_install, Confirmation, DiskInfo, InstallPlan, PartitionInfo, Preflight, PreflightError,
};
pub use token::{
    JoinPurpose, JoinSecret, JoinToken, RedeemOutcome, Redeemed, TokenError, JOIN_SECRET_BYTES,
};

/// Encode bytes as lowercase hexadecimal.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Decode exactly 64 hex characters into 32 bytes.
pub(crate) fn parse_sha256_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut hash = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks_exact(2).enumerate() {
        let pair = std::str::from_utf8(pair).ok()?;
        hash[index] = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(hash)
}

/// The SHA-256 digest of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&digest);
    hash
}

#[cfg(test)]
mod tests;
