use std::env;
use std::fs;
use std::io::IsTerminal;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use serde_json::json;

use crate::checkout;
use crate::config::Config;
use crate::nix;
use crate::proc::{self, Mode};
use crate::secrets::Secrets;
use crate::ui::{quote, Ui};

pub fn hooks(root: &Path) -> Result<()> {
    let output = proc::run(
        "git",
        &[
            "-C",
            &root.display().to_string(),
            "config",
            "core.hooksPath",
            ".githooks",
        ],
        Mode::Capture,
    )?;
    if !output.success() {
        bail!("could not install the git hooks");
    }
    Ok(())
}

pub fn rebuild(
    ui: &Ui,
    root: &Path,
    host: Option<&str>,
    update: bool,
    cfg: &Config,
) -> Result<u8> {
    let host = host.unwrap_or(if env::consts::OS == "macos" {
        "amac"
    } else {
        "anix"
    });
    // The flake imports the sops module only when the file exists, so a
    // missing file switches the host without secrets and without an error.
    // `anix install` lets the user decline secret creation, so this warns
    // rather than fails: a hard error would leave that user able to install
    // but unable to rebuild afterwards.
    let secrets = root.join("local/secrets/secrets.yaml");
    let secrets_len = secrets.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    if secrets_len == 0 && root.join(crate::config::CONFIG_RELATIVE).exists() {
        ui.warn(&format!(
            "{} is missing or empty; the switch will omit sops (mac-builder key, auto-login). Run anix install to create it.",
            secrets.display()
        ));
    }
    let nix = nix::Nix::new(ui, root, if host == "amac" { "amac" } else { "anix" });

    match host {
        "anix" => {
            // A Mac can drive the Linux host remotely. The Mac checkout is
            // synced first (minus host-local state), then the switch runs on
            // anix itself; no Linux builder is needed.
            if env::consts::OS == "macos" {
                if update {
                    update_lock(ui, root)?;
                }
                if ui.dry_run {
                    ui.would(&format!("sync the checkout to {}", ANIX_HOST));
                    ui.would("run sudo nixos-rebuild switch on anix");
                    rebuild_json(ui, "anix", true, true, "would rebuild anix");
                    ui.summary("would rebuild anix");
                    return Ok(0);
                }
                if !std::io::stdin().is_terminal() {
                    ui.hint(
                        "stdin is not a terminal: remote sudo needs cached credentials or NOPASSWD; run the switch once interactively",
                    );
                }
                let target = format!("{}@{}", cfg.anix, ANIX_HOST);
                ui.step(&format!("syncing the checkout to {}", ANIX_HOST));
                let tar = format!(
                    "tar -C {} --exclude=.git --exclude=node_modules --exclude=target --exclude='result*' --exclude=local -cf - .",
                    quote(&root.display().to_string())
                );
                let config_dir = checkout::remote_config_dir();
                let unpack = format!(
                    "set -e; mkdir -p \"{config_dir}\"; tar -xf - -C \"{config_dir}\""
                );
                let ssh = ui.command(
                    "ssh",
                    &[
                        "-o",
                        "BatchMode=yes",
                        "-o",
                        "StrictHostKeyChecking=accept-new",
                        "-o",
                        "ConnectTimeout=5",
                        "-p",
                        "4597",
                        target.as_str(),
                        unpack.as_str(),
                    ],
                );
                let ran = ui.run(
                    "bash",
                    &["-c", &format!("set -o pipefail; {tar} | {ssh}")],
                )?;
                if !ran.ok() {
                    bail!("could not sync the checkout to anix");
                }
                let script = remote_linux_rebuild_script(ui.json);
                ui.step(&format!("switching {}", ANIX_HOST));
                let ran = ui.run_narration(
                    "ssh",
                    &[
                        "-t",
                        "-o",
                        "BatchMode=yes",
                        "-o",
                        "StrictHostKeyChecking=accept-new",
                        "-o",
                        "ConnectTimeout=5",
                        "-p",
                        "4597",
                        target.as_str(),
                        script.as_str(),
                    ],
                    &[],
                )?;
                if !ran.ok() {
                    ui.fail("rebuild of anix failed");
                    if ui.json {
                        ui.hint(&format!(
                            "full log on {}: {}",
                            ANIX_HOST, REMOTE_REBUILD_LOG_HINT
                        ));
                    }
                    rebuild_json(ui, "anix", false, false, "rebuild of anix failed");
                    return Ok(1);
                }
                rebuild_json(ui, "anix", true, false, "rebuilt anix");
                ui.summary("rebuilt anix");
                return Ok(0);
            }
            if env::consts::OS != "linux" {
                bail!("anix is the NixOS-WSL host; rebuild it on Linux or from a Mac");
            }
            if !nix::on_path("nixos-rebuild") {
                bail!("nixos-rebuild is not on PATH (is this NixOS?)");
            }
            // Move every input to its latest revision before anything
            // switches. A failure aborts here, so a stale or broken lock
            // never reaches a switch.
            if update {
                update_lock(ui, root)?;
            }
            // `anix rebuild` is a switch too. Keep the host sops recipient
            // current before sops-nix activation, after every check that can
            // still abort and immediately before the switch.
            if !ui.dry_run {
                let secrets = crate::secrets::Secrets::new(&nix);
                crate::install::ensure_host_recipient(ui, &secrets)?;
            }
            // A rebuild is also a switch: rename Windows first, then repair
            // the Linux node's DNS label afterwards.
            let windows_named = crate::tailscale::prepare_host_switch(ui, root)?;
            let staged = if ui.dry_run {
                None
            } else {
                Some(stage_checkout(root)?)
            };
            let flake = match &staged {
                Some(staged) => staged.flake("anix"),
                None => format!("{}#anix", nix.flake()),
            };
            // `/tmp` is a tmpfs and a from-source build fills it, which
            // shows up as SIGBUS or EIO. `/var/lib/anix-build` and
            // `/var/lib/anix-tmp` are on the root disk, and their parent
            // `/var/lib` is 0755, not world-writable: Nix refuses a build
            // directory whose parent is world-writable, which is why this
            // lives under /var/lib and not `/var/tmp`.
            let tmp = ui.run("sudo", &["install", "-d", "-m", "700", "/var/lib/anix-tmp"])?;
            if !tmp.ok() {
                bail!("could not create /var/lib/anix-tmp for the Nix build TMPDIR");
            }
            let made =
                ui.run("sudo", &["install", "-d", "-m", "755", "/var/lib/anix-build"])?;
            if !made.ok() {
                bail!("could not create /var/lib/anix-build for the Nix build directory");
            }
            let log = rebuild_log();
            // Cache sudo before rom takes over the terminal, or a password
            // prompt would be drawn into the tree.
            if !ui.dry_run {
                let sudo = ui.run("sudo", &["-v"])?;
                if !sudo.ok() {
                    bail!("sudo authentication failed");
                }
            }
            let args = vec![
                "env".to_string(),
                "TMPDIR=/var/lib/anix-tmp".to_string(),
                "nixos-rebuild".to_string(),
                "switch".to_string(),
                "--flake".to_string(),
                flake,
                "--option".to_string(),
                "build-dir".to_string(),
                "/var/lib/anix-build".to_string(),
            ];
            let ran = run_interactive_nix(
                ui,
                "sudo",
                &args,
                &log,
                supports_log_format("nixos-rebuild"),
            )?;
            drop(staged);
            if !ran.ok() {
                ui.fail("rebuild failed");
                tail_failed(ui, &log);
                rebuild_json(ui, "anix", false, ui.dry_run, "rebuild failed");
                return Ok(1);
            }
            // The switch already applied, so the post-switch steps only
            // warn. Retry a failed pre-switch Windows pass before the Linux
            // rename so it can release `anix`; a successful pass needs no
            // second elevated action.
            if !windows_named
                && crate::host::HostFlags::load(root)
                    .unwrap_or_default()
                    .tailscale
            {
                let _ = crate::tailscale::ensure_windows_node(ui, root);
            }
            crate::tailscale::repair_host_name(ui, root);
            let message = if ui.dry_run {
                "would rebuild anix"
            } else {
                "rebuilt anix"
            };
            rebuild_json(ui, "anix", true, ui.dry_run, message);
            ui.summary(message);
            Ok(0)
        }
        "amac" => {
            if env::consts::OS == "macos" {
                if !nix::on_path("darwin-rebuild") {
                    bail!("darwin-rebuild is not on PATH (is nix-darwin installed?)");
                }
                if update {
                    update_lock(ui, root)?;
                }
                return rebuild_mac_local(ui, &nix);
            }
            if ui.dry_run {
                if update {
                    update_lock(ui, root)?;
                }
                ui.would(&format!(
                    "check the architecture of {} and sync the checkout",
                    cfg.mac_host
                ));
                ui.would("run sudo darwin-rebuild switch on the Mac");
                rebuild_json(ui, "amac", true, true, "would rebuild amac");
                ui.summary("would rebuild amac");
                return Ok(0);
            }
            // `ssh -t` cannot allocate a terminal from a pipe or CI, and the
            // remote `sudo -v` then has no one to answer a password prompt.
            // A dry run returns above and never reaches this hint.
            if !std::io::stdin().is_terminal() {
                ui.hint(
                    "stdin is not a terminal: remote sudo needs cached credentials or NOPASSWD; run the switch once interactively",
                );
            }
            let arch = remote(
                ui,
                &[
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    cfg.mac_host.as_str(),
                    "uname -m",
                ],
            )?;
            let attr = match arch.trim() {
                "arm64" => "amac",
                "x86_64" => {
                    ui.warn("amac is Intel; nixpkgs 26.05 is the last release for x86_64-darwin");
                    "amac-intel"
                }
                other => bail!("unsupported Mac architecture: {other}"),
            };
            if update {
                update_lock(ui, root)?;
            }
            // `anix rebuild amac` is a switch too; keep the Mac's host-local
            // flags and enrolment record, and make sure its host key is a
            // recipient before the synced checkout activates sops.
            add_remote_mac_recipient(ui, root, cfg)?;
            ui.step(&format!("syncing the checkout to {}", cfg.mac_host));
            let tar = format!(
                "tar -C {} --exclude=.git --exclude='./pkgs/*/target' --exclude='./result*' --exclude=./local/host.toml --exclude=./local/rex-enrol.json --exclude=./local/rex-enrol.lock -cf - .",
                quote(&root.display().to_string())
            );
            let config_dir = checkout::remote_config_dir();
            let unpack = format!(
                "set -e; mkdir -p \"{config_dir}\"; tar -xf - -C \"{config_dir}\""
            );
            let ssh = ui.command(
                "ssh",
                &[cfg.mac_host.as_str(), unpack.as_str()],
            );
            let ran = ui.run(
                "bash",
                &["-c", &format!("set -o pipefail; {tar} | {ssh}")],
            )?;
            if !ran.ok() {
                bail!("could not sync the checkout to amac");
            }
            let use_rom = ui.progress_enabled()
                && std::io::stdout().is_terminal()
                && nix::on_path("rom");
            let script = remote_rebuild_script(&attr, use_rom, ui.json);
            // The fallback streams the remote switch through `tee` onto the
            // remote pty. `run_narration` points that pty at stderr, so a
            // `--json` run keeps stdout for its one document and a quiet run
            // still shows the build. Without rom nothing may own the screen
            // while the log streams, so skip the spinner and print one
            // waiting line; off a terminal the streamed log is the progress.
            ui.step(&format!("switching {}", cfg.mac_host));
            if !use_rom && ui.progress_enabled() {
                ui.detail(&format!(
                    "streaming the rebuild from {}; the log stays on the Mac",
                    cfg.mac_host
                ));
            }
            let ran = ui.run_narration(
                "ssh",
                &["-t", cfg.mac_host.as_str(), script.as_str()],
                &[],
            )?;
            if !ran.ok() {
                ui.fail(&format!("rebuild of {} failed", cfg.mac_host));
                // The remote script skips its tail under `--json` so only the
                // JSON document can reach stdout; name the remote log here on
                // stderr instead.
                if ui.json {
                    ui.hint(&format!(
                        "full log on {}: {}",
                        cfg.mac_host,
                        REMOTE_REBUILD_LOG_HINT
                    ));
                }
                rebuild_json(
                    ui,
                    &cfg.mac_host,
                    false,
                    false,
                    &format!("rebuild of {} failed", cfg.mac_host),
                );
                return Ok(1);
            }
            rebuild_json(
                ui,
                &cfg.mac_host,
                true,
                false,
                &format!("rebuilt {}", cfg.mac_host),
            );
            ui.summary(&format!("rebuilt {}", cfg.mac_host));
            Ok(0)
        }
        other => bail!("unknown host: {other}"),
    }
}

