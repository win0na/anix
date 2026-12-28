use std::env;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::nix::Nix;
use crate::proc::Output;
use crate::ui::Ui;

pub const SECRETS_REL: &str = "local/secrets/secrets.yaml";
pub const SOPS_REL: &str = "local/.sops.yaml";
pub const BUILDER_PUB_REL: &str = "local/mac-builder.pub";

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

pub fn personal_key() -> Result<PathBuf> {
    Ok(home()?.join(".config/sops/age/keys.txt"))
}

pub fn builder_key() -> Result<PathBuf> {
    Ok(home()?.join(".ssh/mac-builder"))
}

pub fn secrets_file(root: &Path) -> PathBuf {
    root.join(SECRETS_REL)
}

pub fn sops_config(root: &Path) -> PathBuf {
    root.join(SOPS_REL)
}

pub fn host_key_pub() -> PathBuf {
    // The e2e fixture has no /etc/ssh host key. The override is test-only:
    // production always uses the fixed path, so an ordinary environment
    // cannot silently add a foreign sops recipient.
    if env::var_os("ANIX_E2E_SOURCE").is_some() {
        if let Some(path) = env::var_os("ANIX_HOST_KEY_PUB") {
            return PathBuf::from(path);
        }
    }
    PathBuf::from("/etc/ssh/ssh_host_ed25519_key.pub")
}

/// sops-nix declares these keys on both hosts.
const REQUIRED_KEYS: [&str; 3] = ["mac-builder-key", "cachix-token", "mac-login-password"];

/// The reusable Tailscale auth key. Linux requires it when host Tailscale or
/// Rex is enabled; macOS reads it only when present and otherwise uses GUI
/// login.
pub const TAILSCALE_AUTHKEY: &str = "tailscale-authkey";

/// The optional HCLI API key. `anix rea setup` reads it when `HCLI_API_KEY`
/// is not set, and the host wrapper exports it for `hcli`.
pub const HCLI_API_KEY_NAME: &str = "hcli-api-key";

/// The optional Apify API token. The OpenCode launcher exports it as
/// `APIFY_TOKEN` when it is set.
pub const APIFY_API_KEY_NAME: &str = "apify-api-key";

/// A key staged by `install.ps1 -AuthKeyFile`. The Windows wrapper converts the
/// path to its WSL form and passes it through `wsl.exe env`.
pub const TAILSCALE_KEY_FILE_ENV: &str = "ANIX_TAILSCALE_KEY_FILE";

/// Key and secret handling for one checkout.
pub struct Secrets<'a> {
    pub nix: &'a Nix<'a>,
}

impl<'a> Secrets<'a> {
    pub fn new(nix: &'a Nix<'a>) -> Self {
        Self { nix }
    }

    fn ui(&self) -> &Ui {
        self.nix.ui
    }

    pub fn file(&self) -> PathBuf {
        secrets_file(self.nix.root)
    }

    fn file_has_content(&self) -> bool {
        self.file().metadata().map(|m| m.len() > 0).unwrap_or(false)
    }

    pub fn config(&self) -> PathBuf {
        sops_config(self.nix.root)
    }

