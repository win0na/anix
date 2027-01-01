use std::io;
use std::path::Path;
use std::process::Command;

use anyhow::{anyhow, bail, Result};
use serde::Serialize;

use crate::config::{config_root, resolve_host_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildAction {
    Switch,
    Boot,
    Test,
    Rollback,
}

impl RebuildAction {
    pub fn label(self) -> &'static str {
        match self {
            RebuildAction::Switch => "switch",
            RebuildAction::Boot => "boot",
            RebuildAction::Test => "test",
            RebuildAction::Rollback => "rollback",
        }
    }

    fn subcommand(self) -> &'static str {
        match self {
            RebuildAction::Switch | RebuildAction::Rollback => "switch",
            RebuildAction::Boot => "boot",
            RebuildAction::Test => "test",
        }
    }

    fn extra_args(self) -> &'static [&'static str] {
        match self {
            RebuildAction::Rollback => &["--rollback"],
            _ => &[],
        }
    }
}

pub fn rebuild_argv(action: RebuildAction, root: &Path, host: &str) -> Vec<String> {
    let mut args = vec!["nixos-rebuild".to_string(), action.subcommand().to_string()];
    for extra in action.extra_args() {
        args.push((*extra).to_string());
    }
    args.push("--flake".to_string());
    args.push(format!("{}#{}", root.display(), host));
    args
}

pub fn update_argv(root: &Path, host: &str, no_switch: bool) -> Vec<Vec<String>> {
    let mut commands = vec![vec![
        "nix".to_string(),
        "flake".to_string(),
        "update".to_string(),
        "--flake".to_string(),
        root.display().to_string(),
    ]];
    if !no_switch {
        commands.push(rebuild_argv(RebuildAction::Switch, root, host));
    }
    commands
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,~#".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub fn render_argv(args: &[String]) -> String {
    args.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Serialize)]
struct LifecycleReport {
    ok: bool,
    command: String,
    host: String,
    dry_run: bool,
    commands: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

pub fn run_rebuild(action: RebuildAction, json: bool, _yes: bool, dry_run: bool) -> Result<()> {
    let root = config_root();
    let host = resolve_host_name()?;
    let commands = vec![rebuild_argv(action, &root, &host)];
    execute_plan(action.label(), &host, commands, json, dry_run)
}

pub fn run_update(no_switch: bool, json: bool, _yes: bool, dry_run: bool) -> Result<()> {
    let root = config_root();
    let host = resolve_host_name()?;
    let commands = update_argv(&root, &host, no_switch);
    execute_plan("update", &host, commands, json, dry_run)
}

fn summarize(stderr: &[u8], stdout: &[u8]) -> String {
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(stderr),
        String::from_utf8_lossy(stdout)
    );
    let lines: Vec<&str> = combined
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("warning:"))
        .collect();
    if lines.is_empty() {
        return "no error output".to_string();
    }
    let tail = if lines.len() > 12 {
        &lines[lines.len() - 12..]
    } else {
        &lines[..]
    };
    tail.join("\n")
}

fn execute_plan(
    operation: &str,
    host: &str,
    commands: Vec<Vec<String>>,
    json: bool,
    dry_run: bool,
) -> Result<()> {
    let rendered_commands: Vec<String> = commands.iter().map(|args| render_argv(args)).collect();
    if dry_run {
        let report = LifecycleReport {
            ok: true,
            command: operation.to_string(),
            host: host.to_string(),
            dry_run: true,
            commands: rendered_commands,
            message: Some("dry-run: commands not executed".to_string()),
        };
        if json {
            let rendered = serde_json::to_string_pretty(&report)?;
            println!("{rendered}");
        } else {
            for command in &report.commands {
                println!("{command}");
            }
        }
        return Ok(());
    }

    for args in &commands {
        let program = &args[0];
        let output = Command::new(program)
            .args(&args[1..])
            .output()
            .map_err(|err| {
                if err.kind() == io::ErrorKind::NotFound {
                    if program == "nixos-rebuild" {
                        anyhow!(
                            "nixos-rebuild not found in PATH; this command requires NixOS with nixos-rebuild installed"
                        )
                    } else {
                        anyhow!("{program} not found in PATH; install Nix and ensure it is on PATH")
                    }
                } else {
                    anyhow!("failed to run {}: {err}", render_argv(args))
                }
            })?;
        if !output.status.success() {
            let code = output.status.code().unwrap_or(1);
            let summary = summarize(&output.stderr, &output.stdout);
            bail!(
                "{} failed with exit code {code}: {summary}",
                render_argv(args)
            );
        }
        if !json {
            if !output.stdout.is_empty() {
                print!("{}", String::from_utf8_lossy(&output.stdout));
            }
            if !output.stderr.is_empty() {
                eprint!("{}", String::from_utf8_lossy(&output.stderr));
            }
        }
    }

    let report = LifecycleReport {
        ok: true,
        command: operation.to_string(),
        host: host.to_string(),
        dry_run: false,
        commands: rendered_commands,
        message: Some("completed".to_string()),
    };
    if json {
        let rendered = serde_json::to_string_pretty(&report)?;
        println!("{rendered}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        PathBuf::from("/etc/anix")
    }

    #[test]
    fn rebuild_commands_use_flake_ref() {
        assert_eq!(
            render_argv(&rebuild_argv(RebuildAction::Switch, &root(), "example")),
            "nixos-rebuild switch --flake /etc/anix#example"
        );
        assert_eq!(
            render_argv(&rebuild_argv(RebuildAction::Boot, &root(), "example")),
            "nixos-rebuild boot --flake /etc/anix#example"
        );
        assert_eq!(
            render_argv(&rebuild_argv(RebuildAction::Test, &root(), "example")),
            "nixos-rebuild test --flake /etc/anix#example"
        );
        assert_eq!(
            render_argv(&rebuild_argv(RebuildAction::Rollback, &root(), "example")),
            "nixos-rebuild switch --rollback --flake /etc/anix#example"
        );
    }

    #[test]
    fn update_commands_update_flake_then_switch() {
        let with_switch = update_argv(&root(), "example", false);
        assert_eq!(with_switch.len(), 2);
        assert_eq!(
            render_argv(&with_switch[0]),
            "nix flake update --flake /etc/anix"
        );
        assert_eq!(
            render_argv(&with_switch[1]),
            "nixos-rebuild switch --flake /etc/anix#example"
        );

        let no_switch = update_argv(&root(), "example", true);
        assert_eq!(no_switch.len(), 1);
        assert_eq!(
            render_argv(&no_switch[0]),
            "nix flake update --flake /etc/anix"
        );
    }

    #[test]
    fn shell_rendering_quotes_paths_with_spaces() {
        let rendered = render_argv(&rebuild_argv(
            RebuildAction::Switch,
            &PathBuf::from("/tmp/my config"),
            "example",
        ));
        assert_eq!(
            rendered,
            "nixos-rebuild switch --flake '/tmp/my config#example'"
        );
    }
}
