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
    let mut token = secrets.get("cachix-token").unwrap_or_default();
    if token.trim().is_empty() {
        if ui.dry_run {
            ui.warn(&format!(
                "cachix-token is empty in {}; a real push would fail",
                secrets.file().display()
            ));
        } else {
            let entered = ui.ask_secret("Cachix auth token:")?;
            if entered.trim().is_empty() {
                bail!("no token given; run anix cache push again when you have one");
            }
            secrets.set_value("cachix-token", entered.trim())?;
            ui.info(&format!("stored in {}", secrets.file().display()));
            token = entered.trim().to_string();
        }
    }

    let cache = cache_name(&std::env::var("ANIX_CACHE").unwrap_or_default());
    let system = crate::probe::system();
    let attr = format!("{}#packages.{system}.anix", nix.flake());

    if ui.dry_run {
        ui.info(&format!("would build {attr} and push it to {cache}"));
        return Ok(0);
    }

    ui.step(&format!("building packages.{system}.anix"));
    let output = nix.capture(&["build", "--no-link", "--print-out-paths", &attr])?;
    if !output.success() {
        bail!("nix build failed; run it directly to see the error");
    }
    let store_path = output.stdout.trim();
    if store_path.is_empty() {
        bail!("nix build printed no store path");
    }

    ui.step(&format!("pushing to {cache}.cachix.org"));
    let env = [("CACHIX_AUTH_TOKEN", token.trim())];
    let ran = nix.tool_bin_run_env("cachix", "cachix", &["push", &cache, store_path], &env)?;
    Ok(if ran.ok() { 0 } else { 1 })
}

/// `ANIX_CACHE` may be a URL or a bare cache name.
fn cache_name(raw: &str) -> String {
    let name = raw
        .trim()
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches(".cachix.org");
    if name.is_empty() {
        DEFAULT_CACHE.to_string()
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_url_or_a_name() {
        assert_eq!(cache_name(""), "anix");
        assert_eq!(cache_name("anix"), "anix");
        assert_eq!(cache_name("https://anix.cachix.org"), "anix");
        assert_eq!(cache_name("https://anix.cachix.org/"), "anix");
        assert_eq!(cache_name("other"), "other");
    }
}
