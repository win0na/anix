use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::Args;

use crate::config;
use crate::nix::{self, Nix};
use crate::proc::{self, Mode};
use crate::ui::Ui;

/// Pinned apw commit.
pub const REV: &str = "8b6a206f8e128af616b64bc1c14a955a03307eb0";

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Install from a local checkout instead of GitHub.
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Rebuild and replace an existing install.
    #[arg(long)]
    pub force: bool,
}

pub fn run(ui: &Ui, args: InstallArgs) -> Result<u8> {
    if env::consts::OS != "linux" {
        ui.fail("apw runs on Linux only");
        return Ok(1);
    }
    let triple = match env::consts::ARCH {
        "x86_64" => "x86_64-unknown-linux-gnu",
        "aarch64" => "aarch64-unknown-linux-gnu",
        other => {
            ui.fail(&format!("unsupported architecture: {other}"));
            return Ok(1);
        }
    };

    let cwd = env::current_dir()?;
    let root = config::find_root(&cwd).context("run this from the anix checkout")?;
    nix::require(ui)?;
    let nix = Nix::new(ui, &root, "anix");

    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?;
    let cache_root = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"))
        .join("anix/apw");
    let target = home.join(".local/bin/apw");
    let stamp = home.join(".local/lib/apw/rev");

    let (checkout, want) = match &args.path {
        Some(path) => {
            let checkout = fs::canonicalize(path)
                .with_context(|| format!("not a directory: {}", path.display()))?;
            let head = proc::probe("git", &["-C", &checkout.display().to_string(), "rev-parse", "HEAD"])
                .unwrap_or_else(|| format!("path:{}", checkout.display()));
            (checkout, head)
        }
        None => {
            let checkout = cache_root.join("src");
            if !args.force && installed(&target, &stamp, &want_rev()) && ui.run(&target.display().to_string(), &["--version"])?.ok() {
                ui.info(&format!("apw: already installed at {}", target.display()));
                ui.info("use --force to rebuild");
                return Ok(0);
            }
            if ui.dry_run {
                ui.info(&format!("would fetch {} and build apw", REV));
                return Ok(0);
            }
            prepare_checkout(ui, &checkout)?;
            (checkout, REV.to_string())
        }
    };

    if !checkout.join("opentui/packages/native/build.zig").is_file() {
        bail!("the OpenTUI submodule is missing in {}; run git submodule update --init --recursive", checkout.display());
    }
    if args.path.is_some() && !args.force && installed(&target, &stamp, &want) && ui.run(&target.display().to_string(), &["--version"])?.ok() {
        ui.info(&format!("apw: already installed at {}", target.display()));
        ui.info("use --force to rebuild");
        return Ok(0);
    }

    if ui.dry_run {
        ui.info(&format!(
            "would build apw from {want} and install it at {}",
            target.display()
        ));
        ui.info(&format!(
            "would root its runtime libraries under {}",
            home.join(".local/lib/apw/deps").display()
        ));
        return Ok(0);
    }

    let build = cache_root.join("target");
    let zig_global = cache_root.join("zig-global");
    let zig_local = cache_root.join("zig-local");
    fs::create_dir_all(&build)?;
    fs::create_dir_all(&zig_global)?;
    fs::create_dir_all(&zig_local)?;

    ui.step(&format!("Building apw from {want}"));
    let dbus = nix.capture(&[
        "build",
        "--no-link",
        "--print-out-paths",
        "--inputs-from",
        &nix.flake(),
        "nixpkgs#dbus.dev",
    ])?;
    if !dbus.success() {
        bail!("could not build dbus.dev: {}", dbus.stderr.trim());
    }
    let pkg_config = format!("{}/lib/pkgconfig", dbus.stdout.trim());
    let env = [
        ("CARGO_TARGET_DIR", build.display().to_string()),
        ("ZIG_GLOBAL_CACHE_DIR", zig_global.display().to_string()),
        ("ZIG_LOCAL_CACHE_DIR", zig_local.display().to_string()),
        ("PKG_CONFIG_PATH", pkg_config),
    ];
    let env_refs: Vec<(&str, &str)> = env.iter().map(|(key, value)| (*key, value.as_str())).collect();

    let flake = nix.flake();
    let ran = ui.run_env_in(
        "nix",
        &[
            "--extra-experimental-features",
            "nix-command flakes",
            "shell",
            "--inputs-from",
            &flake,
            "nixpkgs#cargo",
            "nixpkgs#rustc",
            "nixpkgs#zig_0_17",
            "nixpkgs#pkg-config",
            "nixpkgs#dbus",
            "nixpkgs#git",
            "nixpkgs#gcc",
            "-c",
            "cargo",
            "build",
            "--release",
            "--locked",
            "--target",
            triple,
        ],
        &env_refs,
        &checkout,
    )?;
    if !ran.ok() {
        bail!("cargo build failed");
    }

    let built = build.join(triple).join("release/apw");
    if !built.is_file() {
        bail!("cargo finished but {} is missing", built.display());
    }
    ui.step(&format!("Installing {}", target.display()));
    let ran = ui.run("install", &["-Dm755", &built.display().to_string(), &target.display().to_string()])?;
    if !ran.ok() {
        bail!("could not install {}", target.display());
    }
    let ran = ui.run(&target.display().to_string(), &["--version"])?;
    if !ran.ok() {
        bail!("the installed apw cannot run");
    }
    let _ = fs::remove_file(home.join(".local/lib/apw/libopentui.so"));

    root_runtime_deps(ui, &target)?;

    if let Some(parent) = stamp.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&stamp, format!("{want}\n"))?;
    ui.ok(&format!("apw installed at {}", target.display()));
    Ok(0)
}

