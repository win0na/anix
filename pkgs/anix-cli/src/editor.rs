use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;

use crate::config;
use crate::nix;
use crate::proc::{self, Mode};
use crate::secrets;
use crate::ssh::Remote;
use crate::ui::Ui;

#[derive(Debug, Args)]
pub struct HerdrArgs {
    #[command(subcommand)]
    pub command: HerdrCommand,
}

#[derive(Debug, Subcommand)]
pub enum HerdrCommand {
    /// Run one Rootshel profile shortcut.
    Action(ActionArgs),
    /// Build the IDE layout in the focused workspace.
    Ide(IdeArgs),
    /// Link the local Herdr plugins from this checkout.
    Plugins,
}

#[derive(Debug, Args)]
pub struct ActionArgs {
    #[arg(value_enum)]
    pub action: Action,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Action {
    /// IDE layout: sidebar, agent, ttt.
    Ide,
    /// herdr-bar as a full-tab overlay.
    Bar,
    /// Open or focus the explorer sidebar.
    Sidebar,
    /// Open ttt in a new pane.
    Ttt,
}

#[derive(Debug, Args)]
pub struct IdeArgs {
    /// Pane to build the layout around. Defaults to the focused pane.
    #[arg(long)]
    pub pane: Option<String>,
}

pub fn run_herdr(ui: &Ui, args: HerdrArgs) -> Result<u8> {
    match args.command {
        HerdrCommand::Action(args) => action(ui, args.action),
        HerdrCommand::Ide(args) => ide(ui, args.pane.as_deref()),
        HerdrCommand::Plugins => plugins(ui),
    }
}

fn herdr_bin() -> Result<String> {
    if let Ok(path) = env::var("HERDR_BIN_PATH") {
        if Path::new(&path).is_file() {
            return Ok(path);
        }
    }
    if nix::on_path("herdr") {
        return Ok("herdr".to_string());
    }
    if let Some(home) = env::var_os("HOME") {
        let hand = PathBuf::from(home).join(".local/opt/herdr-rootshell/bin/herdr");
        if hand.is_file() {
            return Ok(hand.display().to_string());
        }
    }
    bail!("herdr is not on PATH")
}

fn action(ui: &Ui, action: Action) -> Result<u8> {
    let herdr = herdr_bin()?;
    let ran = match action {
        Action::Ide => return ide(ui, None),
        Action::Bar => ui.run(
            &herdr,
            &[
                "plugin",
                "pane",
                "open",
                "--plugin",
                "herdr-bar",
                "--entrypoint",
                "bar",
                "--placement",
                "overlay",
            ],
        )?,
        Action::Sidebar => ui.run(
            &herdr,
            &["plugin", "action", "invoke", "herdr-sidebar.show-explorer"],
        )?,
        Action::Ttt => ui.run(
            &herdr,
            &[
                "plugin",
                "pane",
                "open",
                "--plugin",
                "ttt.editor",
                "--entrypoint",
                "editor",
            ],
        )?,
    };
    Ok(if ran.ok() { 0 } else { 1 })
}

fn ide(ui: &Ui, pane: Option<&str>) -> Result<u8> {
    let herdr = herdr_bin()?;
    let state = ui.capture(&herdr, &["pane", "list"])?;
    if !state.success() {
        bail!("herdr pane list failed: {}", state.stderr.trim());
    }
    let state: Value = serde_json::from_str(&state.stdout).context("could not parse herdr panes")?;
    let panes = state
        .pointer("/result/panes")
        .and_then(Value::as_array)
        .context("herdr pane list has no panes")?;

    let agent = match pane.map(str::to_string).or_else(|| env::var("HERDR_PANE_ID").ok()) {
        Some(id) if !id.is_empty() => id,
        _ => panes
            .iter()
            .find(|pane| pane.get("focused").and_then(Value::as_bool) == Some(true))
            .and_then(|pane| pane.get("pane_id"))
            .and_then(Value::as_str)
            .context("no focused pane")?
            .to_string(),
    };

    let current = panes
        .iter()
        .find(|pane| pane.get("pane_id").and_then(Value::as_str) == Some(agent.as_str()))
        .context("the pane is not in the workspace")?;
    let workspace = current
        .get("workspace_id")
        .and_then(Value::as_str)
        .context("the pane has no workspace")?;
    let cwd = current
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty() && *cwd != "null")
        .map(str::to_string)
        .unwrap_or_else(|| env::current_dir().unwrap_or_default().display().to_string());