    fn sops_env(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![(
            "SOPS_AGE_KEY_FILE".to_string(),
            personal_key()?.display().to_string(),
        )])
    }

    /// sops finds `.sops.yaml` by walking up from the current directory; the
    /// recipients live beside the secrets under `local/`, so name it.
    fn with_config(&self, args: &[&str]) -> Vec<String> {
        let mut all = Vec::new();
        let config = self.config();
        if config.exists() {
            all.push("--config".to_string());
            all.push(config.display().to_string());
        }
        all.extend(args.iter().map(|arg| arg.to_string()));
        all
    }

    fn sops(&self, args: &[&str]) -> Result<Output> {
        let env = self.sops_env()?;
        let pairs = pairs(&env);
        let owned = self.with_config(args);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        self.nix
            .tool_bin_capture_env("sops", "sops", &refs, &pairs)
            .with_context(|| format!("sops {}", args.join(" ")))
    }

    fn sops_stdin(&self, args: &[&str], input: &[u8]) -> Result<Output> {
        let env = self.sops_env()?;
        let pairs = pairs(&env);
        let owned = self.with_config(args);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        self.nix
            .tool_bin_capture_stdin_env("sops", "sops", &refs, &pairs, input)
            .with_context(|| format!("sops {}", args.join(" ")))
    }

    pub fn age_pub(&self, key: &Path) -> Result<String> {
        let output =
            self.nix
                .tool_bin_capture("age", "age-keygen", &["-y", &key.display().to_string()])?;
        if !output.success() {
            bail!("age-keygen could not read {}", key.display());
        }
        Ok(output.stdout.trim().to_string())
    }

    pub fn ssh_to_age(&self, public_key: &str) -> Result<String> {
        let output = self.nix.tool_bin_capture_stdin(
            "ssh-to-age",
            "ssh-to-age",
            &[],
            public_key.as_bytes(),
        )?;
        if !output.success() {
            bail!("ssh-to-age rejected {}", public_key.trim());
        }
        Ok(output.stdout.trim().to_string())
    }

    pub fn host_recipient(&self) -> Result<Option<String>> {
        let pub_path = host_key_pub();
        let public = match fs::read_to_string(&pub_path) {
            Ok(text) if !text.trim().is_empty() => text,
            _ => {
                self.ui().warn(&format!(
                    "{} is missing; install could not derive the host sops age recipient from it",
                    pub_path.display()
                ));
                return Ok(None);
            }
        };
        self.ssh_to_age(&public).map(Some)
    }

    fn host_recipient_quiet(&self) -> Option<String> {
        let public = fs::read_to_string(host_key_pub()).ok()?;
        if public.trim().is_empty() {
            return None;
        }
        self.ssh_to_age(&public).ok()
    }

    pub fn personal_key_present(&self) -> bool {
        personal_key()
            .ok()
            .and_then(|path| path.metadata().ok().map(|meta| meta.len() > 0))
            .unwrap_or(false)
    }

    pub fn secrets_present(&self) -> bool {
        self.file_metadata_present()
    }

    fn file_metadata_present(&self) -> bool {
        self.file()
            .metadata()
            .map(|meta| meta.len() > 0)
            .unwrap_or(false)
    }

    /// Write the age key and encrypted bundle fetched from the macOS
    /// keychain. Never replace a file that already has content.
    pub fn restore_bootstrap(&self, age_key: &str, bundle: Option<&str>) -> Result<()> {
        let key = personal_key()?;
        if !(key.metadata().map(|meta| meta.len() > 0).unwrap_or(false)) {
            let value = age_key
                .lines()
                .find(|line| line.starts_with("AGE-SECRET-KEY-"))
                .context("the bootstrap payload has no age key")?;
            if let Some(parent) = key.parent() {
                fs::create_dir_all(parent)?;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
            write_text(&key, &format!("{value}\n"))?;
            self.ui().info(&format!("restored {}", key.display()));
        }

        if let Some(text) = bundle {
            let file = self.file();
            if !(file.metadata().map(|meta| meta.len() > 0).unwrap_or(false)) {
                write_text(&file, text)?;
                self.ui().info(&format!("restored {}", file.display()));
            }
        }
        Ok(())
    }

    /// Install the builder key from the decrypted bundle and record its public
    /// half. A Mac needs both for `anix rebuild anix` and for the Nix eval.
    pub fn restore_builder_key(&self) -> Result<()> {
        let Some(private) = self.get("mac-builder-key") else {
            self.ui().warn(
                "mac-builder-key is missing from the sops bundle; remote builds will not work",
            );
            return Ok(());
        };
        let private = private.trim_end().to_string();
        if private.is_empty() {
            self.ui().warn(
                "mac-builder-key is empty in the sops bundle; remote builds will not work",
            );
            return Ok(());
        }

        let key = builder_key()?;
        let current = fs::read_to_string(&key).unwrap_or_default();
        if current.trim_end() != private {
            if let Some(parent) = key.parent() {
                fs::create_dir_all(parent)?;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
            write_text(&key, &format!("{private}\n"))?;
            self.ui().info(&format!("restored {}", key.display()));
        }

        let output = self
            .ui()
            .capture("ssh-keygen", &["-y", "-f", &key.display().to_string()])?;
        if !output.success() {
            bail!(
                "could not derive the builder public key from {}",
                key.display()
            );
        }
        let public = output.stdout.trim().to_string();
        let record = self.nix.root.join(BUILDER_PUB_REL);
        let current_public = fs::read_to_string(&record).unwrap_or_default();
        if current_public.trim() != public {
            write_text(&record, &format!("{public}\n"))?;
        }
        Ok(())
    }

    pub fn ensure_personal_key(&self, mac_side: bool) -> Result<String> {
        let key = personal_key()?;
        let exists = key.metadata().map(|m| m.len() > 0).unwrap_or(false);

        if !exists {
            if mac_side {
                bail!(
                    "restore the personal age key to {} first: on anix run `anix apw bootstrap`, or on this Mac set ANIX_SOPS_BOOTSTRAP_FILE to a 0600 export",
                    key.display()
                );
            }
            if self.file_has_content() {
                bail!(
                    "secrets exist but {} is missing; restore the key from your password manager",
                    key.display()
                );
            }
            if !self.ui().ask(
                &format!("No age key at {}. Generate one now?", key.display()),
                true,
            )? {
                bail!("the personal age key is required");
            }

            if self.ui().dry_run {
                self.ui().would(&format!("generate {}", key.display()));
            } else {
                let parent = key.parent().context("no parent for the age key")?;
                fs::create_dir_all(parent)?;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
                // age-keygen writes the file itself, so give it a path beside
                // the destination: `$HOME` and `/tmp` may be different
                // filesystems and a cross-device rename fails with EXDEV after
                // the key already exists.
                let tmp_key = temp_beside(&key)?;
                let _ = fs::remove_file(&tmp_key);
                let ran = self.nix.tool_bin_run(
                    "age",
                    "age-keygen",
                    &["-o", &tmp_key.display().to_string()],
                )?;
                if !ran.ok() {
                    let _ = fs::remove_file(&tmp_key);
                    bail!(
                        "age-keygen failed; nothing was written to {}",
                        key.display()
                    );
                }
                fs::set_permissions(&tmp_key, fs::Permissions::from_mode(0o600))?;
                if let Err(error) = fs::rename(&tmp_key, &key) {
                    let _ = fs::remove_file(&tmp_key);
                    return Err(error).with_context(|| format!("could not write {}", key.display()));
                }
                self.ui().info(&format!("generated {}", key.display()));
            }
        }

        // Under --dry-run the key was never written, so there is no recipient to
        // read; a placeholder keeps the install plan printable.
        let public = if self.ui().dry_run && !exists {
            "PERSONAL_PUBLIC_KEY".to_string()
        } else {
            self.age_pub(&key)?
        };
        if self.ui().dry_run {
            self.ui()
                .detail(&format!("personal age recipient: {public}"));
        } else {
            self.ui().info(&format!("personal age recipient: {public}"));
        }
        Ok(public)
    }

    pub fn ensure_builder_key(&self) -> Result<String> {
        let key = builder_key()?;
        let pub_path = key.with_extension("pub");
        let exists = key.metadata().map(|m| m.len() > 0).unwrap_or(false);

        let public = if exists {
            if pub_path.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                fs::read_to_string(&pub_path)?.trim().to_string()
            } else if self.ui().dry_run {
                "BUILDER_PUBLIC_KEY".to_string()
            } else {
                let output = self
                    .ui()
                    .capture("ssh-keygen", &["-y", "-f", &key.display().to_string()])?;
                if !output.success() {
                    bail!("cannot read {}", pub_path.display());
                }
                fs::write(&pub_path, &output.stdout)?;
                output.stdout.trim().to_string()
            }
        } else {
            if !self.ui().ask(
                &format!("No Mac builder key at {}. Generate one now?", key.display()),
                true,
            )? {
                bail!("the Mac builder needs an ed25519 key");
            }
            if self.ui().dry_run {
                "BUILDER_PUBLIC_KEY".to_string()
            } else {
                let ssh = key.parent().context("no parent for the builder key")?;
                fs::create_dir_all(ssh)?;
                fs::set_permissions(ssh, fs::Permissions::from_mode(0o700))?;
                // Same as the age key: generate beside the destination so the
                // rename never crosses a filesystem, and no private key copy is
                // left in /tmp.
                let tmp_key = temp_beside(&key)?;
                let tmp_pub = PathBuf::from(format!("{}.pub", tmp_key.display()));
                let _ = fs::remove_file(&tmp_key);
                let _ = fs::remove_file(&tmp_pub);
                let ran = self.ui().run(
                    "ssh-keygen",
                    &[
                        "-q",
                        "-t",
                        "ed25519",
                        "-C",
                        "anix-builder",
                        "-f",
                        &tmp_key.display().to_string(),
                        "-N",
                        "",
                    ],
                )?;
                if !ran.ok() {
                    let _ = fs::remove_file(&tmp_key);
                    let _ = fs::remove_file(&tmp_pub);
                    bail!(
                        "ssh-keygen failed; nothing was written to {}",
                        key.display()
                    );
                }
                fs::set_permissions(&tmp_key, fs::Permissions::from_mode(0o600))?;
                if let Err(error) = fs::rename(&tmp_key, &key) {
                    let _ = fs::remove_file(&tmp_key);
                    let _ = fs::remove_file(&tmp_pub);
                    return Err(error).with_context(|| format!("could not write {}", key.display()));
                }
                fs::rename(&tmp_pub, &pub_path)?;
                fs::read_to_string(&pub_path)?.trim().to_string()
            }
        };

        if !public.is_empty() {
            let record = self.nix.root.join(BUILDER_PUB_REL);
            if !self.ui().dry_run {
                if let Some(parent) = record.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&record, format!("{public}\n"))?;
            }
            if self.ui().dry_run {
                self.ui().detail(&format!("builder public key: {public}"));
            } else {
                self.ui().info(&format!("builder public key: {public}"));
            }
        }
        Ok(public)
    }

    pub fn ensure_sops_personal(&self, public: &str) -> Result<()> {
        let path = self.config();
        // A zero-byte file is an interrupted copy or editor truncation, not a
        // usable sops config. Treat it like a missing file so a later `sops`
        // command cannot fail on a config with no recipient lines.
        let missing = match fs::read_to_string(&path) {
            Ok(text) => text.trim().is_empty(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()));
            }
        };
        if missing {
            let example = self.nix.root.join(".sops.yaml.example");
            if !example.exists() {
                self.ui().warn(
                    ".sops.yaml.example is missing; create local/.sops.yaml with your personal recipient",
                );
                return Ok(());
            }
            if self.ui().dry_run {
                self.ui()
                    .would("create local/.sops.yaml from .sops.yaml.example");
                return Ok(());
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            // The encrypted file records its current recipients. Copying the
            // example alone would drop the host and recovery recipients on
            // the next `sops updatekeys`, so rebuild the creation rule from
            // that list whenever it is available.
            let recipients = encrypted_age_recipients(&self.file());
            if recipients.is_empty() {
                fs::copy(&example, &path)?;
                self.ui()
                    .info("created local/.sops.yaml from .sops.yaml.example");
            } else {
                let mut created = format!(
                    "keys:\n  personal: &personal {public}\n\ncreation_rules:\n  - path_regex: ^(local/)?secrets/[^/]+\\.yaml$\n    age:\n      - *personal\n"
                );
                for recipient in recipients
                    .into_iter()
                    .filter(|recipient| recipient != public)
                {
                    created.push_str(&format!("      - {recipient}\n"));
                }
                write_text(&path, &created)?;
                self.ui().info(
                    "created local/.sops.yaml from the recipients in the encrypted secrets file",
                );
            }
        }

        let text = fs::read_to_string(&path)?;
        let wanted = format!("  personal: &personal {public}");
        if text.lines().any(|line| line.trim() == wanted.trim()) {
            return Ok(());
        }
        if !text
            .lines()
            .any(|line| line.starts_with("  personal: &personal "))
        {
            bail!("{} has no personal recipient line", path.display());
        }
        if self.ui().dry_run {
            self.ui()
                .would("update the personal recipient in local/.sops.yaml");
            return Ok(());
        }
        if !self
            .ui()
            .ask("Update the personal recipient in local/.sops.yaml?", true)?
        {
            bail!("the personal key must match local/.sops.yaml");
        }
        let updated: Vec<String> = text
            .lines()
            .map(|line| {
                if line.starts_with("  personal: &personal ") {
                    wanted.clone()
                } else {
                    line.to_string()
                }
            })
            .collect();
        write_text(&path, &format!("{}\n", updated.join("\n")))?;
        Ok(())
    }

    pub fn has(&self, key: &str) -> bool {
        if self.ui().dry_run {
            return false;
        }
        let extract = format!("[\"{key}\"]");
        self.sops(&[
            "decrypt",
            "--extract",
            &extract,
            &self.file().display().to_string(),
        ])
        .map(|output| output.success())
        .unwrap_or(false)
    }

    pub fn get(&self, key: &str) -> Option<String> {
        if self.ui().dry_run {
            return None;
        }
        let extract = format!("[\"{key}\"]");
        let output = self
            .sops(&[
                "decrypt",
                "--extract",
                &extract,
                &self.file().display().to_string(),
            ])
            .ok()?;
        if !output.success() {
            return None;
        }
        Some(output.stdout.trim_end_matches('\n').to_string())
    }

    pub fn set_value(&self, key: &str, value: &str) -> Result<()> {
        if self.ui().dry_run {
            self.ui().would(&format!("set {key}"));
            return Ok(());
        }
        let encoded = serde_json::to_vec(&value)?;
        let extract = format!("[\"{key}\"]");
        let output = self.sops_stdin(
            &[
                "set",
                "--value-stdin",
                &self.file().display().to_string(),
                &extract,
            ],
            &encoded,
        )?;
        if !output.success() {
            bail!("sops set {key} failed: {}", output.stderr.trim());
        }
        Ok(())
    }

    fn set_file(&self, key: &str, path: &Path) -> Result<()> {
        let value =
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        self.set_value(key, &value)
    }

    /// Under `--yes` nobody can answer, so a missing secret stays empty and
    /// the caller's empty-value warning applies. Never reads the terminal.
    fn ask_secret_or_empty(&self, label: &str) -> Result<String> {
        if self.ui().assume_yes {
            return Ok(String::new());
        }
        self.ui().ask_secret(label)
    }

    /// A key supplied through `install.ps1 -AuthKeyFile` or the environment.
    /// The value is read from a file, never from argv.
    fn key_from_env(&self) -> Result<Option<String>> {
        let Some(path) = env::var_os(TAILSCALE_KEY_FILE_ENV) else {
            return Ok(None);
        };
        let path = PathBuf::from(path);
        let text = read_key_file(&path)
            .with_context(|| format!("cannot read {TAILSCALE_KEY_FILE_ENV} file {}", path.display()))?;
        Ok(Some(valid_tailscale_key(&text)?.to_string()))
    }

    /// Create a new encrypted secrets file. Used by the interactive install and
    /// by `anix tailscale key` after a fresh unattended install left no file.
    fn write_new_secrets(
        &self,
        cachix: &str,
        macpass: &str,
        tailscale: Option<&str>,
    ) -> Result<()> {
        let file = self.file();
        let builder = builder_key()?;
        let builder_text = fs::read_to_string(&builder)
            .with_context(|| format!("cannot read {}", builder.display()))?;
        let mut yaml = format!(
            "mac-builder-key: |\n{}cachix-token: {}\nmac-login-password: {}\n",
            indent(&builder_text),
            yaml_quote(cachix),
            yaml_quote(macpass)
        );
        if let Some(key) = tailscale {
            yaml.push_str(&format!(
                "{TAILSCALE_AUTHKEY}: {}\n",
                yaml_quote(key)
            ));
        }

        let personal = personal_key()?;
        let public = self.age_pub(&personal)?;
        // A direct `anix tailscale key` can be the first command after a
        // no-key install; make the sops config exist before the host
        // recipient is added by the switch.
        self.ensure_sops_personal(&public)?;
        let parent = file.parent().context("no parent for the secrets file")?;
        fs::create_dir_all(parent)?;
        // The document goes to sops on stdin. No plaintext copy is written into
        // the checkout, so `nix shell --inputs-from path:<repo>` cannot copy it
        // into the world-readable store, and no temp file survives an error.
        let target = file.display().to_string();
        let output = self.sops_stdin(
            &[
                "encrypt",
                "--age",
                &public,
                "--input-type",
                "yaml",
                "--output-type",
                "yaml",
                "--filename-override",
                target.as_str(),
            ],
            yaml.as_bytes(),
        )?;
        if !output.success() {
            bail!(
                "sops encrypt failed; no secrets were written: {}",
                exit_reason(&output)
            );
        }
        let target = crate::host::write_target(&file)?;
        let enc = unique_sibling(&target, "enc")?;
        write_text(&enc, &output.stdout)?;
        fs::rename(&enc, &target)?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        self.ui()
            .info(&format!("wrote {}; it is gitignored", file.display()));
        self.ui().info(
            "back it up: grep AGE-SECRET-KEY ~/.config/sops/age/keys.txt | anix apw secret set anix-sops-age-key --value-stdin",
        );
        self.check_keys_requiring(self.tailscale_key_required()?)?;
        Ok(())
    }

    pub fn ensure_secrets(&self, mac_side: bool) -> Result<()> {
        let file = self.file();
        let exists = file.metadata().map(|m| m.len() > 0).unwrap_or(false);
        // A zero-byte file is an interrupted write. The flake enables sops on
        // pathExists, so leaving it would take the no-sops path here and then
        // fail at activation. Remove it before deciding.
        if !exists && file.exists() {
            if let Ok(target) = crate::host::write_target(&file) {
                let _ = fs::remove_file(&target);
            }
        }
        // The Linux side needs the key whenever host Tailscale or Rex is on.
        // The Mac side is read-only and falls back to GUI login, so it never
        // requires it.
        let require_tailscale_key = !mac_side && self.tailscale_key_required()?;

        if !exists {
            if mac_side {
                bail!(
                    "{} is missing; run `anix apw bootstrap` on anix, or copy the file first",
                    file.display()
                );
            }
            if self.ui().dry_run {
                self.ui().would("create the encrypted secrets file");
                return Ok(());
            }
            let env_key = self.key_from_env()?;
            if self.ui().assume_yes && require_tailscale_key && env_key.is_none() {
                // An unattended fresh install has no way to enter the key.
                // Continue without sops: the module leaves both nodes in
                // needs_login, and a later `anix tailscale key` can create the
                // file and add the key.
                self.ui().warn(
                    "tailscale-authkey is missing; the install continues without sops",
                );
                self.ui().hint(
                    "the host and Rex nodes start in needs_login; rerun `anix install` without --yes or run `anix tailscale key` to store the key",
                );
                return Ok(());
            }
            if !self
                .ui()
                .ask(&format!("Create {} now?", file.display()), true)?
            {
                self.ui()
                    .warn("secrets are missing; the switch will run without sops");
                return Ok(());
            }

            let cachix = self.ask_secret_or_empty("Cachix token (blank to skip):")?;
            let macpass = self.ask_secret_or_empty("Mac login password (blank to skip):")?;
            let tailscale = if require_tailscale_key {
                match env_key {
                    Some(key) => Some(key),
                    None => {
                        let key = self.ask_secret_or_empty(
                            "Reusable Tailscale auth key (required; blank stops the install):",
                        )?;
                        if key.trim().is_empty() {
                            bail!(
                                "tailscale-authkey is required while host Tailscale or Rex is enabled"
                            );
                        }
                        Some(valid_tailscale_key(&key)?.to_string())
                    }
                }
            } else {
                None
            };
            self.write_new_secrets(&cachix, &macpass, tailscale.as_deref())?;
            return Ok(());
        }

        if self.ui().dry_run {
            self.ui().would("verify the encrypted secrets file");
            return Ok(());
        }

        let decrypted = self.sops(&["decrypt", &file.display().to_string()])?;
        if !decrypted.success() {
            bail!(
                "cannot decrypt {} with the personal age key: {}",
                file.display(),
                exit_reason(&decrypted)
            );
        }

        let builder = builder_key()?;
        if self.nix.host != "amac" && self.has("mac-builder-key") {
            let stored = self.get("mac-builder-key").unwrap_or_default();
            let current = fs::read_to_string(&builder).unwrap_or_default();
            if stored.trim_end() != current.trim_end() {
                if self.ui().assume_yes
                    || self.ui().ask(
                        "mac-builder-key in secrets is stale. Update it to the current ~/.ssh/mac-builder?",
                        true,
                    )?
                {
                    self.set_file("mac-builder-key", &builder)?;
                    self.ui().info("updated mac-builder-key");
                } else {
                    self.ui()
                        .warn("mac-builder-key is stale; remote builds will fail until it is updated");
                }
            }
        }
        if !self.has("mac-builder-key") {
            if mac_side {
                bail!("mac-builder-key is missing; add it on anix first");
            }
            self.set_file("mac-builder-key", &builder)?;
        }
        if !self.has("cachix-token")
            || self
                .get("cachix-token")
                .unwrap_or_default()
                .trim()
                .is_empty()
        {
            let cachix = self.ask_secret_or_empty("Cachix token (blank to skip):")?;
            self.set_value("cachix-token", &cachix)?;
        }
        if !self.has("mac-login-password")
            || self
                .get("mac-login-password")
                .unwrap_or_default()
                .is_empty()
        {
            let macpass = self.ask_secret_or_empty("Mac login password (blank to skip):")?;
            self.set_value("mac-login-password", &macpass)?;
            if self.ui().assume_yes && macpass.is_empty() {
                self.ui().warn(
                    "mac-login-password is still empty; the Mac install prompts for it without --yes",
                );
            }
        }
        if require_tailscale_key {
            let current = self.get(TAILSCALE_AUTHKEY).unwrap_or_default();
            if is_empty_secret(&current) {
                let key = match self.key_from_env()? {
                    Some(key) => Some(key),
                    None => {
                        let raw = self.ask_secret_or_empty(
                            "Reusable Tailscale auth key (required; blank stops the install):",
                        )?;
                        if raw.trim().is_empty() {
                            None
                        } else {
                            Some(valid_tailscale_key(&raw)?.to_string())
                        }
                    }
                };
                if let Some(key) = key {
                    self.set_value(TAILSCALE_AUTHKEY, &key)?;
                } else {
                    self.ui().warn(
                        "tailscale-authkey is empty; the install stops until you run `anix tailscale key`",
                    );
                }
            }
        }
        self.check_keys_requiring(require_tailscale_key)?;
        Ok(())
    }

    /// Whether Linux needs the reusable Tailscale auth key for the flags in
    /// `local/host.toml`. macOS never needs it here: the app can log in
    /// through its GUI.
    fn tailscale_key_required(&self) -> Result<bool> {
        if self.nix.host == "amac" {
            return Ok(false);
        }
        let flags = crate::host::HostFlags::load(self.nix.root)?;
        Ok(flags.tailscale || flags.rex)
    }

    /// Ensure the reusable Tailscale key is present, prompting on Linux. This
    /// is the prompt `anix install` and `anix tailscale enable` share.
    pub fn ensure_tailscale_key(&self) -> Result<()> {
        if self.ui().dry_run {
            self.ui().would("check the Tailscale auth key");
            return Ok(());
        }
        if self.tailscale_key_present() {
            self.ui().info("tailscale-authkey: present");
            return Ok(());
        }
        let env_key = self.key_from_env()?;
        if env_key.is_none() && self.ui().assume_yes {
            bail!(
                "tailscale-authkey is missing; rerun `anix tailscale key` without --yes to enter it"
            );
        }
        let key = match env_key {
            Some(key) => key,
            None => {
                let raw = self.ui().ask_secret("Reusable Tailscale auth key: ")?;
                valid_tailscale_key(&raw)?.to_string()
            }
        };
        if self.file_has_content() {
            self.ensure_sops_for_existing()?;
            self.set_value(TAILSCALE_AUTHKEY, &key)?;
        } else {
            self.write_new_secrets("", "", Some(&key))?;
        }
        self.ui().info("tailscale-authkey: stored");
        Ok(())
    }

    /// Prompt for and replace the Tailscale key. Existing enrolled nodes keep
    /// working: only a new enrollment reads the value.
    pub fn set_tailscale_key(&self) -> Result<()> {
        if self.ui().dry_run {
            self.ui().would("prompt for a Tailscale auth key and store it");
            return Ok(());
        }
        if self.ui().assume_yes {
            bail!("storing a Tailscale key needs a prompt; rerun without --yes");
        }
        let env_key = self.key_from_env()?;
        let key = match env_key {
            Some(key) => key,
            None => {
                let raw = self.ui().ask_secret("Reusable Tailscale auth key: ")?;
                valid_tailscale_key(&raw)?.to_string()
            }
        };
        if self.file_has_content() {
            self.ensure_sops_for_existing()?;
            self.set_value(TAILSCALE_AUTHKEY, &key)?;
        } else {
            self.write_new_secrets("", "", Some(&key))?;
        }
        Ok(())
    }

    /// Read the optional HCLI API key for `anix rea setup`. Never prints it.
    /// The encrypted file is checked directly first so a missing key line
    /// costs no sops invocation.
    pub fn hcli_api_key(&self) -> Option<String> {
        if self.ui().dry_run || !self.file_has_content() {
            return None;
        }
        let file = self.file();
        let text = match fs::read_to_string(&file) {
            Ok(text) if !text.trim().is_empty() => text,
            _ => return None,
        };
        if !has_top_level_key_line(&text, HCLI_API_KEY_NAME) {
            return None;
        }
        let Some(value) = self.get(HCLI_API_KEY_NAME) else {
            self.ui().warn(&format!(
                "{HCLI_API_KEY_NAME} could not be decrypted; continuing with hcli's own login"
            ));
            return None;
        };
        if is_empty_secret(&value) {
            None
        } else {
            Some(value.trim().to_string())
        }
    }

    /// Prompt for and replace the HCLI API key. The encrypted secrets file
    /// must already exist: a fresh checkout belongs to `anix install`.
    pub fn set_hcli_api_key(&self) -> Result<()> {
        if self.ui().dry_run {
            self.ui()
                .would("prompt for an HCLI API key and store it as hcli-api-key");
            return Ok(());
        }
        if self.ui().assume_yes {
            bail!("storing an HCLI API key needs a prompt; rerun without --yes");
        }
        if !self.file_has_content() {
            bail!(
                "{} is missing or empty; run `anix install` before storing hcli-api-key",
                self.file().display()
            );
        }
        self.ensure_sops_for_existing()?;
        let raw = self.ui().ask_secret("HCLI API key:")?;
        let key = valid_hcli_api_key(&raw)?;
        self.set_value(HCLI_API_KEY_NAME, key)?;
        self.ui().info("hcli-api-key: stored");
        Ok(())
    }

    /// Prompt for and replace the Apify API token. The encrypted secrets file
    /// must already exist: a fresh checkout belongs to `anix install`.
    pub fn set_apify_api_key(&self) -> Result<()> {
        if self.ui().dry_run {
            self.ui()
                .would("prompt for an Apify API token and store it as apify-api-key");
            return Ok(());
        }
        if self.ui().assume_yes {
            bail!("storing an Apify API token needs a prompt; rerun without --yes");
        }
        if !self.file_has_content() {
            bail!(
                "{} is missing or empty; run `anix install` before storing apify-api-key",
                self.file().display()
            );
        }
        self.ensure_sops_for_existing()?;
        let raw = self.ui().ask_secret("Apify API token:")?;
        let token = valid_apify_api_token(&raw)?;
        self.set_value(APIFY_API_KEY_NAME, token)?;
        self.ui().info("apify-api-key: stored");
        Ok(())
    }

    /// A restored secrets file may have lost local/.sops.yaml. Recreating it
    /// from the personal key keeps `tailscale key` from storing a value and
    /// then failing at the switch with a bare ENOENT.
    fn ensure_sops_for_existing(&self) -> Result<()> {
        let config = self.config();
        let present = fs::read_to_string(&config)
            .map(|text| !text.trim().is_empty())
            .unwrap_or(false);
        if present {
            return Ok(());
        }
        let public = self.age_pub(&personal_key()?)?;
        self.ensure_sops_personal(&public)
    }

    /// Read the key for `tailscale up`. Never prints it.
    pub fn tailscale_key(&self) -> Result<String> {
        if self.ui().dry_run {
            bail!("cannot read a secret in a dry run");
        }
        let value = self.get(TAILSCALE_AUTHKEY).unwrap_or_default();
        if is_empty_secret(&value) {
            bail!("tailscale-authkey is missing or empty; run `anix tailscale key`");
        }
        if !value.trim().starts_with("tskey-") {
            bail!("tailscale-authkey does not look like a Tailscale key; run `anix tailscale key`");
        }
        Ok(value.trim().to_string())
    }

    pub(crate) fn tailscale_key_present(&self) -> bool {
        self.has(TAILSCALE_AUTHKEY) && !is_empty_secret(&self.get(TAILSCALE_AUTHKEY).unwrap_or_default())
    }

    /// Decrypt once and confirm every key the local flags require. sops-nix
    /// fails the switch with "the key cannot be found" otherwise, without
    /// saying why.
    pub fn check_keys(&self) -> Result<()> {
        self.check_keys_requiring(self.tailscale_key_required()?)
    }

    /// Like `check_keys`, with the Tailscale requirement made explicit so the
    /// Mac side can verify the shared keys without demanding the auth key.
    pub fn check_keys_requiring(&self, require_tailscale_key: bool) -> Result<()> {
        let missing = self.missing_keys(require_tailscale_key)?;
        if missing.is_empty() {
            return Ok(());
        }
        if missing.len() == 1 && missing[0] == TAILSCALE_AUTHKEY {
            bail!(
                "{} is missing {}; run `anix tailscale key` to store it (CI can install with `--no-tailscale`)",
                self.file().display(),
                TAILSCALE_AUTHKEY
            );
        }
        bail!(
            "{} is missing {}; sops-nix would fail the switch",
            self.file().display(),
            missing.join(", ")
        );
    }

    /// The missing-key list, using the host flags to decide whether the
    /// Tailscale key is required. Kept separate so doctor can distinguish a
    /// missing Tailscale key (action) from any other broken secret (failure).
    /// The missing-key list with the Mac exception: a Mac may use GUI login,
    /// so the Tailscale key is optional there even when its flags are on.
    pub fn missing_keys_for(&self, mac_side: bool) -> Result<Vec<String>> {
        let require_tailscale = !mac_side && self.tailscale_key_required()?;
        self.missing_keys(require_tailscale)
    }

    fn missing_keys(&self, require_tailscale_key: bool) -> Result<Vec<String>> {
        let output = self.sops(&["decrypt", &self.file().display().to_string()])?;
        if !output.success() {
            bail!(
                "cannot decrypt {}: {}",
                self.file().display(),
                exit_reason(&output)
            );
        }
        let mut found = Vec::new();
        for line in output.stdout.lines() {
            if line.starts_with(' ') || line.starts_with('\t') {
                continue;
            }
            let Some((key, _)) = line.split_once(':') else {
                continue;
            };
            if key.is_empty() || key == "sops" {
                continue;
            }
            if key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            {
                found.push(key.to_string());
            }
        }
        let mut missing: Vec<String> = Vec::new();
        for key in REQUIRED_KEYS {
            if !found.iter().any(|value| value.as_str() == key) {
                missing.push(key.to_string());
            }
        }
        if require_tailscale_key && !tailscale_key_present(&output.stdout) {
            missing.push(TAILSCALE_AUTHKEY.to_string());
        }
        Ok(missing)
    }

    pub fn ensure_recovery_key(&self) -> Result<()> {
        let path = self.config();
        let text = fs::read_to_string(&path).unwrap_or_default();
        if recovery_anchor_present(&text) {
            if self.ui().dry_run {
                self.ui().detail("recovery recipient: present");
            } else {
                self.ui().info("recovery recipient: present");
            }
            return Ok(());
        }
        // Reading the encrypted recipients needs age-keygen and ssh-to-age,
        // and a missing tool must not make a dry run look like an interactive
        // install. Only the anchor check above is free.
        if self.ui().dry_run {
            self.ui()
                .would("generate an offline recovery key and add the recipient");
            return Ok(());
        }
        let recipients = encrypted_age_recipients(&self.file());
        let personal = personal_key()
            .ok()
            .and_then(|key| self.age_pub(&key).ok());
        let host = self.host_recipient_quiet();
        if unnamed_recovery_recipient_present(&recipients, personal.as_deref(), host.as_deref()) {
            self.ui().info(
                "recovery recipient: present (an unnamed recipient preserved in the encrypted file)",
            );
            self.ui()
                .warn("confirm the private half of that recovery key is still available offline");
            return Ok(());
        }
        if self.ui().assume_yes {
            self.ui().warn(
                "recovery key generation skipped under --yes; the personal age key is the only copy",
            );
            self.ui().warn(
                "back it up: grep AGE-SECRET-KEY ~/.config/sops/age/keys.txt | anix apw secret set anix-sops-age-key --value-stdin",
            );
            return Ok(());
        }
        if !self
            .ui()
            .ask("Generate an offline recovery age key now?", true)?
        {
            self.ui().warn(
                "no recovery recipient; if the personal key is lost the secrets are unrecoverable",
            );
            return Ok(());
        }
        let default = home()?.join(format!("anix-recovery-{}.txt", crate::probe::today()));
        let target = self
            .ui()
            .ask_text("Recovery key path", &default.display().to_string())?;
        let target = PathBuf::from(target);
        if target.exists() {
            bail!("refusing to overwrite {}", target.display());
        }
        let ran =
            self.nix
                .tool_bin_run("age", "age-keygen", &["-o", &target.display().to_string()])?;
        if !ran.ok() {
            bail!(
                "age-keygen failed; nothing was written to {}",
                target.display()
            );
        }
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        let public = self.age_pub(&target)?;
        self.add_recipient("recovery", &public)?;
        self.ui()
            .info(&format!("Recovery key written to {}", target.display()));
        self.ui()
            .warn("move it to offline media and remove it from this host");
        if target.starts_with(home()?)
            && self.ui().ask(
                &format!("Delete {} now after copying it offline?", target.display()),
                false,
            )?
        {
            let _ = fs::remove_file(&target);
        }
        Ok(())
    }

    pub fn add_recipient(&self, name: &str, recipient: &str) -> Result<()> {
        if self.ui().dry_run {
            self.ui()
                .would(&format!("add the {name} recipient and update keys"));
            return Ok(());
        }
        let path = self.config();
        let text = fs::read_to_string(&path).with_context(|| {
            format!(
                "cannot read {}; run `anix install` to recreate the sops config",
                path.display()
            )
        })?;
        let mut lines: Vec<String> = text.lines().map(|line| line.to_string()).collect();

        let commented = format!("  # {name}: &{name}");
        let existing = format!("  {name}: &{name} ");
        let wanted = format!("  {name}: &{name} {recipient}");

        if let Some(index) = lines.iter().position(|line| line.starts_with(&commented)) {
            lines[index] = wanted.clone();
        } else if let Some(index) = lines.iter().position(|line| line.starts_with(&existing)) {
            if lines[index].trim() != wanted.trim() {
                if !self.ui().ask(
                    &format!("Replace the {name} recipient in local/.sops.yaml?"),
                    true,
                )? {
                    bail!("the {name} recipient must match the host key");
                }
                lines[index] = wanted.clone();
            }
        } else if let Some(index) = lines
            .iter()
            .position(|line| line.starts_with("  personal: &personal "))
        {
            lines.insert(index + 1, wanted.clone());
        } else {
            bail!("local/.sops.yaml has no personal recipient line");
        }

        let rule = format!("      - *{name}");
        let rule_trimmed = format!("- *{name}");
        if !lines.iter().any(|line| line.trim() == rule_trimmed) {
            if let Some(index) = lines
                .iter()
                .position(|line| line.trim() == "- *personal")
            {
                lines.insert(index + 1, rule.clone());
            } else {
                bail!(
                    "could not add *{name} to the creation rule; add it to local/.sops.yaml manually"
                );
            }
        }

        if !lines
            .iter()
            .any(|line| line.trim().starts_with(&format!("- *{name}")))
        {
            bail!("could not add *{name} to the creation rule; add it manually");
        }

        write_text(&path, &format!("{}\n", lines.join("\n")))?;

        let file = self.file();
        let output = self.sops(&["updatekeys", "-y", &file.display().to_string()])?;
        if !output.success() {
            bail!(
                "sops updatekeys failed for {}: {}",
                file.display(),
                exit_reason(&output)
            );
        }
        if file.exists() {
            let updated = fs::read_to_string(&file).unwrap_or_default();
            if !updated.contains(recipient) {
                bail!(
                    "sops updatekeys did not add the {name} recipient to {}",
                    file.display()
                );
            }
        }
        Ok(())
    }
}