/// The remote Mac's rebuild log for a local hint. The remote script computes
/// the same path (XDG_STATE_HOME, then ~/.local/state); the hint must name it
/// rather than print a shell expression.
const REMOTE_REBUILD_LOG_HINT: &str =
    "$HOME/.local/state/anix/rebuild.log (or $XDG_STATE_HOME/anix/rebuild.log)";

/// The Linux host a Mac drives for `anix rebuild anix`. MagicDNS gives this
/// name a tailnet address; the builder key and SSH alias come from the host
/// configuration.
const ANIX_HOST: &str = "anix";

/// The script `ssh -t` runs on anix when a Mac drives the rebuild. The Mac's
/// checkout has just been unpacked, minus `local/`, so the remote host keeps
/// its own config, secrets, and host flags.
fn remote_linux_rebuild_script(json: bool) -> String {
    let failure_tail = if json {
        ""
    } else {
        "if [ $rc -ne 0 ]; then tail -n 30 \"$log\" >&2; echo \"full log: $log\" >&2; fi\n"
    };
    format!(
        "set -o pipefail\n\
         state=\"$(printenv XDG_STATE_HOME || true)\"\n\
         [ -n \"$state\" ] || state=\"$HOME/.local/state\"\n\
         log=\"$state/anix/rebuild.log\"\n\
         mkdir -p \"$(dirname \"$log\")\"\n\
         sudo -v || exit 1\n\
         sudo install -d -m 700 /var/lib/anix-tmp\n\
         sudo install -d -m 755 /var/lib/anix-build\n\
         sudo env TMPDIR=/var/lib/anix-tmp PATH=/run/current-system/sw/bin:/usr/bin:/bin \\\n\
           nixos-rebuild switch --flake \"{flake}\" \\\n\
           --option build-dir /var/lib/anix-build 2>&1 | tee \"$log\"\n\
         rc=$?\n\
         {failure_tail}exit $rc",
        flake = checkout::remote_config_flake("anix"),
    )
}

