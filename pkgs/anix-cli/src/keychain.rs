use std::env;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// The account `apw` writes for the combined bootstrap item. A unique account
/// is the only attribute `apw` lets us choose; the label is always
/// `"<site> (anix)"` and the path is empty, so name-based `security` queries
/// cannot select it.
pub const BOOTSTRAP_ACCOUNT: &str = "anix-sops-bootstrap";

/// The age key and encrypted secrets file a Mac needs before its first switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bootstrap {
    pub age_key: String,
    pub bundle: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Payload {
    pub(crate) version: u8,
    pub(crate) age_key: String,
    pub(crate) bundle: String,
}

/// Read the bootstrap item from the macOS iCloud Keychain.
///
/// `ANIX_SOPS_BOOTSTRAP` carries the same JSON for tests and as an explicit
/// unattended fallback. On other platforms the function is a no-op: the item
/// is written on Linux through `apw` and read on the Mac.
pub fn bootstrap() -> Result<Option<Bootstrap>> {
    if let Some(text) = env::var_os("ANIX_SOPS_BOOTSTRAP") {
        return parse_payload(&text.to_string_lossy()).map(Some);
    }

    #[cfg(target_os = "macos")]
    {
        let Some(text) = read_item()? else {
            return Ok(None);
        };
        return parse_payload(&text).map(Some);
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

/// `apw` writes an internet-password item. `cloud_sync(MatchSyncAny)` is what
/// makes `SecItemCopyMatching` see the iCloud-keychain copy; the legacy
/// `security` CLI only searches the login keychain and cannot select it.
#[cfg(target_os = "macos")]
fn read_item() -> Result<Option<String>> {
    use security_framework::item::{CloudSync, ItemClass, ItemSearchOptions, SearchResult};

    let results = ItemSearchOptions::new()
        .class(ItemClass::internet_password())
        .account(BOOTSTRAP_ACCOUNT)
        .cloud_sync(CloudSync::MatchSyncAny)
        .load_data(true)
        .search();
    let results = match results {
        Ok(results) => results,
        // errSecItemNotFound is the normal "not stored yet" state.
        Err(error) if error.code() == -25300 => return Ok(None),
        Err(error) => {
            return Err(error)
                .context("could not read anix-sops-bootstrap from the keychain")
        }
    };

    for result in results {
        if let SearchResult::Data(bytes) = result {
            let text = String::from_utf8(bytes)
                .context("the keychain bootstrap item is not valid UTF-8")?;
            let text = text.trim_end_matches(&['\n', '\r'][..]).to_string();
            if !text.is_empty() {
                return Ok(Some(text));
            }
        }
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
