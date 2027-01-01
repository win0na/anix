mod cli;
mod completions;
mod config;
mod doctor;
mod host;
mod lifecycle;
mod lists;
mod mutate;
mod status;

use std::process::ExitCode;

use clap::Parser;

use cli::{Cli, Command, FeatureCommand, ProfileCommand};
use lifecycle::RebuildAction;

#[derive(Debug, thiserror::Error)]
enum AnixError {
    #[error("anix {command} is not implemented in this scaffold")]
    NotImplemented { command: String },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl AnixError {
    fn kind(&self) -> &'static str {
        match self {
            AnixError::NotImplemented { .. } => "not_implemented",
            AnixError::Other(_) => "error",
        }
    }

    fn exit_code(&self) -> u8 {
        match self {
            AnixError::NotImplemented { .. } => 2,
            AnixError::Other(_) => 1,
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, AnixError> {
    let Cli {
        json,
        yes,
        dry_run,
        command,
    } = cli;
    match command {
        Command::Status => {
            status::run(json)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Doctor => {
            let report = doctor::run(json)?;
            if report.healthy {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::from(1))
            }
        }
        Command::Profile { command } => match command {
            ProfileCommand::List => {
                lists::run("profiles", json)?;
                Ok(ExitCode::SUCCESS)
            }
            ProfileCommand::Add { name } => {
                mutate::profile_add(&name, json, yes, dry_run)?;
                Ok(ExitCode::SUCCESS)
            }
            ProfileCommand::Remove { name } => {
                mutate::profile_remove(&name, json, yes, dry_run)?;
                Ok(ExitCode::SUCCESS)
            }
        },
        Command::Feature { command } => match command {
            FeatureCommand::List => {
                lists::run("features", json)?;
                Ok(ExitCode::SUCCESS)
            }
            FeatureCommand::Enable { name } => {
                mutate::feature_enable(&name, json, yes, dry_run)?;
                Ok(ExitCode::SUCCESS)
            }
            FeatureCommand::Disable { name } => {
                mutate::feature_disable(&name, json, yes, dry_run)?;
                Ok(ExitCode::SUCCESS)
            }
        },
        Command::Switch => {
            lifecycle::run_rebuild(RebuildAction::Switch, json, yes, dry_run)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Boot => {
            lifecycle::run_rebuild(RebuildAction::Boot, json, yes, dry_run)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Test => {
            lifecycle::run_rebuild(RebuildAction::Test, json, yes, dry_run)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Rollback => {
            lifecycle::run_rebuild(RebuildAction::Rollback, json, yes, dry_run)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Update(args) => {
            lifecycle::run_update(args.no_switch, json, yes, dry_run)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Completions(args) => {
            completions::run(args.shell)?;
            Ok(ExitCode::SUCCESS)
        }
        command => Err(AnixError::NotImplemented {
            command: command.label(),
        }),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            let message = match &err {
                AnixError::Other(error) => format!("{error:#}"),
                _ => err.to_string(),
            };
            let code = err.exit_code();
            if json {
                let envelope = serde_json::json!({
                    "ok": false,
                    "error": err.kind(),
                    "message": message,
                    "exit_code": code,
                });
                println!(
                    "{}",
                    serde_json::to_string(&envelope)
                        .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"error\"}".to_string())
                );
            } else {
                eprintln!("error: {message}");
            }
            ExitCode::from(code)
        }
    }
}