/// The script `ssh -t` runs on the Mac. `--json` suppresses its failure tail
/// so no second document can reach the caller; the local caller names the log
/// on stderr instead. Every other output of this script is narration and
/// lands on the caller's stderr through `Ui::run_narration`. `printenv` keeps
/// the nested `${...}` expression out of the command line the caller echoes on
/// failure. The rom capability check captures `--help` and matches it with
/// `case`: under `pipefail`, `grep -q` exits at the first match and the
/// upstream `darwin-rebuild` dies from SIGPIPE, which would read as "rom
/// unsupported" and fail the whole run.
fn remote_rebuild_script(attr: &str, use_rom: bool, json: bool) -> String {
    let failure_tail = if json {
        ""
    } else {
        "if [ $rc -ne 0 ]; then tail -n 30 \"$log\" >&2; echo \"full log: $log\" >&2; fi\n"
    };
    format!(
        "set -o pipefail\n\
         state=\"$(printenv XDG_STATE_HOME || true)\"\n\
         [ -n \"$state\" ] || state=\"$HOME/.local/state\"\n\
         log=\"$state/anix/rebuild.log\"\n\
         mkdir -p \"$(dirname \"$log\")\"\n\
         sudo -v || exit 1\n\
         flake=\"{flake}\"\n\
         rom_ok=0\n\
         if {use_rom}; then\n\
           if command -v rom >/dev/null 2>&1; then\n\
             help_out=\"$(darwin-rebuild --help 2>&1 || true)\"\n\
             case \"$help_out\" in *--log-format*) rom_ok=1 ;; esac\n\
           fi\n\
         fi\n\
         if [ \"$rom_ok\" -eq 1 ]; then\n\
           sudo darwin-rebuild switch --flake \"$flake\" --log-format internal-json -v 2>&1 | tee \"$log.raw\" | rom | tee \"$log\"\n\
           rc=$?\n\
         else\n\
           sudo darwin-rebuild switch --flake \"$flake\" 2>&1 | tee \"$log\"\n\
           rc=$?\n\
         fi\n\
         {failure_tail}exit $rc",
        flake = checkout::remote_config_flake(attr),
        use_rom = if use_rom { "true" } else { "false" },
    )
}

