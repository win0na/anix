use std::process::ExitCode;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{CommandFactory, Parser};

mod apw;
mod apw_install;
mod cache;
mod checkout;
mod cli;
mod commands;
mod config;
mod doctor;
mod editor;
mod gitops;
mod help;
mod host;
mod install;
mod interop;
mod mac;
mod migrate;
mod nix;
mod probe;
mod proc;
mod provision;
mod rex;
mod rex_mac;
mod secrets;
mod ssh;
mod tailscale;
mod ui;
mod windows;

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
        Command::Help(args) => {
            if args.markdown {
                print!("{}", help::markdown());
            } else {
                Cli::command().print_help()?;
                println!();
            }
            Ok(0)
        }
        Command::Doctor(args) => doctor::run(args),
        Command::Tailscale(args) => tailscale::run(&ui, &args),
        Command::Rex(args) => rex::run(&ui, &args),
        Command::Interop(args) => interop::run(&ui, &args),
        Command::Install(args) => install::run(&ui, &args),
        Command::Mac(args) => match args.command {
            Some(cli::MacCommand::ScreenSharing(options)) => {
                mac::screen_sharing(
                    &ui,
                    &mac::ScreenSharingOptions {
                        enable: options.enable,
                        disable: options.disable,
                    },
                )
            }
            None => mac::run(
                &ui,
                &mac::Options {
                    no_first_switch: args.no_first_switch,
                    disable_filevault: args.disable_filevault,
                },
            ),
        },
        Command::Apw(args) => apw::run(&ui, args),
        Command::Herdr(args) => editor::run_herdr(&ui, args),
        Command::Ttt(args) => editor::run_ttt(&ui, args),
        Command::Rebuild(args) => {
            let (root, config) = context()?;
            commands::rebuild(
                &ui,
                &root,
                args.host.as_deref(),
                args.update,
                &config,
            )
        }
        Command::MountSrc => {
            let (_root, config) = context()?;
            commands::mount_src(&ui, &config)
        }
        Command::Projects(args) => {
            let (_root, config) = context()?;
            commands::projects(&ui, &config, &args.names, ui.dry_run)
        }
        Command::Cache(args) => cache::run(&ui, args),
        Command::Ios(args) => {
            let (_root, config) = context()?;
            commands::ios(&ui, &config, args)
        }
    }
}

fn context() -> Result<(PathBuf, Config)> {
    let cwd = std::env::current_dir()?;
    // The same resolution `anix install` and `anix doctor` use: the flake
    // above the cwd, else `$HOME/.config/anix`. A run from `$HOME` (the Launch
    // Daemon's `mount-src`) still finds the checkout.
    let root = config::checkout_root(&cwd).context("no anix checkout; run anix install first")?;
    let loaded = config::load_from(&root);
    if let Some(error) = loaded.error {
        anyhow::bail!("local/anix.toml: {error}");
    }
    Ok((root, loaded.config))
}