fn pairs(env: &[(String, String)]) -> Vec<(&str, &str)> {
    env.iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect()
}

/// sops says why it stopped on stderr; a process killed by a signal says nothing.
fn exit_reason(output: &Output) -> String {
    let stderr = output.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    match output.status.code() {
        Some(code) => format!("exit status {code}"),
        None => "killed by a signal".to_string(),
    }
}

/// A decrypted value that is a YAML null or an empty quoted string is as
/// unusable as a missing key for enrollment.
fn is_empty_secret(value: &str) -> bool {
    let value = value.trim();
    value.is_empty() || matches!(value, "''" | "\"\"" | "null" | "~")
}

/// Reject an obvious paste error before it is encrypted and only fails at the
/// next enrollment, after a switch.
fn valid_tailscale_key(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.is_empty() {
        bail!("tailscale-authkey must not be empty");
    }
    if !value.starts_with("tskey-") || value.len() < 10 {
        bail!("that does not look like a Tailscale auth key (expected tskey-…)");
    }
    Ok(value)
}

/// A single-line HCLI key from the portal. Never include the candidate value
/// in an error: it is a secret.
fn valid_hcli_api_key(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.is_empty() {
        bail!("HCLI API key must not be empty");
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("HCLI API key must be a single line without spaces or control characters");
    }
    if !value.starts_with("hrp-") || value.len() < 10 {
        bail!("that does not look like an HCLI API key (expected hrp-…)");
    }
    Ok(value)
}