/// The machine-readable result of a rebuild. `--json` turns the narration off,
/// so this is the only thing a caller gets on stdout.
fn rebuild_json(ui: &Ui, host: &str, ok: bool, dry_run: bool, message: &str) {
    if !ui.json {
        return;
    }
    let payload = json!({
        "host": host,
        "ok": ok,
        "dry_run": dry_run,
        "exit_code": if ok { 0 } else { 1 },
        "message": message,
    });
    println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
}

/// Move the flake inputs to their latest revisions. The lock is written in the
/// checkout, so the switch (and, for amac, the synced copy) uses it.
fn update_lock(ui: &Ui, root: &Path) -> Result<()> {
    let checkout = root.display().to_string();
    let args = ["flake", "update", "--flake", checkout.as_str()];
    if ui.dry_run {
        ui.would(&format!("run {}", ui.command("nix", &args)));
        return Ok(());
    }
    let ran = ui.run("nix", &args)?;
    if !ran.ok() {
        bail!("nix flake update failed; no switch ran");
    }
    Ok(())
}

fn rebuild_mac_local(ui: &Ui, nix: &nix::Nix) -> Result<u8> {
    if !nix::on_path("darwin-rebuild") {
        bail!("darwin-rebuild is not on PATH (is nix-darwin installed?)");
    }
    crate::install::ensure_mac_recipient(ui, nix)?;
    let attr = match std::env::consts::ARCH {
        "aarch64" => "amac",
        "x86_64" => {
            ui.warn("this Mac is Intel; nixpkgs 26.05 is the last release for x86_64-darwin");
            "amac-intel"
        }
        other => bail!("unsupported Mac architecture: {other}"),
    };
    let staged = if ui.dry_run {
        None
    } else {
        Some(stage_checkout(nix.root)?)
    };
    let flake = match &staged {
        Some(staged) => staged.flake(attr),
        None => format!("{}#{attr}", nix.flake()),
    };
    let log = rebuild_log();
    if !ui.dry_run {
        let sudo = ui.run("sudo", &["-v"])?;
        if !sudo.ok() {
            bail!("sudo authentication failed");
        }
    }
    let args = vec![
        "darwin-rebuild".to_string(),
        "switch".to_string(),
        "--flake".to_string(),
        flake,
    ];
    let ran = run_interactive_nix(
        ui,
        "sudo",
        &args,
        &log,
        supports_log_format("darwin-rebuild"),
    )?;
    drop(staged);
    if !ran.ok() {
        ui.fail("rebuild failed");
        tail_failed(ui, &log);
        rebuild_json(ui, "amac", false, ui.dry_run, "rebuild failed");
        return Ok(1);
    }
    let message = if ui.dry_run {
        "would rebuild amac"
    } else {
        "rebuilt amac"
    };
    rebuild_json(ui, "amac", true, ui.dry_run, message);
    ui.summary(message);
    Ok(0)
}

/// A log under `$XDG_STATE_HOME/anix` (or `~/.local/state/anix`). With neither
/// variable the temporary directory keeps the log out of the checkout and the
/// current directory. The `anix` directory is app-owned state, not the config
/// checkout.
pub(crate) fn state_log(name: &str) -> PathBuf {
    let state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| match env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(".local/state"),
            None => env::temp_dir(),
        });
    state.join("anix").join(name)
}

/// rom draws its presentation on stderr, so the `tee` after it leaves `<log>`
/// empty. When that happened and the raw stream survives, replay the raw
/// through rom for the failure tail; otherwise tail the real log. The raw path
/// is a `-v` note for the log a quiet run wrote.
pub(crate) fn tail_failed(ui: &Ui, log: &Path) {
    let raw = PathBuf::from(format!("{}.raw", log.display()));
    let empty = fs::metadata(log).map(|meta| meta.len() == 0).unwrap_or(true);
    if raw.exists() && empty {
        ui.tail_rendered(&raw);
        return;
    }
    ui.tail(log, 30);
    if raw.exists() {
        ui.note(&format!("raw log: {}", raw.display()));
    }
}

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A throwaway copy of the checkout inputs for a `path:` flake. The leaf keeps
/// the checkout's basename so Nix's source name stays stable across runs;
/// `Drop` removes the whole staging parent.
pub(crate) struct StagedCheckout {
    parent: PathBuf,
    root: PathBuf,
}

impl StagedCheckout {
    pub(crate) fn flake(&self, attr: &str) -> String {
        format!("path:{}#{attr}", self.root.display())
    }
}

impl Drop for StagedCheckout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.parent);
    }
}

