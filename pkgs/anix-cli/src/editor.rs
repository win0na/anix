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
    /// Open or focus ttt below the focused pane.
    Ttt,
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
    /// Open or focus ttt below the focused pane.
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
        HerdrCommand::Ttt => ttt_open(ui),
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
        Action::Ttt => return ttt_open(ui),
    };
    Ok(if ran.ok() { 0 } else { 1 })
}

struct PaneContext {
    agent: String,
    workspace: String,
    tab_id: String,
    cwd: String,
}

fn pane_state(ui: &Ui, herdr: &str, pane: Option<&str>) -> Result<(PaneContext, Vec<Value>)> {
    let state = ui.capture(herdr, &["pane", "list"])?;
    if !state.success() {
        bail!("herdr pane list failed: {}", state.stderr.trim());
    }
    let state: Value =
        serde_json::from_str(&state.stdout).context("could not parse herdr panes")?;
    let panes = state
        .pointer("/result/panes")
        .and_then(Value::as_array)
        .context("herdr pane list has no panes")?
        .clone();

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
        .context("the pane has no workspace")?
        .to_string();
    let tab_id = current
        .get("tab_id")
        .and_then(Value::as_str)
        .context("the pane has no tab")?
        .to_string();
    let cwd = current
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty() && *cwd != "null")
        .map(str::to_string)
        .unwrap_or_else(|| env::current_dir().unwrap_or_default().display().to_string());

    Ok((
        PaneContext {
            agent,
            workspace,
            tab_id,
            cwd,
        },
        panes,
    ))
}

