use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::config::{config_root, resolve_host_name};
use crate::host::{
    self, commit_host_file, ensure_git_ready, render_host_file, unified_diff,
    validate_feature_name, validate_nix_syntax, validate_profile_name, write_host_file_atomic,
    HostOptions, Transition,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationAction {
    ProfileAdd,
    ProfileRemove,
    FeatureEnable,
    FeatureDisable,
}

impl MutationAction {
    fn label(self) -> &'static str {
        match self {
            MutationAction::ProfileAdd => "profile add",
            MutationAction::ProfileRemove => "profile remove",
            MutationAction::FeatureEnable => "feature enable",
            MutationAction::FeatureDisable => "feature disable",
        }
    }

    fn describe(self, name: &str) -> String {
        format!("{} {name}", self.label())
    }

    fn validate(self, name: &str) -> Result<()> {
        match self {
            MutationAction::ProfileAdd | MutationAction::ProfileRemove => {
                validate_profile_name(name)
            }
            MutationAction::FeatureEnable | MutationAction::FeatureDisable => {
                validate_feature_name(name)
            }
        }
    }

    fn apply(self, options: &HostOptions, name: &str) -> Result<Transition> {
        match self {
            MutationAction::ProfileAdd => host::profile_add(options, name),
            MutationAction::ProfileRemove => host::profile_remove(options, name),
            MutationAction::FeatureEnable => host::feature_enable(options, name),
            MutationAction::FeatureDisable => host::feature_disable(options, name),
        }
    }
}

#[derive(Debug, Serialize)]
struct MutationReport {
    ok: bool,
    command: String,
    name: String,
    host: String,
    changed: bool,
    dry_run: bool,
    host_file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    message: String,
}

pub fn profile_add(name: &str, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    run_mutation(MutationAction::ProfileAdd, name, json, yes, dry_run)
}

pub fn profile_remove(name: &str, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    run_mutation(MutationAction::ProfileRemove, name, json, yes, dry_run)
}

pub fn feature_enable(name: &str, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    run_mutation(MutationAction::FeatureEnable, name, json, yes, dry_run)
}

pub fn feature_disable(name: &str, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    run_mutation(MutationAction::FeatureDisable, name, json, yes, dry_run)
}

fn run_mutation(
    action: MutationAction,
    name: &str,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<()> {
    action.validate(name)?;
    let host = resolve_host_name()?;
    let root = config_root();
    if !root.is_dir() {
        bail!(
            "config root {} does not exist; set ANIX_CONFIG_DIR or install anix first",
            root.display()
        );
    }
    let current = host::read_host_options(&root, &host)?;
    let transition = action.apply(&current, name)?;

    let target = host_path(&root, &host);
    let relative = format!("hosts/{host}.nix");
    let old = match fs::read_to_string(&target) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("reading managed host file {}", target.display()));
        }
    };
    let rendered = render_host_file(&host, &transition.options);
    let changed = transition.changed || old != rendered;
    let diff = unified_diff(&relative, &old, &rendered);
    let describe = action.describe(name);
    let note = if transition.notes.is_empty() {
        None
    } else {
        Some(transition.notes.join("; "))
    };

    let host_file = target.display().to_string();
    if dry_run {
        let message = if changed {
            format!("dry-run: would update {host} configuration ({describe})")
        } else {
            format!("dry-run: no changes for {host} ({describe})")
        };
        let report = MutationReport {
            ok: true,
            command: action.label().to_string(),
            name: name.to_string(),
            host,
            changed,
            dry_run: true,
            host_file,
            note,
            diff: if changed && !diff.is_empty() {
                Some(diff.clone())
            } else {
                None
            },
            commit: None,
            message: message.clone(),
        };
        emit(&report, json, &diff);
        return Ok(());
    }

    if !changed {
        let report = MutationReport {
            ok: true,
            command: action.label().to_string(),
            name: name.to_string(),
            host: host.clone(),
            changed: false,
            dry_run: false,
            host_file,
            note,
            diff: None,
            commit: None,
            message: format!("no changes for {host} ({describe})"),
        };
        emit(&report, json, "");
        return Ok(());
    }

    confirm(&describe, json, yes)?;
    ensure_git_ready(&root)?;
    validate_nix_syntax(&rendered)?;
    write_host_file_atomic(&root, &host, &rendered)?;

    let commit_message = format!("anix: update {host} host configuration: {describe}");
    let commit = commit_host_file(&root, &host, &commit_message)?;
    let message = match &commit {
        Some(rev) => format!("updated {host} configuration ({describe}) in commit {rev}"),
        None => format!("updated {host} configuration ({describe})"),
    };
    let report = MutationReport {
        ok: true,
        command: action.label().to_string(),
        name: name.to_string(),
        host,
        changed: true,
        dry_run: false,
        host_file,
        note,
        diff: if diff.is_empty() { None } else { Some(diff) },
        commit,
        message,
    };
    emit(&report, json, "");
    Ok(())
}

fn host_path(root: &std::path::Path, host: &str) -> PathBuf {
    root.join("hosts").join(format!("{host}.nix"))
}

fn confirm(description: &str, json: bool, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if json || !io::stdin().is_terminal() {
        bail!(
            "confirmation required for {description}; pass --yes (or --dry-run to preview without changes)"
        );
    }
    print!("Apply {description}? [y/N] ");
    io::stdout().flush().ok();
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .context("reading confirmation from stdin")?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => bail!("aborted: no changes applied"),
    }
}

fn emit(report: &MutationReport, json: bool, diff: &str) {
    if json {
        let rendered = serde_json::to_string_pretty(report)
            .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialization_failed\"}".to_string());
        println!("{rendered}");
    } else {
        println!("{}", report.message);
        if let Some(note) = &report.note {
            println!("note: {note}");
        }
        if report.dry_run && !diff.is_empty() {
            print!("{diff}");
        }
    }
}