/// Copy only the source inputs a flake needs. Untracked Cargo `target` trees
/// otherwise dominate the copy a `path:` flake makes on every switch.
pub(crate) fn stage_checkout(root: &Path) -> Result<StagedCheckout> {
    let id = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let parent = env::temp_dir().join(format!("anix-stage-{}-{id}", std::process::id()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .with_context(|| format!("could not create {}", parent.display()))?;
    let leaf = root
        .file_name()
        .filter(|name| !name.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("anix"));
    let staged = StagedCheckout {
        root: parent.join(leaf),
        parent,
    };
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staged.root)
        .with_context(|| format!("could not create {}", staged.root.display()))?;
    let script = format!(
        "set -o pipefail; tar -C {} --exclude='./.git' --exclude='./node_modules' --exclude='./target' --exclude='./pkgs/*/target' --exclude='./result' --exclude='./result-*' -cf - . | tar -C {} -xf -",
        quote(&root.display().to_string()),
        quote(&staged.root.display().to_string())
    );
    let copied = proc::run("bash", &["-c", &script], Mode::Capture)?;
    if !copied.success() {
        bail!(
            "could not stage the checkout for the switch: {}",
            copied.stderr.trim()
        );
    }
    Ok(staged)
}

fn rebuild_log() -> PathBuf {
    state_log("rebuild.log")
}

/// Whether a rebuild tool forwards `--log-format internal-json` to Nix.
pub(crate) fn supports_log_format(program: &str) -> bool {
    proc::run(program, &["--help"], Mode::Capture)
        .ok()
        .is_some_and(|output| {
            output.stdout.contains("--log-format") || output.stderr.contains("--log-format")
        })
}

/// Run a switch through rom when the terminal can take it, else write the log
/// and keep the screen quiet. `sudo -v` must already have run.
pub(crate) fn run_interactive_nix(
    ui: &Ui,
    program: &str,
    args: &[String],
    log: &Path,
    log_format: bool,
) -> Result<crate::ui::Ran> {
    let use_rom = ui.progress_enabled()
        && std::io::stdout().is_terminal()
        && nix::on_path("rom")
        && log_format;
    if use_rom {
        ui.run("bash", &["-c", &rom_pipeline(ui, program, args, log)])
    } else if let Some(label) = rebuild_label(args) {
        ui.run_log_label(program, args, log, label)
    } else {
        ui.run_log(program, args, log)
    }
}

/// Name the host being rebuilt rather than the privileged launcher, so the
/// spinner and the log line do not spend a whole build saying `sudo`.
fn rebuild_label(args: &[String]) -> Option<&'static str> {
    if args.iter().any(|arg| arg == "nixos-rebuild") {
        Some("switching anix")
    } else if args.iter().any(|arg| arg == "darwin-rebuild") {
        Some("rebuilding amac")
    } else if args.iter().any(|arg| arg == "build") {
        Some("building anix")
    } else {
        None
    }
}

/// Routine nixos-rebuild-ng switch/activation lines. They are not part of the
/// Nix internal-json stream rom understands, so they would otherwise pass
/// through as plain text. Keep errors and warnings.
const REBUILD_NOISE: &str = r"^(building the system configuration[.][.][.]|Checking switch inhibitors[.][.][.] done|switching to system configuration |activating the configuration[.][.][.]|setting up /(run/booted-system|bin|sbin|etc|sbin/init shim)[.][.][.]|sops-install-secrets: Imported |reloading user units for |restarting the following user units: |restarting sysinit-reactivation[.]target$|finished switching to system configuration |Done[.] The new configuration is |debug: nixos_rebuild[.])";

/// The rom pipeline: `tee` keeps the raw `--log-format internal-json` stream
/// for debugging, and awk drops nixos-rebuild's routine switch chatter and raw
/// builder log records while leaving errors and warnings. rom renders the
/// build directly on stderr; `tail_failed` replays the raw stream on failure
/// rather than a rendered file. `pipefail` makes a failed switch fail the
/// pipeline.
fn rom_pipeline(ui: &Ui, program: &str, args: &[String], log: &Path) -> String {
    let log_text = log.display().to_string();
    let raw_text = format!("{log_text}.raw");
    let mut pipeline = String::new();
    // `Mode::Log` creates the parent for the quiet path; the pipeline needs it
    // for `tee`. A dry run starts no process, so this never creates a state
    // directory for a plan.
    if let Some(parent) = log
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        pipeline.push_str("mkdir -p ");
        pipeline.push_str(&quote(&parent.display().to_string()));
        pipeline.push_str("; ");
    }
    // rom writes to stderr, so this pipeline never fills `log`; remove a log
    // from an earlier non-rom run so a failure cannot tail stale output.
    pipeline.push_str("rm -f ");
    pipeline.push_str(&quote(&log_text));
    pipeline.push_str("; ");
    pipeline.push_str("set -o pipefail; ");
    pipeline.push_str(&ui.command(program, args));
    // `-v` makes nixos-rebuild-ng log its own Python debug trace, including
    // the full Nix argv. Nix still emits build results with internal-json at
    // the default verbosity, so leave `-v` off and keep the trace out.
    pipeline.push_str(" --log-format internal-json 2>&1 | tee ");
    pipeline.push_str(&quote(&raw_text));
    let filter = format!(
        "BEGIN {{ noise = \"{REBUILD_NOISE}\"; lists = 0 }} {{ if ($0 ~ /action\":\"result/ && $0 ~ /type\":101/) next; if ($0 ~ /action\":\"msg/) {{ if ($0 ~ /msg\":\"these [0-9]+ (derivations|paths) will be (built|fetched)/) {{ lists = 1; next }} if (lists && $0 ~ /msg\":\"  \\/nix\\/store\\//) next; lists = 0 }} else lists = 0; if ($0 !~ noise) {{ print; fflush() }} }}"
    );
    pipeline.push_str(" | awk ");
    pipeline.push_str(&quote(&filter));
    // The raw stream is kept for `tail_failed`, so keep the live view quiet:
    // a successful switch needs the graph, not every builder log line. Drop
    // Nix builder result records (type 101) before rom sees them, or rom turns
    // them into suppression markers. rom draws directly to stderr so its live
    // view stays attached to the terminal.
    pipeline.push_str(" | rom --log-lines=0 >&2");
    pipeline
}