fn find_ttt_pane(panes: &[Value], workspace: &str) -> Option<String> {
    panes.iter().find_map(|pane| {
        let in_workspace = pane.get("workspace_id").and_then(Value::as_str) == Some(workspace);
        let token = pane
            .get("tokens")
            .and_then(|tokens| tokens.get("hs-ttt-workspace"))
            .and_then(Value::as_str)
            == Some(workspace);
        if in_workspace && token {
            pane.get("pane_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        } else {
            None
        }
    })
}

fn open_ttt_split(ui: &Ui, herdr: &str, ctx: &PaneContext, focus: bool) -> Result<String> {
    if !nix::on_path("ttt") {
        bail!("ttt is not on PATH");
    }
    let tmpdir = runtime_dir().join(format!("herdr-ttt-{}", ctx.workspace));
    let mut split_args = vec![
        "pane".to_string(),
        "split".to_string(),
        ctx.agent.clone(),
        "--direction".to_string(),
        "down".to_string(),
        "--ratio".to_string(),
        "0.65".to_string(),
        "--cwd".to_string(),
        ctx.cwd.clone(),
        "--env".to_string(),
        format!("TMPDIR={}", tmpdir.display()),
        "--right-click".to_string(),
        "pane".to_string(),
    ];
    split_args.push(if focus { "--focus" } else { "--no-focus" }.to_string());

    if ui.dry_run {
        ui.would(&format!("prepare {}", tmpdir.display()));
        ui.would(&format!("run: {}", ui.command(herdr, &split_args)));
        return Ok(String::new());
    }

    fs::create_dir_all(&tmpdir)?;
    fs::set_permissions(&tmpdir, fs::Permissions::from_mode(0o700))?;
    let split = ui.capture(herdr, &split_args)?;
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
    let ran = ui.run(herdr, &["pane", "run", &new_pane, "ttt"])?;
    if !ran.ok() {
        bail!("could not start ttt in the new pane");
    }
    ui.run(
        herdr,
        &[
            "pane",
            "report-metadata",
            &new_pane,
            "--source",
            "herdr-sidebar-ttt",
            "--token",
            &format!("hs-ttt-workspace={}", ctx.workspace),
            "--token",
            &format!("hs-ttt-tmpdir={}", tmpdir.display()),
        ],
    )?;
    Ok(new_pane)
}

fn focus_pane(ui: &Ui, herdr: &str, ctx: &PaneContext, _pane: &str) -> Result<()> {
    // The token-marked ttt is the pane directly below its agent.
    let _ = ui.run(
        herdr,
        &[
            "pane",
            "focus",
            "--pane",
            &ctx.agent,
            "--direction",
            "down",
        ],
    );
    Ok(())
}

fn focus_agent(ui: &Ui, herdr: &str, ctx: &PaneContext) -> Result<()> {
    // `show-explorer` focuses the sidebar. Focus it by ID if it is visible,
    // then move right to the agent; `pane focus` only takes a direction.
    let state = ui.capture(herdr, &["pane", "list"])?;
    if state.success() {
        if let Ok(state) = serde_json::from_str::<Value>(&state.stdout) {
            let sidebar = state
                .pointer("/result/panes")
                .and_then(Value::as_array)
                .and_then(|panes| {
                    panes.iter().find(|pane| {
                        pane.get("workspace_id").and_then(Value::as_str)
                            == Some(ctx.workspace.as_str())
                            && pane.get("tab_id").and_then(Value::as_str)
                                == Some(ctx.tab_id.as_str())
                            && pane
                                .get("tokens")
                                .and_then(|tokens| tokens.get("herdr-sidebar-explorer"))
                                .is_some()
                    })
                });
            if let Some(id) = sidebar
                .and_then(|pane| pane.get("pane_id"))
                .and_then(Value::as_str)
            {
                let _ = ui.run(
                    herdr,
                    &["pane", "focus", "--pane", id, "--direction", "right"],
                );
            }
        }
    }
    Ok(())
}

fn ide(ui: &Ui, pane: Option<&str>) -> Result<u8> {
    let herdr = herdr_bin()?;
    let (ctx, panes) = pane_state(ui, &herdr, pane)?;
    if find_ttt_pane(&panes, &ctx.workspace).is_none() {
        open_ttt_split(ui, &herdr, &ctx, false)?;
    }
    let _ = ui.run(
        &herdr,
        &["plugin", "action", "invoke", "herdr-sidebar.show-explorer"],
    );
    focus_agent(ui, &herdr, &ctx)?;
    Ok(0)
}

fn ttt_open(ui: &Ui) -> Result<u8> {
    let herdr = herdr_bin()?;
    let (ctx, panes) = pane_state(ui, &herdr, None)?;
    if let Some(ttt) = find_ttt_pane(&panes, &ctx.workspace) {
        focus_pane(ui, &herdr, &ctx, &ttt)?;
        return Ok(0);
    }
    open_ttt_split(ui, &herdr, &ctx, true)?;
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
    /// Open a file in the running ttt editor.
    Open(OpenArgs),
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

#[derive(Debug, Args)]
pub struct OpenArgs {
    /// File to open, optionally as PATH:LINE[:COL].
    pub path: String,
    /// Start a separate editor even when reuseWindow is enabled.
    #[arg(long)]
    pub new_window: bool,
    /// Extra arguments passed to ttt after the path.
    #[arg(last = true)]
    pub extra: Vec<String>,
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
        TttCommand::Open(args) => open(ui, args),
    }
}

fn ttt_bin() -> Result<String> {
    if nix::on_path("ttt") {
        return Ok("ttt".to_string());
    }
    bail!("ttt is not on PATH")
}

/// The arguments for `ttt`: the window flag, then the path exactly as given,
/// then the arguments after `--`.
fn open_args(args: &OpenArgs) -> Vec<String> {
    let mut tail = Vec::with_capacity(args.extra.len() + 2);
    if args.new_window {
        tail.push("--new-window".to_string());
    }
    tail.push(args.path.clone());
    tail.extend(args.extra.iter().cloned());
    tail
}

/// The last 8 hex digits of a Rex ID. A session and its window are UUIDv7 and
/// share the timestamp prefix, so the random tail keeps the pair distinct.
fn path_token(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let start = chars
        .iter()
        .rposition(|c| !c.is_ascii_hexdigit())
        .map_or(0, |index| index + 1);
    if chars.len() - start >= 8 {
        return chars[chars.len() - 8..].iter().collect();
    }
    // Not a UUID this scheme knows. Keep both ends so two values cannot
    // collapse to the same token just because they share a prefix.
    let clean: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if clean.is_empty() {
        return "anonanon".to_string();
    }
    let head: String = clean.chars().take(4).collect();
    let tail: String = clean
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}{tail}")
}