    let ttt = panes.iter().find_map(|pane| {
        let in_workspace = pane.get("workspace_id").and_then(Value::as_str) == Some(workspace);
        let token = pane
            .get("tokens")
            .and_then(|tokens| tokens.get("hs-ttt-workspace"))
            .and_then(Value::as_str)
            == Some(workspace);
        if in_workspace && token {
            pane.get("pane_id").and_then(Value::as_str).map(str::to_string)
        } else {
            None
        }
    });

    if ttt.is_none() {
        if !nix::on_path("ttt") {
            bail!("ttt is not on PATH");
        }
        let tmpdir = runtime_dir().join(format!("herdr-ttt-{workspace}"));
        let split_args = vec![
            "pane".to_string(),
            "split".to_string(),
            agent.clone(),
            "--direction".to_string(),
            "down".to_string(),
            "--ratio".to_string(),
            "0.65".to_string(),
            "--cwd".to_string(),
            cwd.clone(),
            "--env".to_string(),
            format!("TMPDIR={}", tmpdir.display()),
            "--no-focus".to_string(),
        ];
        if ui.dry_run {
            ui.info(&format!("would prepare {}", tmpdir.display()));
            ui.info(&format!("would run: {}", ui.command(&herdr, &split_args)));
        } else {
            fs::create_dir_all(&tmpdir)?;
            fs::set_permissions(&tmpdir, fs::Permissions::from_mode(0o700))?;
            let split = ui.capture(&herdr, &split_args)?;
            if !split.success() {
                bail!("herdr pane split failed: {}", split.stderr.trim());
            }
            let split: Value =
                serde_json::from_str(&split.stdout).context("could not parse the split pane")?;
            let new_pane = split
                .pointer("/result/pane/pane_id")
                .and_then(Value::as_str)
                .context("split returned no pane")?
                .to_string();
            let ran = ui.run(&herdr, &["pane", "run", &new_pane, "ttt"])?;
            if !ran.ok() {
                bail!("could not start ttt in the new pane");
            }
            ui.run(
                &herdr,
                &[
                    "pane",
                    "report-metadata",
                    &new_pane,
                    "--source",
                    "herdr-sidebar-ttt",
                    "--token",
                    &format!("hs-ttt-workspace={workspace}"),
                    "--token",
                    &format!("hs-ttt-tmpdir={}", tmpdir.display()),
                ],
            )?;
        }
    }

    let _ = ui.run(
        &herdr,
        &["plugin", "action", "invoke", "herdr-sidebar.show-explorer"],
    );

    if let Some(socket) = env::var_os("HERDR_SOCKET_PATH") {
        if focus_over_socket(Path::new(&socket), &agent).is_ok() {
            return Ok(0);
        }
    }
    let _ = ui.run(&herdr, &["plugin", "pane", "focus", &agent]);
    Ok(0)
}

fn focus_over_socket(socket: &Path, pane: &str) -> Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    let message = format!(
        "{}\n",
        serde_json::json!({
            "id": "anix-ide-focus",
            "method": "pane.focus",
            "params": { "pane_id": pane },
        })
    );
    stream.write_all(message.as_bytes())?;
    let mut reply = [0u8; 4096];
    let _ = stream.read(&mut reply)?;
    Ok(())
}

fn runtime_dir() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn plugins(ui: &Ui) -> Result<u8> {
    let cwd = env::current_dir()?;
    let root = config::find_root(&cwd).context("run this from the anix checkout")?;
    let plugin = root.join("pkgs/responsive-sidebar");
    if !plugin.is_dir() {
        bail!("plugin directory not found: {}", plugin.display());
    }
    let herdr = herdr_bin()?;

    ui.step(&format!("herdr plugin link {}", plugin.display()));
    let ran = ui.run(&herdr, &["plugin", "link", &plugin.display().to_string()])?;
    if !ran.ok() {
        return Ok(1);
    }
    println!(
        "\nherdr-bar, herdr-sidebar, and ttt.editor are linked by Home Manager.\n\
         Run anix rebuild to apply them."
    );
    ui.step("herdr plugin list");
    let ran = ui.run(&herdr, &["plugin", "list"])?;
    Ok(if ran.ok() { 0 } else { 1 })
}

#[derive(Debug, Args)]
pub struct TttArgs {
    #[command(subcommand)]
    pub command: TttCommand,
}

#[derive(Debug, Subcommand)]
pub enum TttCommand {
    /// Open a file in VS Code on the Mac over the code tunnel.
    Handoff(HandoffArgs),
}

#[derive(Debug, Args)]
pub struct HandoffArgs {
    /// Editor to open. Only vscode is supported.
    pub target: String,
    /// File to open. Must be under the shared project root.
    pub path: String,
    /// Line to place the cursor on.
    pub line: Option<u32>,
    /// Column to place the cursor on.
    pub col: Option<u32>,
}

