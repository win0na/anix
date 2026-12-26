use std::fmt;

use serde::Serialize;

/// The error returned to the caller when a call fails.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub status: u16,
}

impl Error {
    pub fn new(code: &'static str, status: u16, message: impl fmt::Display) -> Self {
        Self {
            code,
            message: message.to_string(),
            status,
        }
    }

    pub fn bad_request(message: impl fmt::Display) -> Self {
        Self::new("bad_request", 400, message)
    }

    pub fn not_found(message: impl fmt::Display) -> Self {
        Self::new("not_found", 404, message)
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new("method_not_found", 404, format!("no method {method:?}"))
    }

    pub fn internal(message: impl fmt::Display) -> Self {
        Self::new("internal", 500, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for Error {}
