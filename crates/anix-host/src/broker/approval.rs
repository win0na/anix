//! The native approval gate.
//!
//! Every broker operation is sensitive, so the broker asks [`Approval`]
//! before consuming a capability. The native iOS implementation shows the
//! action, scope, and key and requires biometric confirmation or a
//! short-lived approved session. [`RecordingApproval`] is the test double:
//! it approves, denies, and records every request.

use crate::broker::backend::KeyId;
use crate::broker::capability::{Operation, TokenRef};

/// What the native gate is asked to approve.
///
/// It carries the operation, the requested scope, the key identifier, and a
/// hashed token reference. It never carries the raw token, key material, or
/// plaintext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// The operation about to run.
    pub operation: Operation,
    /// The scope the capability is bound to.
    pub scope: Option<String>,
    /// The key the operation uses.
    pub key: KeyId,
    /// The hashed, truncated capability reference.
    pub capability: TokenRef,
}

/// The gate's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// The operation may run and the capability may be consumed.
    Approved,
    /// The operation is refused and the capability is left intact.
    Denied,
}

/// The authorization gate for sensitive operations.
pub trait Approval {
    /// Decide one request. Implementations must not block forever.
    fn approve(&mut self, request: &ApprovalRequest) -> ApprovalDecision;
}

/// A test approval that approves or denies and records every request.
#[derive(Debug)]
pub struct RecordingApproval {
    decision: ApprovalDecision,
    calls: Vec<ApprovalRequest>,
}

impl RecordingApproval {
    /// A gate that approves.
    pub fn approving() -> Self {
        RecordingApproval {
            decision: ApprovalDecision::Approved,
            calls: Vec::new(),
        }
    }

    /// A gate that denies.
    pub fn denying() -> Self {
        RecordingApproval {
            decision: ApprovalDecision::Denied,
            calls: Vec::new(),
        }
    }

    /// Change the answer for later calls.
    pub fn set_decision(&mut self, decision: ApprovalDecision) {
        self.decision = decision;
    }

    /// The requests seen so far, in order.
    pub fn calls(&self) -> &[ApprovalRequest] {
        &self.calls
    }

    /// How many requests were seen.
    pub fn call_count(&self) -> usize {
        self.calls.len()
    }
}

impl Approval for RecordingApproval {
    fn approve(&mut self, request: &ApprovalRequest) -> ApprovalDecision {
        self.calls.push(request.clone());
        self.decision
    }
}