/// The cache directory a Rex window's ttt pane uses for its forward socket.
/// Mirrors `M.runtime_dir` in `hosts/anix/rex-ttt-lib.lua`.
fn runtime_dir_for(cache: &Path, session: &str, window: &str) -> PathBuf {
    cache
        .join("anix")
        .join("ttt")
        .join(format!("{}-{}", path_token(session), path_token(window)))
}

/// `$HOME/.cache`, or none when HOME is unset. `XDG_CACHE_HOME` is
/// deliberately ignored: the Rex ttt plugin's fs.read grant is pinned to
/// `$HOME/.cache`, so any other root would name a directory the plugin cannot
/// read.
fn cache_home() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".cache"))
}

/// Whether `value` holds `block` anywhere in its `block_id` fields: a
/// window's block list, a layer's, or a layout node.
fn has_block(value: &Value, block: &str) -> bool {
    match value {
        Value::Object(fields) => {
            if fields.get("block_id").and_then(Value::as_str) == Some(block) {
                return true;
            }
            fields.values().any(|child| has_block(child, block))
        }
        Value::Array(items) => items.iter().any(|item| has_block(item, block)),
        _ => false,
    }
}

/// The window holding `block`, from a `session.view` document.
fn view_window(view: &Value, block: &str) -> Option<String> {
    if let Some(windows) = view.get("windows").and_then(Value::as_array) {
        for window in windows {
            if has_block(window, block) {
                if let Some(id) = window.get("window_id").and_then(Value::as_str) {
                    return Some(id.to_string());
                }
            }
        }
    }
    // Some payloads carry a flat block list instead of windows.
    if let Some(blocks) = view.get("blocks").and_then(Value::as_array) {
        for candidate in blocks {
            if candidate.get("block_id").and_then(Value::as_str) == Some(block) {
                if let Some(id) = candidate.get("window_id").and_then(Value::as_str) {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

/// Ask the running server for its session view. Any failure is silent; the
/// caller falls back to inheriting the current environment.
fn rex_session_view(session: &str) -> Option<Value> {
    let rex = crate::rex::bin().ok()?;
    let target = crate::rex::server_target();
    let args = [
        "-S",
        target.as_str(),
        "--autostart=false",
        "api",
        "call",
        "session.view",
        "-s",
        session,
    ];
    let output = proc::run_with(&rex, &args, Mode::Capture, &crate::rex::REX_ENV).ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_str(output.stdout.trim()).ok()
}

/// The session and window holding `block`. `REX_SESSION` and its view lookup
/// win; otherwise the server's whoami names both ids directly, which is how a
/// fresh Rex pane is resolved because it exports no session variable.
fn pane_ids(
    env_session: Option<&str>,
    block: &str,
    whoami: impl FnOnce() -> Option<crate::rex::Whoami>,
    view: impl FnOnce(&str) -> Option<Value>,
) -> (Option<String>, Option<String>) {
    let env_session = env_session
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let whoami = if env_session.is_none() {
        whoami()
    } else {
        None
    };
    let session = env_session.or_else(|| whoami.as_ref().and_then(|who| who.session.clone()));
    let window = whoami
        .as_ref()
        .and_then(|who| who.window.clone())
        .or_else(|| {
            let session = session.as_deref()?;
            view(session).and_then(|document| view_window(&document, block))
        });
    (session, window)
}

/// The focused Rex block and the session and window that hold it. Everything
/// is absent outside Rex, where REX_BLOCK is unset. A macOS Rex pane does set
/// REX_BLOCK, but the app exports no REX_SERVER and runs no local server
/// socket, and the per-window TMPDIR scheme is Linux-only, so there is nothing
/// to resolve there either.
fn rex_pane(platform: Platform) -> (Option<String>, Option<String>, Option<String>) {
    if platform == Platform::Macos {
        return (None, None, None);
    }
    let block = env::var("REX_BLOCK")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let Some(block) = block else {
        return (None, None, None);
    };
    let env_session = env::var("REX_SESSION").ok();
    let (session, window) = pane_ids(
        env_session.as_deref(),
        &block,
        crate::rex::whoami,
        rex_session_view,
    );
    (Some(block), session, window)
}

/// The directory ttt binds its per-user forward sockets under.
fn ttt_socket_dir(tmpdir: &Path, uid: u32) -> PathBuf {
    tmpdir.join(format!("ttt-{uid}"))
}

/// Whether a live ttt is listening in `dir`. A socket file left behind by a
/// ttt that exited still passes a stat check, so every candidate must accept a
/// real connect; a refused or missing socket counts as stale.
fn live_ttt_socket(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_name().to_string_lossy().ends_with(".sock")
            && UnixStream::connect(entry.path()).is_ok()
    })
}

/// What `ttt open` does with the editor once the pane is known.
#[derive(Debug, PartialEq, Eq)]
enum OpenAction {
    /// Reuse the running ttt through this window's TMPDIR.
    Forward(PathBuf),
    /// Start ttt with the caller's environment.
    Inherit,
    /// Inside Rex with no running ttt: do not spawn a second editor.
    Refuse,
}

/// The ttt forwarding rules of a platform. Passed into the pure resolver so
/// both branches are exercised wherever the tests run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    /// Rex forwards through the window TMPDIR, or refuses when no ttt listens.
    Linux,
    /// Everything runs with the inherited environment; ttt's own reuseWindow
    /// forwards when an editor is already running.
    Macos,
}

/// The platform this binary was built for.
#[cfg(target_os = "macos")]
const PLATFORM: Platform = Platform::Macos;
#[cfg(not(target_os = "macos"))]
const PLATFORM: Platform = Platform::Linux;

/// Decide how `ttt open` starts. On macOS the only sensible path is the
/// inherited environment: Rex panes have no server socket and no per-window
/// TMPDIR, so ttt's own reuseWindow does the forwarding. On Linux inside Rex
/// the window's runtime directory is only useful when a ttt socket is already
/// live there: running plain `ttt` would start another editor in the caller's
/// pane, and a `/tmp` fallback could forward into another window's editor with
/// no feedback. Outside Rex there is no window TMPDIR to reuse, so it keeps
/// the inherited environment.
fn open_action(
    platform: Platform,
    new_window: bool,
    block: Option<&str>,
    session: Option<&str>,
    window: Option<&str>,
    cache: Option<&Path>,
    uid: u32,
    has_socket: impl Fn(&Path) -> bool,
) -> Result<OpenAction, &'static str> {
    match platform {
        Platform::Macos => return Ok(OpenAction::Inherit),
        Platform::Linux => {}
    }
    if new_window {
        return Ok(OpenAction::Inherit);
    }
    if block
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none()
    {
        return Ok(OpenAction::Inherit);
    }
    // The window's runtime path is derived from `$HOME/.cache`; without HOME
    // there is nothing to derive, which is a configuration error rather than a
    // missing ttt.
    let Some(cache) = cache else {
        return Err(NO_TTT_RUNTIME_PATH);
    };
    let session = session.map(str::trim).filter(|value| !value.is_empty());
    let window = window.map(str::trim).filter(|value| !value.is_empty());
    let (Some(session), Some(window)) = (session, window) else {
        return Ok(OpenAction::Refuse);
    };
    let tmpdir = runtime_dir_for(cache, session, window);
    if has_socket(&ttt_socket_dir(&tmpdir, uid)) {
        return Ok(OpenAction::Forward(tmpdir));
    }
    Ok(OpenAction::Refuse)
}

const NO_TTT_IN_REX_WINDOW: &str =
    "anix: no running ttt in this Rex window; rerun with --new-window to start one";
const NO_TTT_RUNTIME_PATH: &str =
    "anix: no home directory to derive the ttt runtime path from";

fn open(ui: &Ui, args: OpenArgs) -> Result<u8> {
    if args.path.is_empty() || args.path.contains('\n') || args.path.contains('\r') {
        ui.fail("ttt-open: invalid path");
        return Ok(2);
    }
    let ttt = match ttt_bin() {
        Ok(ttt) => ttt,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(1);
        }
    };
    // A dry run never probes the pane or the filesystem; it shows the command
    // it would run with the environment it would inherit.
    let (block, session, window) = if args.new_window || ui.dry_run {
        (None, None, None)
    } else {
        rex_pane(PLATFORM)
    };
    let uid = if block.is_some() && !args.new_window {
        crate::install::current_uid()
    } else {
        0
    };
    let action = match open_action(
        PLATFORM,
        args.new_window,
        block.as_deref(),
        session.as_deref(),
        window.as_deref(),
        cache_home().as_deref(),
        uid,
        live_ttt_socket,
    ) {
        Ok(action) => action,
        Err(message) => {
            eprintln!("{message}");
            return Ok(1);
        }
    };
    let ran = match action {
        OpenAction::Forward(dir) => {
            let dir = dir.display().to_string();
            ui.run_env(&ttt, &open_args(&args), &[("TMPDIR", dir.as_str())])?
        }
        OpenAction::Inherit => ui.run(&ttt, &open_args(&args))?,
        OpenAction::Refuse => {
            eprintln!("{NO_TTT_IN_REX_WINDOW}");
            return Ok(1);
        }
    };
    Ok(if ran.ok() { 0 } else { 1 })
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
        ui.would(&format!(
            "open {}:{}:{} on {user}@{host}",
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

    fn parse_ttt_open(argv: &[&str]) -> OpenArgs {
        use clap::Parser as _;
        let cli = crate::cli::Cli::try_parse_from(argv).expect("the arguments parse");
        let crate::cli::Command::Ttt(args) = cli.command else {
            panic!("not anix ttt");
        };
        let TttCommand::Open(args) = args.command else {
            panic!("not anix ttt open");
        };
        args
    }

    /// The environment tests mutate process-wide variables, so they take turns.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Restores an environment variable when the test ends, even on panic.
    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = env::var_os(key);
            env::set_var(key, value);
            Self { key, previous }
        }

        fn unset(key: &'static str) -> Self {
            let previous = env::var_os(key);
            env::remove_var(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => env::set_var(self.key, value),
                None => env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn find_ttt_pane_selects_the_workspace_token() {
        let panes = vec![
            serde_json::json!({
                "pane_id": "w3:p1",
                "workspace_id": "w3",
                "tokens": {"herdr-sidebar-explorer": "1"}
            }),
            serde_json::json!({
                "pane_id": "w4:p2",
                "workspace_id": "w4",
                "tokens": {"hs-ttt-workspace": "w4"}
            }),
            serde_json::json!({
                "pane_id": "w3:p16",
                "workspace_id": "w3",
                "tokens": {"hs-ttt-workspace": "w3", "hs-ttt-tmpdir": "/run/rex/herdr-ttt-w3"}
            }),
        ];
        assert_eq!(find_ttt_pane(&panes, "w3").as_deref(), Some("w3:p16"));
        assert_eq!(find_ttt_pane(&panes, "w4").as_deref(), Some("w4:p2"));
        assert_eq!(find_ttt_pane(&panes, "w5"), None);
    }

    #[test]
    fn ttt_open_keeps_the_path_as_given() {
        let args = parse_ttt_open(&["anix", "ttt", "open", "src/main.rs:12:4"]);
        assert_eq!(args.path, "src/main.rs:12:4");
        assert!(!args.new_window);
        assert!(args.extra.is_empty());
        assert_eq!(open_args(&args), vec!["src/main.rs:12:4"]);
    }

    #[test]
    fn ttt_open_puts_new_window_before_the_path_and_extras_after() {
        let args = parse_ttt_open(&[
            "anix",
            "ttt",
            "open",
            "--new-window",
            "notes.md",
            "--",
            "--config",
            "ttt.json",
        ]);
        assert_eq!(
            open_args(&args),
            vec!["--new-window", "notes.md", "--config", "ttt.json"]
        );
    }

    #[test]
    fn ttt_open_rejects_a_multiline_path() {
        let ui = Ui::new(false, true);
        let args = OpenArgs {
            path: "notes.md\nnew".to_string(),
            new_window: false,
            extra: Vec::new(),
        };
        assert_eq!(open(&ui, args).unwrap(), 2);
    }

    #[test]
    fn runtime_tokens_use_the_random_tail_of_uuid_ids() {
        let session = "session:0198c7e2-1111-7000-8000-12345678abcd";
        let window = "window:0198c7e2-1111-7000-8000-12345678abce";
        assert_eq!(path_token(session), "5678abcd");
        assert_eq!(path_token(window), "5678abce");
        assert_eq!(
            runtime_dir_for(Path::new("/cache"), session, window),
            PathBuf::from("/cache/anix/ttt/5678abcd-5678abce")
        );
    }

    #[test]
    fn runtime_tokens_keep_non_uuid_ids_from_colliding() {
        assert_eq!(path_token("block:test"), "bloctest");
        assert_eq!(path_token("!!"), "anonanon");
        assert_ne!(path_token("session:alpha"), path_token("session:alpine"));
        assert_eq!(
            runtime_dir_for(Path::new("/cache"), "session:alpha", "window:beta"),
            PathBuf::from("/cache/anix/ttt/sesslpha-windbeta")
        );
    }

    #[test]
    fn session_view_finds_the_window_with_the_block() {
        let view = serde_json::json!({
            "windows": [
                {
                    "window_id": "window:0198c7e2-1111-7000-8000-aaaaaaaaaaaa",
                    "layers": [{
                        "kind": "tiled",
                        "blocks": [{
                            "block_id": "block:0198c7e2-1111-7000-8000-bbbbbbbbbbbb"
                        }]
                    }]
                },
                {
                    "window_id": "window:0198c7e2-1111-7000-8000-cccccccccccc",
                    "layers": [{
                        "kind": "tiled",
                        "blocks": [{
                            "block_id": "block:0198c7e2-1111-7000-8000-dddddddddddd"
                        }]
                    }]
                }
            ]
        });
        assert_eq!(
            view_window(&view, "block:0198c7e2-1111-7000-8000-dddddddddddd").as_deref(),
            Some("window:0198c7e2-1111-7000-8000-cccccccccccc")
        );
        assert_eq!(view_window(&view, "block:missing"), None);
    }

    #[test]
    fn session_view_reads_the_layout_tree_and_a_flat_block_list() {
        let layout = serde_json::json!({
            "windows": [{
                "window_id": "window:1",
                "layers": [{
                    "layout": {
                        "split": {
                            "before": { "block_id": "block:x" },
                            "after": { "block_id": "block:y" }
                        }
                    }
                }]
            }]
        });
        assert_eq!(
            view_window(&layout, "block:y").as_deref(),
            Some("window:1")
        );
        let flat = serde_json::json!({
            "blocks": [
                { "block_id": "block:x", "window_id": "window:2" }
            ]
        });
        assert_eq!(
            view_window(&flat, "block:x").as_deref(),
            Some("window:2")
        );
    }

    #[test]
    fn pane_ids_use_whoami_for_a_fresh_rex_pane() {
        let who = crate::rex::Whoami {
            session: Some("session:who".to_string()),
            window: Some("window:who".to_string()),
        };
        let (session, window) = pane_ids(None, "block:1", || Some(who.clone()), |_| {
            panic!("whoami already names the window")
        });
        assert_eq!(session.as_deref(), Some("session:who"));
        assert_eq!(window.as_deref(), Some("window:who"));
    }

    #[test]
    fn pane_ids_keep_the_environment_session_and_look_up_its_window() {
        let view = serde_json::json!({
            "windows": [{
                "window_id": "window:env",
                "blocks": [{ "block_id": "block:1" }]
            }]
        });
        let (session, window) = pane_ids(
            Some(" session:env "),
            "block:1",
            || panic!("the environment names the session"),
            |session| {
                assert_eq!(session, "session:env");
                Some(view)
            },
        );
        assert_eq!(session.as_deref(), Some("session:env"));
        assert_eq!(window.as_deref(), Some("window:env"));
    }

    #[test]
    fn pane_ids_are_empty_when_whoami_and_the_view_fail() {
        let (session, window) = pane_ids(None, "block:1", || None, |_| None);
        assert_eq!(session, None);
        assert_eq!(window, None);
    }

    #[test]
    fn ttt_open_forwards_only_to_a_socket_in_a_rex_window() {
        let cache = Path::new("/cache");
        let session = "session:0198c7e2-1111-7000-8000-12345678abcd";
        let window = "window:0198c7e2-1111-7000-8000-12345678abce";
        let dir = PathBuf::from("/cache/anix/ttt/5678abcd-5678abce");
        let socket_dir = dir.join("ttt-1000");

        let cases: Vec<(
            bool,
            Option<&str>,
            Option<&str>,
            Option<&str>,
            Option<&Path>,
            bool,
            OpenAction,
        )> = vec![
            (
                true,
                Some("block:1"),
                Some(session),
                Some(window),
                Some(cache),
                true,
                OpenAction::Inherit,
            ),
            (
                false,
                None,
                Some(session),
                Some(window),
                Some(cache),
                true,
                OpenAction::Inherit,
            ),
            (
                false,
                Some("block:1"),
                Some(session),
                Some(window),
                Some(cache),
                true,
                OpenAction::Forward(dir.clone()),
            ),
            (
                false,
                Some("block:1"),
                Some(session),
                Some(window),
                Some(cache),
                false,
                OpenAction::Refuse,
            ),
            (
                false,
                Some("block:1"),
                None,
                Some(window),
                Some(cache),
                true,
                OpenAction::Refuse,
            ),
            (
                false,
                Some("block:1"),
                Some(session),
                None,
                Some(cache),
                true,
                OpenAction::Refuse,
            ),
        ];
        for (new_window, block, session, window, cache, socket, want) in cases {
            let expected = socket_dir.clone();
            let got = open_action(
                Platform::Linux,
                new_window,
                block,
                session,
                window,
                cache,
                1000,
                |path| socket && path == expected,
            )
            .unwrap();
            assert_eq!(
                got, want,
                "new_window={new_window} block={block:?} socket={socket}"
            );
        }
    }

    #[test]
    fn ttt_open_does_not_use_a_socket_only_in_the_default_tmpdir() {
        // A hand-started ttt in the pane leaves its socket in the shared
        // /tmp/ttt-<uid>; forwarding there could land in another window with no
        // feedback, so only the derived per-window directory may be used.
        let action = open_action(
            Platform::Linux,
            false,
            Some("block:1"),
            Some("session:1"),
            Some("window:1"),
            Some(Path::new("/cache")),
            1000,
            |dir| dir == Path::new("/tmp/ttt-1000"),
        )
        .unwrap();
        assert_eq!(action, OpenAction::Refuse);
    }

    #[test]
    fn ttt_open_without_a_home_directory_names_the_runtime_path_problem() {
        let error = open_action(
            Platform::Linux,
            false,
            Some("block:1"),
            Some("session:1"),
            Some("window:1"),
            None,
            1000,
            |_| panic!("there is no runtime path to probe"),
        )
        .unwrap_err();
        assert_eq!(error, NO_TTT_RUNTIME_PATH);
        assert_eq!(
            NO_TTT_RUNTIME_PATH,
            "anix: no home directory to derive the ttt runtime path from"
        );
    }

    #[test]
    fn cache_root_is_home_dot_cache_even_when_xdg_cache_home_is_set() {
        let _lock = env_lock();
        let _home = EnvGuard::set("HOME", "/home/rex");
        let _xdg = EnvGuard::set("XDG_CACHE_HOME", "/var/cache/rex");
        let cache = cache_home().expect("HOME names the cache root");
        assert_eq!(cache, PathBuf::from("/home/rex/.cache"));
        assert_eq!(
            runtime_dir_for(
                &cache,
                "session:0198c7e2-1111-7000-8000-12345678abcd",
                "window:0198c7e2-1111-7000-8000-12345678abce",
            ),
            PathBuf::from("/home/rex/.cache/anix/ttt/5678abcd-5678abce")
        );
    }

    #[test]
    fn cache_root_is_missing_without_home_even_when_xdg_cache_home_is_set() {
        let _lock = env_lock();
        let _home = EnvGuard::unset("HOME");
        let _xdg = EnvGuard::set("XDG_CACHE_HOME", "/var/cache/rex");
        assert_eq!(cache_home(), None);
        let error = open_action(
            Platform::Linux,
            false,
            Some("block:1"),
            Some("session:1"),
            Some("window:1"),
            cache_home().as_deref(),
            1000,
            |_| panic!("there is no runtime path to probe"),
        )
        .unwrap_err();
        assert_eq!(error, NO_TTT_RUNTIME_PATH);
    }

    #[test]
    fn a_stale_ttt_socket_file_is_not_live() {
        let dir = env::temp_dir().join(format!(
            "anix-ttt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ttt-test.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(live_ttt_socket(&dir));
        drop(listener);
        // The socket file remains, but nothing accepts a connection.
        assert!(path.exists());
        assert!(!live_ttt_socket(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ttt_open_refuses_a_rex_window_without_a_socket_and_names_the_escape() {
        assert_eq!(
            NO_TTT_IN_REX_WINDOW,
            "anix: no running ttt in this Rex window; rerun with --new-window to start one"
        );
        let action = open_action(
            Platform::Linux,
            false,
            Some("block:1"),
            Some("session:1"),
            Some("window:1"),
            Some(Path::new("/cache")),
            1000,
            |_| false,
        )
        .unwrap();
        assert_eq!(action, OpenAction::Refuse);
    }

    #[test]
    fn ttt_open_on_macos_inherits_without_probing_the_pane_or_the_socket() {
        let cache = Path::new("/cache");
        for new_window in [false, true] {
            let action = open_action(
                Platform::Macos,
                new_window,
                Some("block:1"),
                Some("session:1"),
                Some("window:1"),
                Some(cache),
                1000,
                |_| panic!("macOS has no Rex ttt socket to probe"),
            )
            .unwrap();
            assert_eq!(action, OpenAction::Inherit, "new_window={new_window}");
        }
        // No cache home is not an error on macOS: the inherited environment is
        // all the plain path needs.
        let action = open_action(
            Platform::Macos,
            false,
            Some("block:1"),
            Some("session:1"),
            Some("window:1"),
            None,
            1000,
            |_| panic!("macOS has no Rex ttt socket to probe"),
        )
        .unwrap();
        assert_eq!(action, OpenAction::Inherit);
    }

    #[test]
    fn rex_pane_is_empty_on_macos_without_looking_up_the_window() {
        assert_eq!(rex_pane(Platform::Macos), (None, None, None));
    }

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
