use std::process::ExitCode;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{CommandFactory, Parser};

mod apify;
mod apw;
mod apw_install;
mod cache;
mod checkout;
mod cli;
mod commands;
mod config;
mod dev;
mod doctor;
mod editor;
mod gitops;
mod help;
mod host;
mod install;
mod interop;
mod ios;
mod json;
mod keychain;
mod mac;
mod nix;
mod probe;
mod proc;
mod provision;
mod rea;
mod rex;
mod rex_mac;
mod secrets;
mod ssh;
mod tailscale;
mod ui;
mod windows;
mod wsl;

use cli::{Cli, Command};
use config::Config;
use ui::{Settings, Ui};

fn main() -> ExitCode {
    let raw_json = std::env::args_os().any(|arg| arg == "--json");
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return parse_error(error, raw_json),
    };
    let json = cli.json;
    // `--json` is global so every subcommand spells it the same, but only the
    // commands that produce a document accept it. This is a usage error, so it
    // exits 2 like clap's own unknown-flag error, and still prints the JSON
    // envelope the caller asked for.
    if json && !json_supported(&cli.command) {
        print_json_error(JSON_UNSUPPORTED);
        return ExitCode::from(2);
    }
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            if json {
                print_json_error(&format!("{err:#}"));
            } else {
                eprintln!("anix: {err:#}");
            }
            ExitCode::from(1)
        }
    }
}

/// A clap failure, rendered as the JSON envelope when the raw arguments asked
/// for `--json`. Help and version are not errors: let clap print and exit.
fn parse_error(error: clap::Error, json: bool) -> ExitCode {
    use clap::error::ErrorKind;
    if json
        && !matches!(
            error.kind(),
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
        )
    {
        // clap exits 2 for a usage error; the JSON envelope keeps that status.
        print_json_error(&error.to_string());
        return ExitCode::from(2);
    }
    error.exit()
}

/// Reject the flag before dispatch unless the command actually produces JSON.
/// Keeping `--json` global gives every subcommand the same spelling while the
/// contract stays honest.
fn json_supported(command: &Command) -> bool {
    match command {
        Command::Doctor(_) | Command::Rebuild(_) | Command::Dev(_) | Command::Ios(_) => true,
        Command::Tailscale(args) => matches!(&args.command, tailscale::Command::Status),
        Command::Rex(args) => matches!(&args.command, rex::Command::Status | rex::Command::Ide(_)),
        Command::Rea(args) => matches!(args.command, rea::Command::Status),
        _ => false,
    }
}

const JSON_UNSUPPORTED: &str =
    "--json is only supported by doctor, dev, ios, tailscale status, rex status, rex ide, \
     rea status, and rebuild; other commands reject it";

/// The error envelope a `--json` caller sees when the command cannot produce
/// its normal payload. The struct keeps `ok` before `error` on the wire.
#[derive(serde::Serialize)]
struct JsonError<'a> {
    ok: bool,
    error: &'a str,
}

pub(crate) fn print_json_error(message: &str) {
    let payload = JsonError {
        ok: false,
        error: message,
    };
    println!(
        "{}",
        serde_json::to_string(&payload)
            .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"anix failed\"}".to_string())
    );
}

fn run(cli: Cli) -> Result<u8> {
    // One resolution path for every command: the flag sets the same variable
    // ANIX_CONFIG_DIR names, and checkout::managed_target reads it.
    if let Some(dir) = &cli.config_dir {
        std::env::set_var("ANIX_CONFIG_DIR", dir);
    }
    let ui = Ui::with_settings(cli.dry_run, cli.yes, Settings::from_cli(&cli));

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
        Command::Doctor(args) => doctor::run(&ui, args),
        Command::Tailscale(args) => tailscale::run(&ui, &args),
        Command::Rex(args) => rex::run(&ui, &args),
        Command::Rea(args) => rea::run(&ui, args),
        Command::Apify(args) => apify::run(&ui, args),
        Command::Interop(args) => interop::run(&ui, &args),
        Command::Install(args) => install::run(&ui, &args),
        Command::Mac(args) => {
            if cfg!(target_os = "macos") {
                ui.fail("anix mac prepares the Mac from anix");
                ui.hint("run this on anix, or run anix install on the Mac itself");
                return Ok(2);
            }
            match args.command {
                Some(cli::MacCommand::ScreenSharing(options)) => {
                    mac::screen_sharing(
                        &ui,
                        &mac::ScreenSharingOptions {
                            enable: options.enable,
                            disable: options.disable,
                            // The subcommand's own flag is more specific.
                            host: options.host.or(args.host),
                        },
                    )
                }
                None => mac::run(
                    &ui,
                    &mac::Options {
                        no_first_switch: args.no_first_switch,
                        disable_filevault: !args.keep_filevault,
                        minimal: args.minimal,
                        host: args.host,
                    },
                ),
            }
        }
        Command::Apw(args) => apw::run(&ui, args),
        Command::Herdr(args) => editor::run_herdr(&ui, args),
        Command::Ttt(args) => editor::run_ttt(&ui, args),
        Command::Rebuild(args) => {
            let (root, config) = context()?;
            commands::rebuild(
                &ui,
                &root,
                args.host_name.as_deref().or(args.host.as_deref()),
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
        Command::Dev(args) => dev::run(&ui, args),
        Command::Ios(args) => ios::run(&ui, args),
    }
}

fn context() -> Result<(PathBuf, Config)> {
    let cwd = std::env::current_dir()?;
    // The same resolution `anix install` and `anix doctor` use: the flake
    // above the cwd, else `$HOME/.config/anix-config` (or ANIX_CONFIG_DIR). A
    // run from `$HOME` (the Launch Daemon's `mount-src`) still finds the
    // checkout.
    let root = config::checkout_root(&cwd).context("no anix checkout; run anix install first")?;
    let loaded = config::load_from(&root);
    if let Some(error) = loaded.error {
        anyhow::bail!("local/anix.toml: {error}");
    }
    Ok((root, loaded.config))
}
