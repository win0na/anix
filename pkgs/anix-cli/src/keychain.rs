use std::env;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[allow(dead_code)] // read only on macOS; the writer lives in `apw`
pub const BOOTSTRAP_ITEM: &str = "anix-sops-bootstrap";
#[allow(dead_code)]
pub const AGE_ITEM: &str = "anix-sops-age-key";
#[allow(dead_code)]
pub const BUNDLE_ITEM: &str = "anix-sops-bundle";

/// The age key and encrypted secrets file a Mac needs before its first switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bootstrap {
    pub age_key: String,
    /// `None` when only the legacy age-key item exists.
    pub bundle: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Payload {
    version: u8,
    age_key: String,
    bundle: String,
}

/// Read the bootstrap item from the macOS login/iCloud keychain.
///
/// `ANIX_SOPS_BOOTSTRAP` carries the same JSON for tests and unattended runs.
/// On other platforms the function is a no-op: the item is written on Linux
/// through `apw` and read on the Mac through the native keychain.
pub fn bootstrap() -> Result<Option<Bootstrap>> {
    if let Some(text) = env::var_os("ANIX_SOPS_BOOTSTRAP") {
        return parse_payload(&text.to_string_lossy()).map(Some);
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(text) = read_item(BOOTSTRAP_ITEM)? {
            return parse_payload(&text).map(Some);
        }
        // Older installs only stored the age key. Let the caller restore that
        // much and ask for the bundle separately.
        let Some(age_key) = read_item(AGE_ITEM)? else {
            return Ok(None);
        };
        let bundle = read_item(BUNDLE_ITEM)?
            .filter(|value| !value.trim().is_empty());
        return Ok(Some(Bootstrap {
            age_key: age_key.trim().to_string(),
            bundle,
        }));
    }

    #[cfg(not(target_os = "macos"))]
    {
        Ok(None)
    }
}

fn parse_payload(text: &str) -> Result<Bootstrap> {
    let payload: Payload =
        serde_json::from_str(text).context("the keychain bootstrap item is not valid JSON")?;
    if payload.version != 1 {
        bail!("unsupported keychain bootstrap version {}", payload.version);
    }
    let age_key = payload.age_key.trim().to_string();
    if !age_key.starts_with("AGE-SECRET-KEY-") {
        bail!("the keychain bootstrap item has no age key");
    }
    if payload.bundle.trim().is_empty() {
        bail!("the keychain bootstrap item has no secrets bundle");
    }
    Ok(Bootstrap {
        age_key,
        bundle: Some(payload.bundle),
    })
}

/// `security` searches the login keychain, which is where iCloud Keychain
/// items also live. The label is the item title `apw` writes; the path and
/// generic-service attempts cover older items.
#[cfg(target_os = "macos")]
fn read_item(name: &str) -> Result<Option<String>> {
    use std::path::PathBuf;
    use std::process::Command;

    let program = env::var_os("ANIX_SECURITY_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/security"));
    let attempts: [Vec<String>; 3] = [
        vec![
            "find-internet-password".into(),
            "-s".into(),
            "anix.invalid".into(),
            "-a".into(),
            "anix".into(),
            "-l".into(),
            name.into(),
            "-w".into(),
        ],
        vec![
            "find-internet-password".into(),
            "-s".into(),
            "anix.invalid".into(),
            "-a".into(),
            "anix".into(),
            "-p".into(),
            format!("/{name}"),
            "-w".into(),
        ],
        vec![
            "find-generic-password".into(),
            "-s".into(),
            name.into(),
            "-w".into(),
        ],
    ];

    let mut last_error = None;
    for args in attempts {
        let output = Command::new(&program)
            .args(&args)
            .output()
            .with_context(|| format!("could not run {}", program.display()))?;
        if output.status.success() {
            let text = String::from_utf8(output.stdout)
                .context("the keychain item is not valid UTF-8")?;
            let text = text.trim_end_matches(&['\n', '\r'][..]).to_string();
            if !text.is_empty() {
                return Ok(Some(text));
            }
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if output.status.code() == Some(44) || stderr.contains("could not be found") {
            continue;
        }
        last_error = Some(if stderr.is_empty() {
            format!("security exited {}", output.status)
        } else {
            stderr
        });
        break;
    }

    if let Some(error) = last_error {
        bail!("could not read {name} from the keychain: {error}");
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_complete_payload() {
        let parsed = parse_payload(
            r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"sops:\n  x: y\n"}"#,
        )
        .unwrap();
        assert_eq!(parsed.age_key, "AGE-SECRET-KEY-1TEST");
        assert_eq!(parsed.bundle.as_deref(), Some("sops:\n  x: y\n"));
    }

    #[test]
    fn rejects_a_missing_bundle() {
        let error = parse_payload(r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":""}"#)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no secrets bundle"), "{error}");
    }

    #[test]
    fn rejects_a_bad_age_key() {
        let error = parse_payload(r#"{"version":1,"age_key":"not-a-key","bundle":"sops: {}"}"#)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no age key"), "{error}");
    }

    #[test]
    fn rejects_an_unknown_version() {
        let error = parse_payload(
            r#"{"version":2,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"sops: {}"}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("unsupported"), "{error}");
    }
}
