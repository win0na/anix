//! The JSON envelope and the fixed exit codes shared by `anix dev` and
//! `anix ios`.

use serde::Serialize;
use serde_json::Value;

use crate::ui::Ui;

/// The operation failed, such as a failed gate or CI run.
pub const FAILED: u8 = 1;
/// A usage, schema, inventory, or host-resolution error.
pub const USAGE: u8 = 2;
/// A platform, entitlement, or dependency is unavailable.
pub const UNAVAILABLE: u8 = 3;
/// An authentication, network, or SSH transport error.
pub const TRANSPORT: u8 = 4;

/// A command failure that carries its exit code, message, and optional data.
#[derive(Debug)]
pub struct Failure {
    pub code: u8,
    pub message: String,
    pub data: Value,
}

impl Failure {
    pub fn new(code: u8, message: impl Into<String>) -> Self {
        Failure {
            code,
            message: message.into(),
            data: Value::Null,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(FAILED, message)
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(USAGE, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(UNAVAILABLE, message)
    }

    #[allow(dead_code)] // the SSH transport arrives with the device transport
    pub fn transport(message: impl Into<String>) -> Self {
        Self::new(TRANSPORT, message)
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

/// One document per command: `ok`, `command`, `data`, `error`. `error` is
/// `null` on success and `data` is `null` unless the failure carries some.
#[derive(Serialize)]
struct Envelope<'a> {
    ok: bool,
    command: &'a str,
    data: Value,
    error: Option<ErrorBody<'a>>,
}

fn code_name(code: u8) -> &'static str {
    match code {
        FAILED => "failed",
        USAGE => "usage",
        UNAVAILABLE => "unavailable",
        TRANSPORT => "transport",
        _ => "failed",
    }
}

/// The envelope as a value, for printing and for tests.
pub fn document(command: &str, result: &Result<Value, Failure>) -> Value {
    let envelope = match result {
        Ok(data) => Envelope {
            ok: true,
            command,
            data: data.clone(),
            error: None,
        },
        Err(failure) => Envelope {
            ok: false,
            command,
            data: failure.data.clone(),
            error: Some(ErrorBody {
                code: code_name(failure.code),
                message: &failure.message,
            }),
        },
    };
    serde_json::to_value(envelope)
        .unwrap_or_else(|_| serde_json::json!({"ok": false, "command": command}))
}

/// Print the envelope and return the exit code.
pub fn print(command: &str, result: &Result<Value, Failure>) -> u8 {
    println!("{}", document(command, result));
    match result {
        Ok(_) => 0,
        Err(failure) => failure.code,
    }
}

/// Close a command: one envelope under `--json`, or the failure text in the
/// human lane. The command itself prints its human result.
pub fn finish(ui: &Ui, command: &str, result: Result<Value, Failure>) -> u8 {
    if ui.json {
        return print(command, &result);
    }
    match result {
        Ok(_) => 0,
        Err(failure) => {
            ui.fail(&failure.message);
            failure.code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_success_is_one_envelope_with_a_null_error() {
        let result = Ok(json!({"fast": false}));
        assert_eq!(
            document("dev check", &result),
            json!({
                "ok": true,
                "command": "dev check",
                "data": {"fast": false},
                "error": null,
            })
        );
        assert_eq!(print_code(&result), 0);
    }

    #[test]
    fn a_failure_keeps_its_code_message_and_data() {
        let result = Err(Failure::unavailable("requires the anix iOS app")
            .with_data(json!({"host": "aphone"})));
        assert_eq!(
            document("ios pair", &result),
            json!({
                "ok": false,
                "command": "ios pair",
                "data": {"host": "aphone"},
                "error": {
                    "code": "unavailable",
                    "message": "requires the anix iOS app",
                },
            })
        );
        assert_eq!(print_code(&result), UNAVAILABLE);
    }

    #[test]
    fn every_exit_code_has_a_name() {
        assert_eq!(code_name(FAILED), "failed");
        assert_eq!(code_name(USAGE), "usage");
        assert_eq!(code_name(UNAVAILABLE), "unavailable");
        assert_eq!(code_name(TRANSPORT), "transport");
        for code in [FAILED, USAGE, UNAVAILABLE, TRANSPORT] {
            let result: Result<Value, Failure> = Err(Failure::new(code, "x"));
            assert_eq!(print_code(&result), code);
        }
    }

    fn print_code(result: &Result<Value, Failure>) -> u8 {
        match result {
            Ok(_) => 0,
            Err(failure) => failure.code,
        }
    }
}