fn remote(ui: &Ui, args: &[&str]) -> Result<String> {
    let output = ui.capture("ssh", args)?;
    if !output.success() {
        bail!("ssh failed: {}", output.stderr.trim());
    }
    Ok(output.stdout)
}

/// A remote `anix rebuild amac` is a switch too. Add the Mac host key as a
/// sops recipient locally before the synced checkout is switched, matching
/// `anix mac` and a local `anix rebuild`.
fn add_remote_mac_recipient(ui: &Ui, root: &Path, cfg: &Config) -> Result<()> {
    let nix = nix::Nix::new(ui, root, "anix");
    let secrets = Secrets::new(&nix);
    let file = secrets.file();
    let text = match fs::read_to_string(&file) {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => {
            let target = crate::host::write_target(&file)?;
            match fs::remove_file(&target) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not remove {}", target.display()));
                }
            }
            ui.warn("removed the empty secrets file; sops is not activated");
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", file.display()));
        }
    };
    let public = remote(
        ui,
        &[
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            cfg.mac_host.as_str(),
            "cat /etc/ssh/ssh_host_ed25519_key.pub",
        ],
    )?;
    let public = public.trim();
    if !public.starts_with("ssh-") {
        bail!(
            "could not read the Mac host key; run `anix mac` first so the host key exists"
        );
    }
    let recipient = secrets.ssh_to_age(public)?;
    // `anix mac` copies the encrypted file and the Mac host key, but not the
    // personal age key. If this Mac is already a recipient, a rebuild must
    // not demand that key or re-encrypt the file.
    if text.contains(&recipient) {
        ui.detail(&format!("amac recipient: {recipient}"));
        return Ok(());
    }
    // A restored checkout can be missing .sops.yaml; recreate it before
    // add_recipient reads it.
    let personal = secrets.ensure_personal_key(false)?;
    secrets.ensure_sops_personal(&personal)?;
    ui.detail(&format!("amac recipient: {recipient}"));
    secrets.add_recipient("amac", &recipient)?;
    Ok(())
}