/// A single-line Apify API token from the console. Never include the candidate
/// value in an error: it is a secret.
fn valid_apify_api_token(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.is_empty() {
        bail!("Apify API token must not be empty");
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("Apify API token must be a single line without spaces or control characters");
    }
    if !value.starts_with("apify_api_") || value.len() <= "apify_api_".len() {
        bail!("that does not look like an Apify API token (expected apify_api_…)");
    }
    Ok(value)
}

/// sops leaves top-level keys in plaintext and encrypts only the values. A
/// quoted or bare key line at column 0 proves the file declares the key without
/// running sops at all.
fn has_top_level_key_line(text: &str, key: &str) -> bool {
    let plain = format!("{key}:");
    let double = format!("\"{key}\":");
    let single = format!("'{key}':");
    text.lines().any(|line| {
        line.starts_with(&plain) || line.starts_with(&double) || line.starts_with(&single)
    })
}

/// Read a staged key as text, accepting the BOM/UTF-16 shapes a Windows
/// PowerShell `Out-File` or `Set-Content -Encoding UTF8` can produce.
fn read_key_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8(rest.to_vec())
            .with_context(|| format!("{} is not UTF-8", path.display()));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return decode_utf16(path, rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return decode_utf16(path, rest, false);
    }
    // Some Windows writers omit the BOM. A key has no non-ASCII bytes, so
    // the interleaved NULs identify UTF-16 without guessing from the content.
    if bytes.starts_with(b"t\0s\0k\0e\0y\0-") {
        return decode_utf16(path, &bytes, true);
    }
    if bytes.starts_with(b"\0t\0s\0k\0e\0y\0-") {
        return decode_utf16(path, &bytes, false);
    }
    String::from_utf8(bytes).with_context(|| format!("{} is not UTF-8", path.display()))
}

