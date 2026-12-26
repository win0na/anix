//! Secret and SSH broker core for the iOS guest.
//!
//! Private keys owned by the app (the age X25519 key and the P-256 SSH key)
//! never enter the guest filesystem or guest memory. The guest talks to this
//! broker over a Unix socket and asks for operations instead: age decryption,
//! SSH agent signing, Git commit signing, and deploy authorization. The broker
//! performs each operation inside a [`KeyBackend`] and returns only its result
//! (plaintext for decryption, a signature for signing), never private key
//! bytes.
//!
//! # Capabilities
//!
//! Every request carries a [`TokenId`]: 256 random bits from the host entropy
//! source, bound to one [`Operation`], an optional scope, and a short expiry.
//! A token is valid once: [`CapabilityStore::consume`] removes it. The store
//! keeps only SHA-256 digests of tokens, so a memory disclosure of the store
//! does not yield usable bearer tokens.
//!
//! # Approval
//!
//! [`Approval`] is the native authorization gate. The broker validates a
//! capability first, so an unknown, expired, or mismatched token never
//! prompts the user, then asks for approval, then consumes the token:
//!
//! - A denied request does **not** consume the capability. A denial must not
//!   let the guest burn a token that was issued for a later legitimate
//!   action, and the user may retry.
//! - An approved request consumes the capability before the backend runs. A
//!   backend failure therefore still burns the token; there is no retry
//!   oracle.
//!
//! # Protocol
//!
//! [`Request`] and [`Response`] are length-prefixed, versioned frames with a
//! fixed maximum size ([`protocol::MAX_FRAME_BYTES`]). Malformed, oversized,
//! truncated, and unknown-version frames become [`ProtocolError`] values, not
//! panics.
//!
//! # Activation values
//!
//! [`ActivationValues`] writes decrypted values into a caller-provided
//! tmpfs-style directory as mode `0600` files and removes them on drop. The
//! guest runs under a single guest root, so any process running as guest root
//! during activation can read those values; they are not protected from guest
//! root. Untrusted builds run in a separate guest runtime without broker
//! access and without the activation mount.
//!
//! # Audit
//!
//! Every handled request produces an [`AuditRecord`] with the operation, a
//! hashed and truncated token reference, the outcome, and a timestamp. The
//! serializer never sees plaintext, signatures, or raw tokens.

use std::fmt;

pub mod activation;
pub mod approval;
pub mod audit;
pub mod backend;
pub mod capability;
pub mod protocol;

pub use activation::{ActivationEntry, ActivationError, ActivationValues};
pub use approval::{Approval, ApprovalDecision, ApprovalRequest, RecordingApproval};
pub use audit::{AuditLog, AuditOutcome, AuditRecord};
pub use backend::{
    BackendError, KeyBackend, KeyId, KeyIdError, KeyKind, MemoryKeyBackend, PublicKey, SecretBytes,
    Signature,
};
pub use capability::{
    Capability, CapabilityError, CapabilityStore, Clock, Entropy, IssuedCapability, Operation,
    OsEntropy, SystemClock, TokenId, TokenRef, DEFAULT_TTL_SECS, MAX_TTL_SECS,
};
pub use protocol::{BrokerError, ProtocolError, Request, Response};

/// Hex encoding for token references and tests.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// The broker: capabilities, approval, a key backend, and an audit log.
///
/// `B` owns the private keys. `A` is the native approval gate. The clock and
/// entropy source are injected so tests are deterministic; [`Broker::new`]
/// uses the host defaults.
pub struct Broker<B: KeyBackend, A: Approval> {
    backend: B,
    approval: A,
    clock: Box<dyn Clock>,
    entropy: Box<dyn Entropy>,
    capabilities: CapabilityStore,
    audit: AuditLog,
}

impl<B: KeyBackend, A: Approval> Broker<B, A> {
    /// A broker on the host clock and host entropy.
    pub fn new(backend: B, approval: A) -> Self {
        Self::with_sources(
            backend,
            approval,
            Box::new(SystemClock),
            Box::new(OsEntropy),
        )
    }

    /// A broker with explicit clock and entropy sources.
    pub fn with_sources(
        backend: B,
        approval: A,
        clock: Box<dyn Clock>,
        entropy: Box<dyn Entropy>,
    ) -> Self {
        Broker {
            backend,
            approval,
            clock,
            entropy,
            capabilities: CapabilityStore::new(),
            audit: AuditLog::new(),
        }
    }