fn want_rev() -> String {
    REV.to_string()
}

fn installed(target: &Path, stamp: &Path, want: &str) -> bool {
    let recorded = fs::read_to_string(stamp).unwrap_or_default();
    target.is_file() && recorded.lines().next() == Some(want)
}

fn prepare_checkout(ui: &Ui, checkout: &Path) -> Result<()> {
    if !checkout.join(".git").is_dir() {
        let _ = fs::remove_dir_all(checkout);
        fs::create_dir_all(checkout)?;
        run_git(ui, checkout.parent().unwrap_or(checkout), &["git", "init", "-q", &checkout.display().to_string()])?;
        run_git(ui, checkout, &["git", "remote", "add", "origin", "https://github.com/win0na/apw"])?;
    } else {
        run_git(ui, checkout, &["git", "remote", "set-url", "origin", "https://github.com/win0na/apw"])?;
    }
    run_git(ui, checkout, &["git", "fetch", "-q", "--depth", "1", "origin", REV])?;
    run_git(ui, checkout, &["git", "reset", "-q", "--hard", "FETCH_HEAD"])?;
    run_git(ui, checkout, &["git", "submodule", "update", "--init", "--recursive", "--depth", "1"])?;
    Ok(())
}

fn run_git(ui: &Ui, cwd: &Path, args: &[&str]) -> Result<()> {
    let program = args[0];
    let ran = ui.run_env_in(program, &args[1..], &[], cwd)?;
    if !ran.ok() {
        bail!("{program} failed in {}", cwd.display());
    }
    Ok(())
}

/// Keep the nix-store runtime libraries from being collected.
fn root_runtime_deps(ui: &Ui, target: &Path) -> Result<()> {
    let ldd = proc::run("ldd", &[&target.display().to_string()], Mode::Capture)?;
    let mut deps: Vec<String> = Vec::new();
    for line in ldd.stdout.lines() {
        if let Some(index) = line.find("/nix/store/") {
            let path = &line[index..];
            let store = path.split('/').nth(3).map(|name| format!("/nix/store/{name}"));
            if let Some(store) = store {
                if !deps.contains(&store) {
                    deps.push(store);
                }
            }
        }
    }
    if deps.is_empty() {
        return Ok(());
    }

    let nix_bin = proc::probe("sh", &["-c", "command -v nix"]).unwrap_or_default();
    let nix_store = Path::new(&nix_bin).with_file_name("nix-store");
    if !nix_store.is_file() {
        ui.warn("nix-store not found; runtime libraries are not GC-rooted");
        return Ok(());
    }
    let home = env::var_os("HOME").map(PathBuf::from).context("HOME is not set")?;
    let generation = home
        .join(".local/lib/apw/deps")
        .join(format!("{}.{}", now(), std::process::id()));
    fs::create_dir_all(&generation)?;

    let mut failures = 0;
    for (index, dep) in deps.iter().enumerate() {
        let root = generation.join((index + 1).to_string());
        let ran = ui.run(
            &nix_store.display().to_string(),
            &["--add-root", &root.display().to_string(), "--indirect", "-r", dep],
        )?;
        if !ran.ok() {
            ui.warn(&format!("could not root {dep}"));
            failures += 1;
        }
    }
    if failures > 0 {
        let _ = fs::remove_dir_all(&generation);
        bail!("apw is installed but its runtime libraries are not GC-rooted");
    }

    let base = home.join(".local/lib/apw/deps");
    if let Ok(entries) = fs::read_dir(&base) {
        for entry in entries.flatten() {
            if entry.path() != generation {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    ui.info(&format!(
        "rooted {} runtime store path(s) under {}",
        deps.len(),
        generation.display()
    ));
    Ok(())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}
