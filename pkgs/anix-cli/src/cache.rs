use anyhow::{bail, Context, Result};

use crate::cli::{CacheArgs, CacheCommand};
use crate::config;
use crate::nix::{self, Nix};
use crate::secrets::Secrets;
use crate::ui::Ui;

const DEFAULT_CACHE: &str = "anix";

pub fn run(ui: &Ui, args: CacheArgs) -> Result<u8> {
    match args.command {
        CacheCommand::Push => push(ui),
    }
}

fn push(ui: &Ui) -> Result<u8> {
    let cwd = std::env::current_dir()?;
    let root = config::find_root(&cwd).context("run this from the anix checkout")?;
    nix::require(ui)?;

    let nix = Nix::new(ui, &root, crate::probe::host(std::env::consts::OS));
    let secrets = Secrets::new(&nix);
    let mut token = String::new();
    if ui.dry_run {
        ui.detail(&format!(
            "would read cachix-token from {} or prompt for it",
            secrets.file().display()
        ));
    } else {
        token = secrets.get("cachix-token").unwrap_or_default();
        if token.trim().is_empty() {
            ui.warn(&format!(
                "could not read cachix-token from {} (missing sops/age key or empty value)",
                secrets.file().display()
            ));
            let entered = ui.ask_secret("Cachix auth token:")?;
            if entered.trim().is_empty() {
                bail!("no token given; run anix cache push again when you have one");
            }
            secrets.set_value("cachix-token", entered.trim())?;
            ui.detail(&format!("stored in {}", secrets.file().display()));
            token = entered.trim().to_string();
        }
    }

    let cache = cache_name(&std::env::var("ANIX_CACHE").unwrap_or_default())?;
    let system = crate::probe::system();
    let attr = format!("{}#packages.{system}.anix", nix.flake());

    if ui.dry_run {
        ui.detail(&format!("would build {attr} and push it to {cache}"));
        ui.summary(&format!("would push packages.{system}.anix to {cache}"));
        return Ok(0);
    }

    ui.step(&format!("building packages.{system}.anix"));
    let log = crate::commands::state_log("cache.log");
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let build = ["build", "--no-link", attr.as_str()];
    let args = nix.args(&build);
    let ran = crate::commands::run_interactive_nix(
        ui,
        "nix",
        &args,
        &log,
        crate::commands::supports_log_format("nix"),
    )?;
    if !ran.ok() {
        ui.fail(&format!("nix build {attr} failed"));
        crate::commands::tail_failed(ui, &log);
        return Ok(1);
    }
    let output = nix.capture(&["path-info", &attr])?;
    if !output.success() {
        bail!("nix path-info {attr} failed: {}", output.stderr.trim());
    }
    let store_path = output.stdout.trim();
    if store_path.is_empty() {
        bail!("nix path-info printed no store path");
    }

    ui.step(&format!("pushing to {cache}.cachix.org"));
    let env = [("CACHIX_AUTH_TOKEN", token.trim())];
    let ran = nix.tool_bin_run_env("cachix", "cachix", &["push", &cache, store_path], &env)?;
    if ran.ok() {
        ui.summary(&format!("pushed packages.{system}.anix to {cache}"));
        Ok(0)
    } else {
        ui.fail("cachix push failed");
        Ok(1)
    }
}

/// `ANIX_CACHE` may be a `https://<name>.cachix.org` URL or a bare cache name.
fn cache_name(raw: &str) -> Result<String> {
    let raw = raw.trim().trim_end_matches('/');
    if raw.is_empty() {
        return Ok(DEFAULT_CACHE.to_string());
    }
    let host = raw
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    if let Some(name) = host.strip_suffix(".cachix.org") {
        if is_cache_name(name) {
            return Ok(name.to_string());
        }
        bail!("ANIX_CACHE has a bad cache name in {raw}: expected [A-Za-z0-9-]+");
    }
    if is_cache_name(host) {
        return Ok(host.to_string());
    }
    bail!("ANIX_CACHE must be a bare cache name ([A-Za-z0-9-]+) or a *.cachix.org host, got {raw}; this pushes with cachix")
}

fn is_cache_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_url_or_a_name() {
        assert_eq!(cache_name("").unwrap(), "anix");
        assert_eq!(cache_name("anix").unwrap(), "anix");
        assert_eq!(cache_name("https://anix.cachix.org").unwrap(), "anix");
        assert_eq!(cache_name("https://anix.cachix.org/").unwrap(), "anix");
        assert_eq!(cache_name("anix.cachix.org").unwrap(), "anix");
        assert_eq!(cache_name("other").unwrap(), "other");
    }

    #[test]
    fn rejects_a_cache_this_cannot_push_to() {
        assert!(cache_name("https://cache.example.net").is_err());
        assert!(cache_name("anix/foo").is_err());
        assert!(cache_name("anix.cachix.org.evil").is_err());
        assert!(cache_name("https://.cachix.org").is_err());
    }
}