fn decode_utf16(path: &Path, bytes: &[u8], little_endian: bool) -> Result<String> {
    if bytes.len() % 2 != 0 {
        bail!("{} has a truncated UTF-16 value", path.display());
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    String::from_utf16(&units)
        .with_context(|| format!("{} is not valid UTF-16", path.display()))
}

fn tailscale_key_present(decrypted: &str) -> bool {
    let prefix = format!("{TAILSCALE_AUTHKEY}:");
    let mut lines = decrypted.lines().peekable();
    while let Some(line) = lines.next() {
        let line = line.strip_prefix('\u{feff}').unwrap_or(line);
        let Some(value) = line.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let value = value.trim();
        if matches!(value, "|" | ">" | "|-" | ">-") {
            return lines.next().is_some_and(|next| {
                (next.starts_with(' ') || next.starts_with('\t')) && !next.trim().is_empty()
            });
        }
        return !is_empty_secret(value);
    }
    false
}

fn indent(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn yaml_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A temp path in the key's own directory. `$HOME` and `/tmp` may be different
/// filesystems, where renaming a generated key into place fails with EXDEV and
/// strands the key in `/tmp`.
fn temp_beside(path: &Path) -> Result<PathBuf> {
    let dir = path.parent().context("key has no parent directory")?;
    let name = path.file_name().context("key has no file name")?;
    Ok(dir.join(format!(".{}.tmp", name.to_string_lossy())))
}

/// A named recovery anchor in `.sops.yaml`.
fn recovery_anchor_present(text: &str) -> bool {
    text.lines()
        .any(|line| line.starts_with("  recovery: &recovery "))
}

/// A recipient in the encrypted file that is neither the personal key nor this
/// host's key: preserved recovery material whose anchor name was lost when
/// `.sops.yaml` was recreated. Treat it as recovery so `install` does not
/// generate a second recovery key over an old one.
fn unnamed_recovery_recipient_present(
    recipients: &[String],
    personal: Option<&str>,
    host: Option<&str>,
) -> bool {
    recipients.iter().any(|recipient| {
        Some(recipient.as_str()) != personal && Some(recipient.as_str()) != host
    })
}

/// The `sops.age` recipient lines of an encrypted file. Reading them before a
/// missing `.sops.yaml` is recreated keeps offline recovery keys from being
/// silently dropped by `sops updatekeys`.
fn encrypted_age_recipients(file: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(file) else {
        return Vec::new();
    };
    let mut recipients: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("- ").unwrap_or(line);
        let Some(value) = line.strip_prefix("recipient:") else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if value.starts_with("age1") && !recipients.iter().any(|seen| seen == value) {
            recipients.push(value.to_string());
        }
    }
    recipients
}

fn write_text(path: &Path, contents: &str) -> Result<()> {
    // A dotfile manager may link .sops.yaml or the secrets file. Write through
    // the final target instead of replacing the link with a regular file.
    let path = crate::host::write_target(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = unique_sibling(&path, "writing")?;
    let write = || -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("cannot create {}", tmp.display()))?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)?;
        Ok(())
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

/// A unique sibling name so concurrent writes cannot share a temp file.
fn unique_sibling(path: &Path, tag: &str) -> Result<PathBuf> {
    let name = path.file_name().context("path has no file name")?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    Ok(path.with_file_name(format!(
        ".{}.{}.{}.{}",
        name.to_string_lossy(),
        tag,
        std::process::id(),
        nanos
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn secrets_paths_live_under_local() {
        let root = Path::new("/repo");
        assert_eq!(
            secrets_file(root),
            Path::new("/repo/local/secrets/secrets.yaml")
        );
        assert_eq!(sops_config(root), Path::new("/repo/local/.sops.yaml"));
    }

    #[test]
    fn a_staged_key_accepts_a_bom_and_utf16() {
        let dir = std::env::temp_dir().join(format!(
            "anix-cli-key-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let key = "tskey-test-1234567890";
        let utf8_bom = dir.join("utf8.key");
        let mut bytes = vec![0xef, 0xbb, 0xbf];
        bytes.extend_from_slice(format!("{key}\n").as_bytes());
        fs::write(&utf8_bom, bytes).unwrap();
        assert_eq!(read_key_file(&utf8_bom).unwrap().trim(), key);

        let utf16 = dir.join("utf16.key");
        let mut bytes = vec![0xff, 0xfe];
        for unit in format!("{key}\r\n").encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&utf16, bytes).unwrap();
        assert_eq!(read_key_file(&utf16).unwrap().trim(), key);

        let utf16_no_bom = dir.join("utf16-no-bom.key");
        let bytes: Vec<u8> = format!("{key}\n")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(&utf16_no_bom, bytes).unwrap();
        assert_eq!(read_key_file(&utf16_no_bom).unwrap().trim(), key);

        let truncated = dir.join("utf16-truncated.key");
        fs::write(&truncated, [0xff, 0xfe, b't']).unwrap();
        assert!(read_key_file(&truncated).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_sops_config_is_recreated_from_the_example() {
        let dir = std::env::temp_dir().join(format!(
            "anix-cli-sops-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(
            dir.join(".sops.yaml.example"),
            "keys:\n  personal: &personal age1example\ncreation_rules:\n  - age:\n      - *personal\n",
        )
        .unwrap();
        fs::write(dir.join("local/.sops.yaml"), "").unwrap();
        let ui = crate::ui::Ui::new(false, true);
        let nix = crate::nix::Nix::new(&ui, &dir, "anix");
        let secrets = Secrets::new(&nix);
        secrets.ensure_sops_personal("age1example").unwrap();
        assert!(fs::read_to_string(secrets.config())
            .unwrap()
            .contains("personal: &personal age1example"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recreating_sops_keeps_every_encrypted_recipient() {
        let dir = std::env::temp_dir().join(format!(
            "anix-cli-sops-recipients-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("local/secrets")).unwrap();
        fs::write(
            dir.join(".sops.yaml.example"),
            "keys:\n  personal: &personal age1example\ncreation_rules:\n  - age:\n      - *personal\n",
        )
        .unwrap();
        fs::write(
            dir.join("local/secrets/secrets.yaml"),
            "sops:\n    age:\n        - recipient: age1example\n        - recipient: age1host\n        - recipient: age1recovery\n",
        )
        .unwrap();
        let ui = crate::ui::Ui::new(false, true);
        let nix = crate::nix::Nix::new(&ui, &dir, "anix");
        let secrets = Secrets::new(&nix);
        secrets.ensure_sops_personal("age1example").unwrap();
        let text = fs::read_to_string(secrets.config()).unwrap();
        assert!(text.contains("personal: &personal age1example"));
        assert!(text.contains("      - age1host"));
        assert!(text.contains("      - age1recovery"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_named_anchor_counts_as_recovery() {
        assert!(recovery_anchor_present(
            "keys:\n  recovery: &recovery age1oldrecovery\n"
        ));
        assert!(!recovery_anchor_present(
            "keys:\n  personal: &personal age1personal\n"
        ));
    }

    #[test]
    fn an_unnamed_preserved_recipient_counts_as_recovery() {
        let recipients = vec![
            "age1personal".to_string(),
            "age1host".to_string(),
            "age1oldrecovery".to_string(),
        ];
        assert!(unnamed_recovery_recipient_present(
            &recipients,
            Some("age1personal"),
            Some("age1host"),
        ));
        assert!(!unnamed_recovery_recipient_present(
            &recipients[..2],
            Some("age1personal"),
            Some("age1host"),
        ));
    }

    #[test]
    fn yaml_quotes_apostrophes() {
        assert_eq!(yaml_quote("it's"), "'it''s'");
        assert_eq!(yaml_quote(""), "''");
    }

    #[test]
    fn indents_every_line() {
        assert_eq!(indent("a\nb\n"), "  a\n  b\n");
        assert_eq!(indent("a\nb"), "  a\n  b\n");
    }

    #[test]
    fn failure_reason_prefers_stderr() {
        use std::os::unix::process::ExitStatusExt;
        let loud = Output {
            status: std::process::ExitStatus::from_raw(3 << 8),
            stdout: String::new(),
            stderr: "  bad recipient  \n".to_string(),
        };
        assert_eq!(exit_reason(&loud), "bad recipient");
        let quiet = Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: String::new(),
            stderr: String::new(),
        };
        assert_eq!(exit_reason(&quiet), "exit status 1");
    }

    #[test]
    fn generated_keys_use_a_temp_beside_the_destination() {
        let age = Path::new("/home/u/.config/sops/age/keys.txt");
        let tmp = temp_beside(age).unwrap();
        assert_eq!(tmp, Path::new("/home/u/.config/sops/age/.keys.txt.tmp"));
        assert_eq!(tmp.parent(), age.parent());

        let builder = Path::new("/home/u/.ssh/mac-builder");
        assert_eq!(
            temp_beside(builder).unwrap(),
            Path::new("/home/u/.ssh/.mac-builder.tmp")
        );
    }

    #[test]
    fn yes_leaves_a_missing_secret_empty() {
        let ui = Ui::new(false, true);
        let nix = Nix::new(&ui, Path::new("/repo"), "anix");
        let secrets = Secrets::new(&nix);
        assert_eq!(
            secrets
                .ask_secret_or_empty("Cachix token (blank to skip):")
                .unwrap(),
            ""
        );
    }

    #[test]
    fn the_tailscale_key_must_have_a_value() {
        assert!(tailscale_key_present("tailscale-authkey: 'tskey-abc'\n"));
        assert!(tailscale_key_present("tailscale-authkey: |\n  tskey-abc\n"));
        assert!(!tailscale_key_present("tailscale-authkey: ''\n"));
        assert!(!tailscale_key_present("tailscale-authkey:\n"));
        assert!(!tailscale_key_present(
            "tailscale-authkey: |\nmac-builder-key: value\n"
        ));
        assert!(!tailscale_key_present("other: value\n"));
        assert!(is_empty_secret("~"));
        assert!(is_empty_secret("\"\""));
        assert!(!is_empty_secret("'tskey-abc'"));
    }

    #[test]
    fn the_hcli_key_line_must_be_top_level() {
        assert!(has_top_level_key_line(
            "hcli-api-key: ENC[AES256_GCM,data:abc]\n",
            HCLI_API_KEY_NAME
        ));
        assert!(has_top_level_key_line(
            "\"hcli-api-key\": ENC[AES256_GCM,data:abc]\n",
            HCLI_API_KEY_NAME
        ));
        assert!(has_top_level_key_line(
            "'hcli-api-key': ENC[AES256_GCM,data:abc]\n",
            HCLI_API_KEY_NAME
        ));
        assert!(has_top_level_key_line(
            "mac-builder-key: value\nhcli-api-key: value\n",
            HCLI_API_KEY_NAME
        ));
        assert!(!has_top_level_key_line(
            " hcli-api-key: value\n",
            HCLI_API_KEY_NAME
        ));
        assert!(!has_top_level_key_line(
            "other:\n  hcli-api-key: value\n",
            HCLI_API_KEY_NAME
        ));
        assert!(!has_top_level_key_line(
            "# hcli-api-key: value\n",
            HCLI_API_KEY_NAME
        ));
        assert!(!has_top_level_key_line(
            "other-hcli-api-key: value\n",
            HCLI_API_KEY_NAME
        ));
        assert!(!has_top_level_key_line(
            "hcli-api-key-note: value\n",
            HCLI_API_KEY_NAME
        ));
        assert!(!has_top_level_key_line(
            "mac-builder-key: value\n",
            HCLI_API_KEY_NAME
        ));
        assert!(!has_top_level_key_line("", HCLI_API_KEY_NAME));
    }

    #[test]
    fn the_hcli_api_key_validation_rejects_bad_shapes_without_echoing() {
        assert_eq!(
            valid_hcli_api_key("  hrp-1234567890 \n").unwrap(),
            "hrp-1234567890"
        );
        assert_eq!(valid_hcli_api_key("hrp-123456").unwrap(), "hrp-123456");
        for bad in [
            "",
            "   ",
            "hrp-12345",
            "tskey-1234567890",
            "hrp-has space",
            "hrp-has\ttab",
            "hrp-has\nnewline",
            "hrp-control\u{7}",
        ] {
            let error = valid_hcli_api_key(bad).unwrap_err().to_string();
            assert!(!error.is_empty());
            if !bad.trim().is_empty() {
                assert!(!error.contains(bad.trim()), "{error}");
            }
        }
        assert!(has_top_level_key_line(
            "apify-api-key: ENC[AES256_GCM,data:abc]\n",
            APIFY_API_KEY_NAME
        ));
    }

    #[test]
    fn the_apify_api_token_validation_rejects_bad_shapes_without_echoing() {
        assert_eq!(
            valid_apify_api_token("  apify_api_1234567890 \n").unwrap(),
            "apify_api_1234567890"
        );
        assert!(valid_apify_api_token("apify_api_").is_err());
        assert!(valid_apify_api_token("apify_api").is_err());
        for bad in [
            "",
            "   ",
            "hrp-1234567890",
            "apify_api_has space",
            "apify_api_has\ttab",
            "apify_api_has\nnewline",
            "apify_api_control\u{7}",
        ] {
            let error = valid_apify_api_token(bad).unwrap_err().to_string();
            assert!(!error.is_empty());
            if !bad.trim().is_empty() {
                assert!(!error.contains(bad.trim()), "{error}");
            }
        }
    }

    #[test]
    fn both_linux_hosts_require_the_tailscale_key() {
        let dir = std::env::temp_dir().join(format!(
            "anix-cli-host-semantics-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(dir.join("local/host.toml"), "tailscale = true\nrex = false\n").unwrap();
        let ui = Ui::new(false, true);
        for host in ["anix", "awsl"] {
            let nix = Nix::new(&ui, &dir, host);
            let secrets = Secrets::new(&nix);
            assert!(secrets.tailscale_key_required().unwrap(), "{host}");
        }
        let nix = Nix::new(&ui, &dir, "amac");
        let secrets = Secrets::new(&nix);
        assert!(!secrets.tailscale_key_required().unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