const REMOTE_HANDOFF: &str = r#"set -euo pipefail
p=$1
case $p in
  "$REMOTE_ROOT"/*) ;;
  *) echo "ttt-handoff: path outside $REMOTE_ROOT" >&2; exit 3 ;;
esac
cli="/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"
if [ ! -x "$cli" ]; then
  echo "ttt-handoff: VS Code is not installed on amac at $cli" >&2
  exit 4
fi
exec "$cli" --reuse-window --remote tunnel+anix \
  --folder-uri "vscode-remote://tunnel+anix$REMOTE_ROOT" --goto "$p"
"#;

pub fn run_ttt(ui: &Ui, args: TttArgs) -> Result<u8> {
    match args.command {
        TttCommand::Handoff(args) => handoff(ui, args),
    }
}

fn handoff(ui: &Ui, args: HandoffArgs) -> Result<u8> {
    if args.target != "vscode" {
        ui.fail("usage: anix ttt handoff vscode <path> [line] [col]");
        return Ok(2);
    }
    let line = args.line.unwrap_or(1).max(1);
    let col = args.col.unwrap_or(1).max(1);

    let cwd = env::current_dir()?;
    let loaded = config::load_from(&config::find_root(&cwd).unwrap_or(cwd));
    let config = loaded.config;
    let remote_root = env::var("ANIX_SRC_ROOT")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            let projects = env::var("ANIX_PROJECTS_DIR").unwrap_or_else(|_| config.projects_dir.clone());
            if projects.starts_with('/') {
                projects
            } else {
                format!("{}/{projects}", env::var("HOME").unwrap_or_default())
            }
        });
    let host = env::var("ANIX_MAC_HOST").unwrap_or_else(|_| config.mac_host.clone());
    let user = env::var("ANIX_MAC_USER").unwrap_or_else(|_| config.amac.clone());
    let remote_home =
        env::var("ANIX_MAC_HOME").unwrap_or_else(|_| format!("/Users/{user}"));

    let path = PathBuf::from(&args.path);
    if args.path.contains('\n') || args.path.contains('\r') {
        ui.fail("ttt-handoff: invalid path");
        return Ok(2);
    }
    let absolute = if path.is_absolute() {
        path
    } else {
        env::current_dir()?.join(path)
    };
    let resolved = normalize(&absolute);
    let root = normalize(Path::new(&remote_root));
    if !resolved.starts_with(&root) {
        ui.fail(&format!("ttt-handoff: path outside {}", root.display()));
        return Ok(2);
    }
    if !resolved.is_file() {
        ui.fail(&format!("ttt-handoff: file not found: {}", resolved.display()));
        return Ok(1);
    }
    if !code_tunnel_active() {
        ui.fail("ttt-handoff: code-tunnel is not running; start it with: sudo systemctl start code-tunnel");
        return Ok(1);
    }

    if ui.dry_run {
        ui.info(&format!(
            "would open {}:{}:{} on {user}@{host}",
            resolved.display(),
            line,
            col
        ));
        return Ok(0);
    }

    let position = format!("{}:{line}:{col}", resolved.display());
    let command = format!(
        "REMOTE_ROOT={} REMOTE_HOME={} bash -s -- {}",
        shell_quote(&remote_root),
        shell_quote(&remote_home),
        shell_quote(&position)
    );
    let key = secrets::builder_key()?;
    if !key.is_file() {
        ui.warn(&format!(
            "ttt-handoff: the builder key {} is missing; ssh will be refused",
            key.display()
        ));
    }
    let remote = Remote::with_key(ui, &host, &user, Some(key))?;
    let ran = remote.key_run_stdin(&command, REMOTE_HANDOFF.as_bytes())?;
    match ran.code() {
        Some(0) => Ok(0),
        Some(255) => {
            ui.fail(&format!(
                "ttt-handoff: ssh to {user}@{host} failed; check the host and your key"
            ));
            Ok(1)
        }
        Some(code) => Ok(code.clamp(1, 255) as u8),
        None => Ok(1),
    }
}

fn code_tunnel_active() -> bool {
    proc::run("systemctl", &["is-active", "--quiet", "code-tunnel"], Mode::Capture)
        .map(|output| output.success())
        .unwrap_or(false)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn shell_quote(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._-/:+,@%^".contains(c))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_collapses_dot_dot_without_touching_the_disk() {
        assert_eq!(normalize(Path::new("/home/x/src/../etc")), PathBuf::from("/home/x/etc"));
        assert_eq!(normalize(Path::new("/home/x/./src")), PathBuf::from("/home/x/src"));
    }

    #[test]
    fn shell_words_are_quoted_only_when_needed() {
        assert_eq!(shell_quote("/Users/winona/src"), "/Users/winona/src");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
