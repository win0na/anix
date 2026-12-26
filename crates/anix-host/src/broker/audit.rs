//! Structured audit records.
//!
//! One [`AuditRecord`] is appended for every handled broker request:
//! operation, hashed token reference, outcome, and timestamp. The record
//! cannot carry plaintext, signatures, or raw tokens: its fields are an
//! [`Operation`], a [`TokenRef`] (a truncated hash), an [`AuditOutcome`] with a
//! typed error, and a `u64`.
//!
//! [`AuditLog::to_json_lines`] is the serializer. Tests assert that the JSON of
//! a real broker run contains none of the plaintext, signature, or raw token
//! bytes.

use serde::{Serialize, Serializer};

use crate::broker::capability::{Operation, TokenRef};
use crate::broker::protocol::BrokerError;

/// The outcome of one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum AuditOutcome {
    /// The operation completed.
    Success,
    /// The operation failed with a typed error.
    Failure {
        /// The error. Its variants carry no secret material.
        error: BrokerError,
    },
}

/// One audit entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditRecord {
    /// The requested operation.
    pub operation: Operation,
    /// The hashed, truncated token reference.
    pub token: TokenRef,
    /// Whether the request succeeded.
    pub outcome: AuditOutcome,
    /// Seconds since the Unix epoch.
    pub timestamp: u64,
}

impl AuditRecord {
    /// A successful entry.
    pub fn success(operation: Operation, token: TokenRef, timestamp: u64) -> Self {
        AuditRecord {
            operation,
            token,
            outcome: AuditOutcome::Success,
            timestamp,
        }
    }

    /// A failed entry.
    pub fn failure(
        operation: Operation,
        token: TokenRef,
        error: BrokerError,
        timestamp: u64,
    ) -> Self {
        AuditRecord {
            operation,
            token,
            outcome: AuditOutcome::Failure { error },
            timestamp,
        }
    }

    /// Serialize one record as a JSON object.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// An in-memory audit log. The embedder drains it into the native log.
#[derive(Debug, Default)]
pub struct AuditLog {
    records: Vec<AuditRecord>,
}

impl AuditLog {
    /// An empty log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one record.
    pub fn push(&mut self, record: AuditRecord) {
        self.records.push(record);
    }

    /// The records so far.
    pub fn records(&self) -> &[AuditRecord] {
        &self.records
    }

    /// Take the records, leaving the log empty.
    pub fn drain(&mut self) -> Vec<AuditRecord> {
        std::mem::take(&mut self.records)
    }

    /// Whether the log is empty.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Serialize every record as one JSON object per line.
    pub fn to_json_lines(&self) -> Result<String, serde_json::Error> {
        let mut lines = Vec::with_capacity(self.records.len());
        for record in &self.records {
            lines.push(record.to_json()?);
        }
        Ok(lines.join("\n"))
    }
}

impl Serialize for Operation {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl Serialize for TokenRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl Serialize for BrokerError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}
