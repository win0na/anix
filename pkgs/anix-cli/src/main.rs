use std::process::ExitCode;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;

mod cli;
mod commands;
mod config;
mod doctor;
mod gitops;
mod install;
mod migrate;
mod nix;
mod probe;
mod proc;
mod secrets;
mod ui;

use cli::{Cli, Command};
use config::Config;
use ui::Ui;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("anix: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<u8> {
    let cli = Cli::parse();
    let ui = Ui::new(cli.dry_run, cli.yes);

    match cli.command {
        Command::Version => {
            println!("anix {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Command::Doctor(args) => doctor::run(args),
        Command::Install => install::run(&ui),
        Command::Migrate => migrate::run(&ui),
        Command::Rebuild(args) => {
            let (root, config) = context()?;
            commands::rebuild(&ui, &root, args.host.as_deref(), &config)
        }
        Command::MountSrc => {
            let (_root, config) = context()?;
            commands::mount_src(&ui, &config)
        }
        Command::Projects(args) => {
            let (_root, config) = context()?;
            commands::projects(&ui, &config, &args.names, ui.dry_run)
        }
        Command::Ios(args) => {
            let (_root, config) = context()?;
            commands::ios(&ui, &config, args)
        }
    }
}

fn context() -> Result<(PathBuf, Config)> {
    let cwd = std::env::current_dir()?;
    let root = config::find_root(&cwd).context("run this from the anix checkout")?;
    let loaded = config::load_from(&root);
    if let Some(error) = loaded.error {
        anyhow::bail!("local/anix.toml: {error}");
    }
    Ok((root, loaded.config))
}