pub fn mount_src(ui: &Ui, cfg: &Config) -> Result<u8> {
    let name = Path::new(&cfg.projects_dir)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .context("empty project root")?;
    let mount = env::var("ANIX_MOUNT_POINT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(&name)
        });
    let host = env::var("ANIX_NFS_HOST").unwrap_or_else(|_| "anix".to_string());

    // A dry run is only a plan: do it before the platform check, the `mount`
    // probe, `create_dir_all`, and the 60-second `nc` poll. The plan can be
    // inspected anywhere; the real mount still requires macOS.
    if ui.dry_run {
        ui.would(&format!("check that {host}:2049 is reachable"));
        ui.would(&format!("mount {host}:/ at {}", mount.display()));
        return Ok(0);
    }

    if env::consts::OS != "macos" {
        ui.fail("anix mount-src runs on the Mac");
        ui.hint("run it on amac; anix exports the project root over NFS");
        return Ok(2);
    }

    if mounted(&mount) {
        ui.summary(&format!("already mounted at {}", mount.display()));
        return Ok(0);
    }

    ui.step(&format!("mounting {host}:/ at {}", mount.display()));
    fs::create_dir_all(&mount)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut ready = false;
    while std::time::Instant::now() < deadline {
        if proc::run("nc", &["-z", "-G", "5", &host, "2049"], Mode::Capture)
            .map(|output| output.success())
            .unwrap_or(false)
        {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    if !ready {
        bail!("{host}:2049 is not reachable after 60 seconds");
    }

    let options = "vers=4.1,resvport,rw,noowners,hard,intr,rsize=131072,wsize=131072,bg";
    let ran = ui.run(
        "sudo",
        &[
            "mount_nfs",
            "-o",
            options,
            &format!("{host}:/"),
            &mount.display().to_string(),
        ],
    )?;
    if ran.ok() {
        ui.summary(&format!("mounted {host}:/ at {}", mount.display()));
        Ok(0)
    } else {
        ui.fail("mount failed");
        Ok(1)
    }
}

fn mounted(point: &Path) -> bool {
    proc::run("mount", &[], Mode::Capture)
        .map(|output| {
            output.stdout.lines().any(|line| {
                line.split_whitespace()
                    .nth(2)
                    .map(|seen| Path::new(seen) == point)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

pub fn projects(ui: &Ui, cfg: &Config, names: &[String], dry_run: bool) -> Result<u8> {
    let home = env::var("HOME").context("HOME is not set")?;
    let root = if cfg.projects_dir.starts_with('/') {
        PathBuf::from(&cfg.projects_dir)
    } else {
        Path::new(&home).join(&cfg.projects_dir)
    };
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    if names.is_empty() {
        let mut rows = Vec::new();
        for entry in fs::read_dir(&home)? {
            let entry = entry?;
            let path = entry.path();
            let candidate = entry.file_name().to_string_lossy().into_owned();
            if !path.is_dir() || candidate == name || !path.join(".git").exists() {
                continue;
            }
            rows.push(vec![candidate]);
        }
        if rows.is_empty() {
            ui.detail("no candidate directories found");
        } else {
            ui.table(&["candidate directories in this home"], &rows);
        }
        bail!("rerun with one or more names: anix projects name...");
    }

    if dry_run {
        ui.would(&format!("create {}", root.display()));
    } else {
        fs::create_dir_all(&root)?;
    }

    for candidate in names {
        if candidate.is_empty() || candidate.contains('/') || candidate == "." || candidate == ".."
        {
            ui.warn(&format!("skipping invalid name: {candidate}"));
            continue;
        }
        if candidate == "anix" {
            bail!("refusing to move anix; the repo must stay where it is");
        }
        let old = Path::new(&home).join(candidate);
        let new = root.join(candidate);
        if old.is_symlink() {
            ui.detail(&format!("skip: {} is already a symlink", old.display()));
            continue;
        }
        if new.exists() && !old.exists() {
            if dry_run {
                ui.would(&format!(
                    "link {} -> {}",
                    old.display(),
                    new.display()
                ));
            } else {
                std::os::unix::fs::symlink(&new, &old)?;
            }
        } else if old.exists() && !new.exists() {
            if dry_run {
                ui.would(&format!(
                    "move {} to {} and link",
                    old.display(),
                    new.display()
                ));
            } else {
                fs::rename(&old, &new)?;
                std::os::unix::fs::symlink(&new, &old)?;
            }
        } else if old.exists() && new.exists() {
            ui.warn(&format!(
                "both {} and {} exist; skipping",
                old.display(),
                new.display()
            ));
        } else {
            ui.warn(&format!(
                "neither {} nor {} exists",
                old.display(),
                new.display()
            ));
        }
    }
    ui.summary(if dry_run {
        "would update projects"
    } else {
        "projects ready"
    });
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_json_remote_rebuild_never_tails_onto_ssh_stdout() {
        let script = remote_rebuild_script("amac", false, true);
        assert!(!script.contains("tail -n 30"), "{script}");
        assert!(!script.contains("full log:"), "{script}");
        assert!(script.contains("exit $rc"), "{script}");

        // The human run still tails its rom-rendered log.
        let script = remote_rebuild_script("amac", false, false);
        assert!(script.contains("tail -n 30 \"$log\""), "{script}");
        assert!(script.contains("echo \"full log: $log\""), "{script}");
    }

    #[test]
    fn the_generated_rebuild_scripts_do_not_assign_read_only_status() {
        for script in [
            remote_linux_rebuild_script(false),
            remote_linux_rebuild_script(true),
            remote_rebuild_script("amac", false, false),
            remote_rebuild_script("amac", true, true),
        ] {
            assert!(
                !script.contains("status="),
                "status is read-only in zsh: {script}"
            );
            assert!(
                !script.contains("$status"),
                "the rc rename left $status behind: {script}"
            );
            assert!(script.contains("rc=$?"), "{script}");
            assert!(script.contains("exit $rc"), "{script}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_remote_rebuild_script_runs_under_zsh() {
        use std::os::unix::fs::PermissionsExt;

        let zsh = match std::process::Command::new("zsh")
            .arg("-f")
            .arg("-c")
            .arg("exit 0")
            .status()
        {
            Ok(status) => status,
            Err(_) => return,
        };
        assert!(zsh.success());

        let dir = std::env::temp_dir().join(format!("anix-cli-zsh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        let home = dir.join("home");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        for (name, body) in [
            ("sudo", "#!/bin/sh\nexit 0\n"),
            ("tee", "#!/bin/sh\ncat >/dev/null\n"),
            ("rom", "#!/bin/sh\ncat >/dev/null\n"),
            ("darwin-rebuild", "#!/bin/sh\nexit 0\n"),
            ("nixos-rebuild", "#!/bin/sh\ncat >/dev/null\n"),
        ] {
            let path = bin.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        for script in [
            remote_linux_rebuild_script(false),
            remote_rebuild_script("amac", true, false),
        ] {
            let output = std::process::Command::new("zsh")
                .arg("-f")
                .arg("-c")
                .arg(&script)
                .env("PATH", &path)
                .env("HOME", &home)
                .env("XDG_STATE_HOME", dir.join("state"))
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "the remote script failed under zsh: {stderr}\n{script}"
            );
            assert!(!stderr.contains("read-only variable"), "{stderr}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_remote_rebuild_scripts_use_the_config_checkout() {
        for script in [
            remote_linux_rebuild_script(false),
            remote_rebuild_script("amac", false, false),
        ] {
            assert!(
                script.contains("$HOME/.config/anix-config#"),
                "{script}"
            );
            assert!(!script.contains("$HOME/.config/anix#"), "{script}");
        }
    }

    #[test]
    fn the_remote_rebuild_streams_the_fallback_while_logging_it() {
        let script = remote_rebuild_script("amac", false, false);
        assert!(script.contains("set -o pipefail"), "{script}");
        assert!(
            script.contains("sudo darwin-rebuild switch --flake \"$flake\" 2>&1 | tee \"$log\""),
            "{script}"
        );
        assert!(!script.contains(">\"$log\" 2>&1"), "{script}");
        assert!(script.contains("tail -n 30 \"$log\" >&2"), "{script}");
        assert!(script.contains("echo \"full log: $log\" >&2"), "{script}");
        assert!(script.contains("exit $rc"), "{script}");
    }

    #[test]
    fn the_remote_rom_check_does_not_pipe_help_into_grep() {
        let script = remote_rebuild_script("amac", true, false);
        assert!(!script.contains("grep -q"), "{script}");
        assert!(
            script.contains("help_out=\"$(darwin-rebuild --help 2>&1 || true)\""),
            "{script}"
        );
        assert!(
            script.contains("case \"$help_out\" in *--log-format*) rom_ok=1 ;; esac"),
            "{script}"
        );
    }

    #[test]
    fn a_rebuild_label_names_the_step_not_the_launcher() {
        assert_eq!(
            rebuild_label(&["env".to_string(), "nixos-rebuild".to_string()]),
            Some("switching anix")
        );
        assert_eq!(
            rebuild_label(&["darwin-rebuild".to_string(), "switch".to_string()]),
            Some("rebuilding amac")
        );
        assert_eq!(
            rebuild_label(&["build".to_string(), "--no-link".to_string()]),
            Some("building anix")
        );
        assert_eq!(rebuild_label(&["uname".to_string()]), None);
    }

    #[test]
    fn the_remote_rebuild_keeps_a_human_and_a_raw_log() {
        let script = remote_rebuild_script("amac", true, false);
        assert!(
            script.contains("tee \"$log.raw\" | rom | tee \"$log\""),
            "{script}"
        );
        assert!(
            script.contains("printenv XDG_STATE_HOME"),
            "{script}"
        );
        assert!(
            script.contains("log=\"$state/anix/rebuild.log\""),
            "{script}"
        );
        assert!(
            !script.contains("${XDG_STATE_HOME"),
            "the echoed command must not show a nested shell expression: {script}"
        );
    }

    #[test]
    fn the_remote_failure_hint_names_a_real_path() {
        assert!(REMOTE_REBUILD_LOG_HINT.contains("$HOME/.local/state/anix/rebuild.log"));
        assert!(REMOTE_REBUILD_LOG_HINT.contains("$XDG_STATE_HOME/anix/rebuild.log"));
        assert!(!REMOTE_REBUILD_LOG_HINT.contains("${XDG_STATE_HOME"));
    }

    #[test]
    fn a_local_rom_pipeline_keeps_the_raw_log() {
        let ui = Ui::new(false, true);
        let args = vec!["switch".to_string()];
        let log = Path::new("/tmp/anix-state/anix/rebuild.log");
        let pipeline = rom_pipeline(&ui, "nixos-rebuild", &args, log);
        assert!(pipeline.contains("set -o pipefail"), "{pipeline}");
        assert!(pipeline.contains("mkdir -p /tmp/anix-state/anix"), "{pipeline}");
        assert!(
            pipeline.contains("rm -f /tmp/anix-state/anix/rebuild.log;"),
            "{pipeline}"
        );
        assert!(
            pipeline.contains("--log-format internal-json 2>&1 | tee"),
            "{pipeline}"
        );
        assert!(!pipeline.contains("internal-json -v"), "{pipeline}");
        assert!(
            pipeline.contains("tee /tmp/anix-state/anix/rebuild.log.raw | awk "),
            "{pipeline}"
        );
        assert!(
            pipeline.contains("these [0-9]+ (derivations|paths) will be (built|fetched)"),
            "{pipeline}"
        );
        assert!(pipeline.contains("/msg\":\"  \\/nix\\/store\\//"), "{pipeline}");
        assert!(
            pipeline.contains("action\":\"result/ && $0 ~ /type\":101/"),
            "{pipeline}"
        );
        assert!(
            pipeline.ends_with("| rom --log-lines=0 >&2"),
            "{pipeline}"
        );
        assert!(
            !pipeline.contains("further build logs suppressed"),
            "{pipeline}"
        );
        assert!(!pipeline.contains("| rom --log-lines=0 2>&1"), "{pipeline}");
        assert!(!pipeline.contains("2>&1 | awk"), "{pipeline}");
        assert!(!pipeline.contains("| rom --log-lines=0 | tee"), "{pipeline}");
        assert!(pipeline.contains("fflush()"), "{pipeline}");
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_checkout_skips_build_outputs_and_cleans_up() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "anix-stage-test-{}-{}",
            std::process::id(),
            STAGE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        for dir in [
            "local",
            ".git",
            "node_modules/pkg",
            "target/debug",
            "pkgs/brew-shim/target",
            "pkgs/other/src",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (path, body) in [
            ("flake.nix", "{}\n"),
            ("local/host.toml", "tailscale = true\n"),
            ("pkgs/other/src/lib.rs", "pub fn main() {}\n"),
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("node_modules/pkg/index.js", ""),
            ("target/debug/out", "target"),
            ("pkgs/brew-shim/target/out", "target"),
            ("result", "symlink"),
            ("result-1", "symlink"),
        ] {
            std::fs::write(root.join(path), body).unwrap();
        }
        let staged = stage_checkout(&root).unwrap();
        let parent = staged.parent.clone();
        let mode = std::fs::metadata(&parent)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        assert_eq!(
            staged.root.file_name().unwrap(),
            root.file_name().unwrap()
        );
        assert_eq!(
            staged.flake("anix"),
            format!("path:{}#anix", staged.root.display())
        );
        assert!(staged.root.join("flake.nix").is_file());
        assert!(staged.root.join("local/host.toml").is_file());
        assert!(staged.root.join("pkgs/other/src/lib.rs").is_file());
        assert!(!staged.root.join(".git").exists());
        assert!(!staged.root.join("node_modules").exists());
        assert!(!staged.root.join("target").exists());
        assert!(!staged.root.join("pkgs/brew-shim/target").exists());
        assert!(!staged.root.join("result").exists());
        assert!(!staged.root.join("result-1").exists());
        drop(staged);
        assert!(!parent.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
