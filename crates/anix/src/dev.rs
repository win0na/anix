//! `anix dev`: the local gate, GitHub Actions helpers, and the optional
//! Linux xtool compile check. No subcommand takes a host selector or reads a
//! config repository.

use std::env;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::json::{self, Failure};
use crate::ui::Ui;

#[derive(Debug, Args)]
pub struct DevArgs {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the local check gate.
    Check(CheckArgs),
    /// Dispatch a GitHub Actions workflow.
    Ci(CiArgs),
    /// Stream the logs of a workflow run.
    Logs(LogsArgs),
    /// Download the artifacts of a workflow run.
    Artifacts(ArtifactsArgs),
    /// Compile-check the current package with a local SDK through xtool.
    Build(BuildArgs),
}

#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Run the fast iteration gate instead of the full one.
    #[arg(long)]
    pub fast: bool,
}

#[derive(Debug, Args)]
pub struct CiArgs {
    /// Workflow file name or ID.
    #[arg(long, value_name = "NAME", default_value = "ci")]
    pub workflow: String,

    /// Branch or SHA to dispatch.
    #[arg(long, value_name = "REF")]
    pub r#ref: Option<String>,

    /// Follow the dispatched run until it finishes.
    #[arg(long)]
    pub watch: bool,
}

#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Workflow run ID.
    pub run_id: String,

    /// Job name or ID.
    #[arg(long, value_name = "NAME")]
    pub job: Option<String>,

    /// Wait for the run to finish before showing its logs.
    #[arg(long)]
    pub follow: bool,
}

#[derive(Debug, Args)]
pub struct ArtifactsArgs {
    /// Workflow run ID.
    pub run_id: String,

    /// Directory to download into.
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    /// Local iOS SDK directory.
    #[arg(long, value_name = "PATH")]
    pub sdk: Option<PathBuf>,
}

pub fn run(ui: &Ui, args: DevArgs) -> anyhow::Result<u8> {
    let (command, result) = match args.command {
        Command::Check(options) => ("dev check", check(ui, &options)),
        Command::Ci(options) => ("dev ci", ci(ui, &options)),
        Command::Logs(options) => ("dev logs", logs(ui, &options)),
        Command::Artifacts(options) => ("dev artifacts", artifacts(ui, &options)),
        Command::Build(options) => ("dev build", build(ui, &options)),
    };
    Ok(json::finish(ui, command, result))
}

/// `anix dev` runs on Linux and macOS. Anywhere else a command that needs
/// their tooling is unavailable, not a usage error.
fn platform(command: &str) -> Result<(), Failure> {
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        Ok(())
    } else {
        Err(Failure::unavailable(format!(
            "{command} runs on Linux and macOS"
        )))
    }
}

/// The anix checkout above the working directory, else `$HOME/.config/anix-config`.
fn checkout_root() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    crate::config::checkout_root(&cwd)
}