    /// Issue a single-use capability for `operation` and `ttl_secs`.
    ///
    /// The token comes from the broker's entropy source. `ttl_secs` must be
    /// between 1 and [`MAX_TTL_SECS`]; [`DEFAULT_TTL_SECS`] is the suggested
    /// value for interactive approval.
    pub fn issue_capability(
        &mut self,
        operation: Operation,
        scope: Option<String>,
        ttl_secs: u64,
    ) -> Result<IssuedCapability, CapabilityError> {
        let now = self.clock.now_unix();
        let mut bytes = [0u8; capability::TOKEN_BYTES];
        self.entropy
            .fill(&mut bytes)
            .map_err(CapabilityError::Entropy)?;
        let token = TokenId::from_bytes(bytes);
        self.capabilities
            .issue(token, operation, scope, now, ttl_secs)
    }

    /// Handle one request from the guest socket.
    ///
    /// The capability is validated, approved, consumed, and dispatched to the
    /// backend, in that order. Every outcome is audited.
    pub fn handle(&mut self, request: Request) -> Response {
        let now = self.clock.now_unix();
        let capability = match self.capabilities.peek(
            &request.token,
            request.operation,
            request.scope.as_deref(),
            now,
        ) {
            Ok(capability) => capability,
            Err(error) => {
                let wire = BrokerError::from(error);
                self.record(&request.token, request.operation, wire, now);
                return Response::Error(wire);
            }
        };

        let approval = ApprovalRequest {
            operation: request.operation,
            scope: request.scope.clone(),
            key: request.key.clone(),
            capability: capability.token_ref(),
        };
        if self.approval.approve(&approval) == ApprovalDecision::Denied {
            self.record(&request.token, request.operation, BrokerError::Denied, now);
            return Response::Error(BrokerError::Denied);
        }

        if let Err(error) = self.capabilities.consume(
            &request.token,
            request.operation,
            request.scope.as_deref(),
            now,
        ) {
            let wire = BrokerError::from(error);
            self.record(&request.token, request.operation, wire, now);
            return Response::Error(wire);
        }

        let result = match request.operation {
            Operation::Decrypt => self
                .backend
                .decrypt_age(&request.key, &request.payload)
                .map(SecretBytes::into_inner),
            Operation::SshSign | Operation::GitSign | Operation::DeployAuth => self
                .backend
                .ssh_sign(&request.key, &request.payload)
                .map(Signature::into_inner),
        };

        match result {
            Ok(result) => {
                self.audit.push(AuditRecord::success(
                    request.operation,
                    TokenRef::of(&request.token),
                    now,
                ));
                Response::Ok(result)
            }
            Err(error) => {
                let wire = BrokerError::from(error);
                self.record(&request.token, request.operation, wire, now);
                Response::Error(wire)
            }
        }
    }

    /// The public half of a key. Public keys are not secret, so this bypasses
    /// capabilities and approval; it is for the native layer, not the socket.
    pub fn public_key(&self, key: &KeyId) -> Result<PublicKey, BackendError> {
        self.backend.public_key(key)
    }

    /// The audit records so far.
    pub fn audit(&self) -> &[AuditRecord] {
        self.audit.records()
    }

    /// Take the audit records, leaving the log empty.
    pub fn drain_audit(&mut self) -> Vec<AuditRecord> {
        self.audit.drain()
    }

    /// The key backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// The key backend, mutably.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// The approval gate.
    pub fn approval(&self) -> &A {
        &self.approval
    }

    /// The approval gate, mutably.
    pub fn approval_mut(&mut self) -> &mut A {
        &mut self.approval
    }

    /// The number of unexpired-or-not-yet-pruned capabilities.
    pub fn pending_capabilities(&self) -> usize {
        self.capabilities.len()
    }

    fn record(&mut self, token: &TokenId, operation: Operation, error: BrokerError, now: u64) {
        self.audit.push(AuditRecord::failure(
            operation,
            TokenRef::of(token),
            error,
            now,
        ));
    }
}

impl<B: KeyBackend + fmt::Debug, A: Approval + fmt::Debug> fmt::Debug for Broker<B, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Broker")
            .field("backend", &self.backend)
            .field("approval", &self.approval)
            .field("capabilities", &self.capabilities.len())
            .field("audit", &self.audit.records().len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
