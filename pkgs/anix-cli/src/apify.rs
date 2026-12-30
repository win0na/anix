use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::config;
use crate::nix::Nix;
use crate::secrets::Secrets;
use crate::ui::Ui;

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Store or rotate the sops apify-api-key.
    Key,
}

pub fn run(ui: &Ui, args: Args) -> Result<u8> {
    match args.command {
        Command::Key => key(ui),
    }
}

fn host() -> &'static str {
    crate::probe::host()
}

fn checkout() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    config::checkout_root(&cwd)
}

fn require_checkout() -> Result<PathBuf> {
    checkout().context("no anix checkout; run anix install first")
}

fn key(ui: &Ui) -> Result<u8> {
    if crate::install::current_uid() == 0 {
        ui.fail("run as your user, not root");
        ui.hint("sudo would rewrite the encrypted secrets file as root");
        return Ok(1);
    }
    let root = require_checkout()?;
    let host = host();
    let nix = Nix::new(ui, &root, host);
    let secrets = Secrets::new(&nix);
    if ui.dry_run {
        ui.would("prompt for an Apify API token and store it as apify-api-key");
        if cfg!(target_os = "macos") {
            ui.would("run the first or normal darwin-rebuild switch");
        } else {
            ui.would(&format!(
                "run sudo nixos-rebuild switch --flake {}#{host}",
                nix.flake()
            ));
        }
        return Ok(0);
    }
    secrets.set_apify_api_key()?;
    if cfg!(target_os = "macos") {
        if crate::install::switch_mac(ui, &nix)? == crate::install::SwitchOutcome::RebootScheduled {
            ui.ok("stored apify-api-key; the daemon switch resumes after the reboot");
            return Ok(0);
        }
    } else {
        crate::install::switch_anix(ui, &nix)?;
    }
    ui.ok("stored apify-api-key and applied the switch");
    Ok(0)
}
