use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// The account `apw` writes for the combined bootstrap item. A unique account
/// is the only attribute `apw` lets us choose; the label is always
/// `"<site> (anix)"` and the path is empty, so name-based `security` queries
/// cannot select it.
pub const BOOTSTRAP_ACCOUNT: &str = "anix-sops-bootstrap";

/// A 0600 file with the same one-line JSON, for a Mac where the item cannot be
/// read from Apple Passwords.
pub const BOOTSTRAP_FILE_ENV: &str = "ANIX_SOPS_BOOTSTRAP_FILE";

/// Where `apw export --out` can put the payload for the default file branch.
/// This is app-owned bootstrap state, so it stays in the app checkout at
/// `~/.config/anix`; the config checkout is `~/.config/anix-config`.
fn default_bootstrap_file() -> Option<PathBuf> {
    let home = env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/anix/sops-bootstrap.json"))
}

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

/// Read the bootstrap payload from apw, a 0600 file, or the macOS keychain.
///
/// `ANIX_SOPS_BOOTSTRAP` carries the same JSON for tests and as an explicit
/// unattended fallback. `ANIX_SOPS_BOOTSTRAP_FILE`, or
/// `~/.config/anix/sops-bootstrap.json` in the app checkout, carries a file produced by
/// `apw export --out` on a host that can read Apple Passwords. On macOS the
/// installed `apw` is asked first; the keychain is the next fallback. An
/// unsigned Nix build cannot join the item's `com.apple.cfnetwork` access
/// group, so that read normally returns nothing. The default file is last so
/// a stale export cannot shadow a live item.
pub fn bootstrap() -> Result<Option<Bootstrap>> {
    if let Some(text) = env::var_os("ANIX_SOPS_BOOTSTRAP") {
        return parse_payload(&text.to_string_lossy()).map(Some);
    }

    if let Some(raw) = env::var_os(BOOTSTRAP_FILE_ENV) {
        return read_file(Path::new(&raw)).map(Some);
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(text) = read_from_apw() {
            return parse_payload(&text).map(Some);
        }
        if let Some(text) = read_item()? {
            return parse_payload(&text).map(Some);
        }
    }

    // A default file is a one-time export from another host. Try the live
    // sources first so a stale file cannot shadow a current item.
    if let Some(path) = default_bootstrap_file() {
        if path.is_file() {
            return read_file(&path).map(Some);
        }
    }
    Ok(None)
}

/// Ask an installed `apw` for the same item. This is the native CloudKit path
/// and needs no keychain entitlement; a missing session or key simply falls
/// through to the keychain and then the default file.
#[cfg(target_os = "macos")]
fn read_from_apw() -> Option<String> {
    let bin = crate::apw::find()?;
    let program = bin.to_string_lossy();
    let output = crate::proc::run(
        &program,
        &[
            "export",
            BOOTSTRAP_ACCOUNT,
            "--username",
            BOOTSTRAP_ACCOUNT,
        ],
        crate::proc::Mode::Capture,
    )
    .ok()?;
    if output.success() {
        let text = output.stdout.trim_end_matches(['\n', '\r']);
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    None
}

/// Read a payload file. The mode check rejects a file another local user can
/// read, because the payload holds the age key and the encrypted bundle.
fn read_file(path: &Path) -> Result<Bootstrap> {
    use std::os::unix::fs::PermissionsExt;

    let meta = fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "{} is accessible to other users; run chmod 600 {}",
            path.display(),
            path.display()
        );
    }
    let text =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse_payload(&text)
}

fn parse_payload(text: &str) -> Result<Bootstrap> {
    let payload: Payload =
        serde_json::from_str(text).context("the bootstrap payload is not valid JSON")?;
    if payload.version != 1 {
        bail!("unsupported bootstrap payload version {}", payload.version);
    }
    let age_key = payload.age_key.trim().to_string();
    if !age_key.starts_with("AGE-SECRET-KEY-") {
        bail!("the bootstrap payload has no age key");
    }
    if payload.bundle.trim().is_empty() {
        bail!("the bootstrap payload has no secrets bundle");
    }
    Ok(Bootstrap {
        age_key,
        bundle: Some(payload.bundle),
    })
}

/// A missing item and a denied access group both mean "not readable here".
#[cfg(target_os = "macos")]
fn missing_item(code: i32) -> bool {
    code == -25300 || code == -34018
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
        // errSecItemNotFound or errSecMissingEntitlement is the normal state
        // for an unsigned build that cannot join com.apple.cfnetwork.
        Err(error) if missing_item(error.code()) => return Ok(None),
        Err(error) => {
            return Err(error)
                .context("could not read anix-sops-bootstrap from the keychain")
        }
    };

    for result in results {
        let SearchResult::Data(bytes) = result else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            // A stray non-UTF-8 record must not hide a later valid one.
            continue;
        };
        let text = text.trim_end_matches(['\n', '\r']);
        if !text.is_empty() {
            return Ok(Some(text.to_string()));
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
    fn reads_a_private_payload_file() {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!(
            "anix-keychain-{}-private.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"sops: {}"}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let parsed = read_file(&path).unwrap();
        assert_eq!(parsed.age_key, "AGE-SECRET-KEY-1TEST");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_a_payload_file_others_can_read() {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!(
            "anix-keychain-{}-shared.json",
            std::process::id()
        ));
        std::fs::write(&path, r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"x"}"#)
            .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = read_file(&path).unwrap_err().to_string();
        assert!(error.contains("chmod 600"), "{error}");
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn missing_and_denied_keychain_codes_are_absent() {
        assert!(missing_item(-25300));
        assert!(missing_item(-34018));
        assert!(!missing_item(-25293));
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