/// A program is available when an executable file of that name is on PATH.
fn on_path(program: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|dir| {
        let candidate = dir.join(program);
        candidate.is_file() && is_executable(&candidate)
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn require(program: &str, hint: &str) -> Result<(), Failure> {
    if on_path(program) {
        Ok(())
    } else {
        Err(Failure::unavailable(format!(
            "{program} is not on PATH; {hint}"
        )))
    }
}

fn run_ui(ui: &Ui, program: &str, args: &[String]) -> Result<crate::ui::Ran, Failure> {
    ui.run(program, args)
        .map_err(|error| Failure::failed(format!("{error:#}")))
}

fn exit_code(ran: &crate::ui::Ran) -> i64 {
    ran.code().map(i64::from).unwrap_or(-1)
}

fn check(ui: &Ui, options: &CheckArgs) -> Result<Value, Failure> {
    platform("dev check")?;
    let root = checkout_root()
        .ok_or_else(|| Failure::unavailable("no anix checkout; run anix install first"))?;
    let script = root.join("scripts/check.sh");
    if !script.is_file() {
        return Err(Failure::unavailable(format!(
            "{} is missing",
            script.display()
        )));
    }
    let mut args = vec!["scripts/check.sh".to_string()];
    if options.fast {
        args.push("--fast".to_string());
    }
    let ran = ui
        .run_env_in("bash", &args, &[], &root)
        .map_err(|error| Failure::failed(format!("{error:#}")))?;
    let data = json!({
        "root": root.display().to_string(),
        "fast": options.fast,
        "dry_run": ui.dry_run,
        "exit_code": exit_code(&ran),
    });
    if ran.ok() {
        if !ui.json {
            ui.summary(if options.fast {
                "fast check passed"
            } else {
                "check passed"
            });
        }
        Ok(data)
    } else {
        Err(Failure::failed("the check gate failed").with_data(data))
    }
}

fn ci(ui: &Ui, options: &CiArgs) -> Result<Value, Failure> {
    platform("dev ci")?;
    require("gh", "install the GitHub CLI")?;

    let mut dispatch = vec![
        "workflow".to_string(),
        "run".to_string(),
        options.workflow.clone(),
    ];
    if let Some(reference) = &options.r#ref {
        dispatch.push("--ref".to_string());
        dispatch.push(reference.clone());
    }
    let ran = run_ui(ui, "gh", &dispatch)?;
    if !ran.ok() {
        return Err(Failure::failed(format!(
            "gh workflow run exited {}",
            exit_code(&ran)
        )));
    }

    let mut data = json!({
        "workflow": options.workflow,
        "ref": options.r#ref,
        "watch": options.watch,
        "dry_run": ui.dry_run,
    });
    if options.watch {
        if ui.dry_run {
            ui.would("watch the dispatched run");
        } else {
            let run_id = latest_run(ui, &options.workflow)?;
            data["run_id"] = json!(run_id);
            let watched = run_ui(
                ui,
                "gh",
                &[
                    "run".to_string(),
                    "watch".to_string(),
                    run_id.clone(),
                    "--exit-status".to_string(),
                ],
            )?;
            if !watched.ok() {
                return Err(Failure::failed(format!("the workflow run {run_id} failed"))
                    .with_data(data));
            }
        }
    }
    if !ui.json {
        ui.summary("workflow dispatched");
    }
    Ok(data)
}

/// The newest run of a workflow, used right after dispatching it.
fn latest_run(ui: &Ui, workflow: &str) -> Result<String, Failure> {
    let output = ui
        .capture(
            "gh",
            &[
                "run",
                "list",
                "--workflow",
                workflow,
                "--limit",
                "1",
                "--json",
                "databaseId",
                "--jq",
                ".[0].databaseId",
            ],
        )
        .map_err(|error| Failure::failed(format!("{error:#}")))?;
    let run_id = output.stdout.trim().to_string();
    if !output.success() || run_id.is_empty() {
        return Err(Failure::failed("could not find the dispatched run"));
    }
    Ok(run_id)
}

fn logs(ui: &Ui, options: &LogsArgs) -> Result<Value, Failure> {
    platform("dev logs")?;
    require("gh", "install the GitHub CLI")?;

    let mut watch_failed = false;
    if options.follow && !ui.dry_run {
        let watched = run_ui(
            ui,
            "gh",
            &[
                "run".to_string(),
                "watch".to_string(),
                options.run_id.clone(),
                "--exit-status".to_string(),
            ],
        )?;
        watch_failed = !watched.ok();
    }

    let mut view = vec![
        "run".to_string(),
        "view".to_string(),
        options.run_id.clone(),
        "--log".to_string(),
    ];
    if let Some(job) = &options.job {
        view.push("--job".to_string());
        view.push(job.clone());
    }
    let ran = run_ui(ui, "gh", &view)?;

    let data = json!({
        "run_id": options.run_id,
        "job": options.job,
        "follow": options.follow,
        "exit_code": exit_code(&ran),
    });
    if !ran.ok() {
        return Err(Failure::failed("gh run view failed").with_data(data));
    }
    if watch_failed {
        return Err(Failure::failed(format!(
            "the workflow run {} failed",
            options.run_id
        ))
        .with_data(data));
    }
    Ok(data)
}

fn artifacts(ui: &Ui, options: &ArtifactsArgs) -> Result<Value, Failure> {
    platform("dev artifacts")?;
    require("gh", "install the GitHub CLI")?;

    let mut download = vec![
        "run".to_string(),
        "download".to_string(),
        options.run_id.clone(),
    ];
    if let Some(out) = &options.out {
        download.push("--dir".to_string());
        download.push(out.display().to_string());
    }
    let ran = run_ui(ui, "gh", &download)?;
    let data = json!({
        "run_id": options.run_id,
        "out": options.out.as_ref().map(|path| path.display().to_string()),
        "exit_code": exit_code(&ran),
    });
    if ran.ok() {
        Ok(data)
    } else {
        Err(Failure::failed("gh run download failed").with_data(data))
    }
}

fn build(ui: &Ui, options: &BuildArgs) -> Result<Value, Failure> {
    platform("dev build")?;
    require(
        "xtool",
        "install the Linux Swift toolchain from xtool.sh",
    )?;

    let sdk = options
        .sdk
        .clone()
        .or_else(|| env::var_os("ANIX_IOS_SDK").map(PathBuf::from))
        .ok_or_else(|| {
            Failure::unavailable("no SDK: pass --sdk <path> to a local iOS SDK")
        })?;
    if !sdk.is_dir() {
        return Err(Failure::unavailable(format!(
            "the SDK at {} is not a directory",
            sdk.display()
        )));
    }

    let sdk_text = sdk.display().to_string();
    let ran = ui
        .run_env(
            "xtool",
            &["dev".to_string(), "build".to_string()],
            &[("SDKROOT", sdk_text.as_str())],
        )
        .map_err(|error| Failure::failed(format!("{error:#}")))?;
    let data = json!({
        "sdk": sdk_text,
        "dry_run": ui.dry_run,
        "exit_code": exit_code(&ran),
    });
    if ran.ok() {
        if !ui.json {
            ui.summary("xtool compile check passed");
        }
        Ok(data)
    } else {
        Err(Failure::failed("the xtool compile check failed").with_data(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    fn parse(argv: &[&str]) -> crate::cli::Cli {
        crate::cli::Cli::try_parse_from(argv).expect("the arguments parse")
    }

    fn dev(argv: &[&str]) -> Command {
        let cli = parse(argv);
        let crate::cli::Command::Dev(args) = cli.command else {
            panic!("not anix dev");
        };
        args.command
    }

    #[test]
    fn parses_the_check_flags() {
        let Command::Check(options) = dev(&["anix", "dev", "check"]) else {
            panic!("not dev check");
        };
        assert!(!options.fast);
        let Command::Check(options) = dev(&["anix", "dev", "check", "--fast"]) else {
            panic!("not dev check");
        };
        assert!(options.fast);
    }

    #[test]
    fn ci_defaults_to_the_ci_workflow() {
        let Command::Ci(options) = dev(&["anix", "dev", "ci"]) else {
            panic!("not dev ci");
        };
        assert_eq!(options.workflow, "ci");
        assert_eq!(options.r#ref, None);
        assert!(!options.watch);
    }

    #[test]
    fn parses_ci_options() {
        let Command::Ci(options) = dev(&[
            "anix",
            "dev",
            "ci",
            "--workflow",
            "e2e",
            "--ref",
            "main",
            "--watch",
        ]) else {
            panic!("not dev ci");
        };
        assert_eq!(options.workflow, "e2e");
        assert_eq!(options.r#ref.as_deref(), Some("main"));
        assert!(options.watch);
    }

    #[test]
    fn parses_logs_and_artifacts() {
        let Command::Logs(options) =
            dev(&["anix", "dev", "logs", "42", "--job", "test", "--follow"])
        else {
            panic!("not dev logs");
        };
        assert_eq!(options.run_id, "42");
        assert_eq!(options.job.as_deref(), Some("test"));
        assert!(options.follow);

        let Command::Artifacts(options) =
            dev(&["anix", "dev", "artifacts", "42", "--out", "/tmp/a"])
        else {
            panic!("not dev artifacts");
        };
        assert_eq!(options.run_id, "42");
        assert_eq!(options.out.as_deref(), Some(Path::new("/tmp/a")));
    }

    #[test]
    fn parses_the_build_sdk() {
        let Command::Build(options) = dev(&["anix", "dev", "build", "--sdk", "/tmp/sdk"])
        else {
            panic!("not dev build");
        };
        assert_eq!(options.sdk.as_deref(), Some(Path::new("/tmp/sdk")));
    }

    #[test]
    fn dev_takes_no_host_selector() {
        assert!(crate::cli::Cli::try_parse_from(["anix", "dev", "check", "--host", "aphone"])
            .is_err());
    }

    #[test]
    fn finds_executables_on_path() {
        let dir = std::env::temp_dir().join(format!("anix-dev-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("anix-dev-probe");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let previous = std::env::var_os("PATH");
        std::env::set_var("PATH", &dir);
        let found = on_path("anix-dev-probe");
        let missing = on_path("anix-dev-no-such-tool");
        match previous {
            Some(value) => std::env::set_var("PATH", value),
            None => std::env::remove_var("PATH"),
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(found);
        assert!(!missing);
    }
}
