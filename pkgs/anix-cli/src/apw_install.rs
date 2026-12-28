use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::Args;

use crate::config;
use crate::nix::{self, Nix};
use crate::proc::{self, Mode};
use crate::ui::Ui;

/// Pinned apw release and commit.
pub const VERSION: &str = "0.5.2";
pub const REV: &str = "ddc273c86f0edbb70faaade521e6e4edc7372cc5";

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Install from a local checkout instead of GitHub (Linux).
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Reinstall or rebuild and replace an existing install.
    #[arg(long)]
    pub force: bool,
}

pub fn run(ui: &Ui, args: InstallArgs) -> Result<u8> {
    match env::consts::OS {
        "linux" => run_linux(ui, args),
        "macos" => run_macos(ui, args),
        other => {
            ui.fail(&format!("apw install is not supported on {other}"));
            Ok(1)
        }
    }
}

fn run_linux(ui: &Ui, args: InstallArgs) -> Result<u8> {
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
    let nix = Nix::new(ui, &root, crate::probe::host());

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
                ui.would(&format!("fetch {} and build apw", REV));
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
        ui.would(&format!(
            "build apw from {want} and install it at {}",
            target.display()
        ));
        ui.would(&format!(
            "root its runtime libraries under {}",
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

/// Install the pinned release tarball on macOS. The macOS build is the command
/// line only and links no runtime libraries, so it needs no dbus or OpenTUI.
fn run_macos(ui: &Ui, args: InstallArgs) -> Result<u8> {
    if args.path.is_some() {
        ui.fail("--path builds on Linux; macOS installs the pinned release");
        return Ok(1);
    }
    let triple = match env::consts::ARCH {
        "aarch64" => "aarch64-apple-darwin",
        "x86_64" => "x86_64-apple-darwin",
        other => {
            ui.fail(&format!("unsupported architecture: {other}"));
            return Ok(1);
        }
    };
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?;
    let target = home.join(".local/bin/apw");
    let stamp = home.join(".local/lib/apw/rev");
    if !args.force
        && installed(&target, &stamp, VERSION)
        && ui
            .run(&target.display().to_string(), &["--version"])?
            .ok()
    {
        ui.info(&format!("apw: already installed at {}", target.display()));
        ui.info("use --force to reinstall");
        return Ok(0);
    }

    let asset = asset_name(triple);
    let url = release_url(&asset);
    if ui.dry_run {
        ui.would(&format!("download {url}"));
        ui.would(&format!(
            "verify its checksum and install it at {}",
            target.display()
        ));
        return Ok(0);
    }

    let cache = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"))
        .join("anix/apw");
    fs::create_dir_all(&cache)?;
    let archive = cache.join(&asset);
    let checksum = cache.join(format!("{asset}.sha256"));
    ui.step(&format!("Downloading apw {VERSION} for {triple}"));
    download(&url, &archive)?;
    download(&format!("{url}.sha256"), &checksum)?;
    verify_sha256(&archive, &checksum)?;

    let stage = cache.join("stage");
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage)?;
    let ran = ui.run(
        "tar",
        &[
            "-xzf",
            &archive.display().to_string(),
            "-C",
            &stage.display().to_string(),
        ],
    )?;
    if !ran.ok() {
        bail!("could not extract {}", archive.display());
    }
    let source = stage
        .join(format!("apw-{VERSION}-{triple}"))
        .join("bin/apw");
    if !source.is_file() {
        bail!("{} is missing from the tarball", source.display());
    }
    install_binary(&source, &target)?;
    if !ui
        .run(&target.display().to_string(), &["--version"])?
        .ok()
    {
        bail!("the installed apw cannot run");
    }
    if let Some(parent) = stamp.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&stamp, format!("{VERSION}\n"))?;
    let _ = fs::remove_dir_all(&stage);
    ui.ok(&format!("apw {VERSION} installed at {}", target.display()));
    Ok(0)
}

fn asset_name(triple: &str) -> String {
    format!("apw-{VERSION}-{triple}.tar.gz")
}

fn release_url(asset: &str) -> String {
    format!("https://github.com/win0na/apw/releases/download/v{VERSION}/{asset}")
}

fn download(url: &str, path: &Path) -> Result<()> {
    let output = proc::run(
        "curl",
        &[
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--output",
            &path.display().to_string(),
            url,
        ],
        Mode::Capture,
    )?;
    if !output.success() {
        bail!("download failed: {}", output.stderr.trim());
    }
    Ok(())
}

fn parse_checksum(text: &str) -> Option<String> {
    let sum = text.split_whitespace().next()?;
    (sum.len() == 64 && sum.chars().all(|character| character.is_ascii_hexdigit()))
        .then(|| sum.to_ascii_lowercase())
}

fn verify_sha256(archive: &Path, checksum: &Path) -> Result<()> {
    let expected = parse_checksum(&fs::read_to_string(checksum)?)
        .context("the checksum file is malformed")?;
    let output = proc::run(
        "shasum",
        &["-a", "256", &archive.display().to_string()],
        Mode::Capture,
    )?;
    let actual = parse_checksum(&output.stdout).context("shasum did not return a checksum")?;
    if !output.success() || actual != expected {
        bail!("checksum mismatch for {}", archive.display());
    }
    Ok(())
}

fn install_binary(source: &Path, target: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let Some(parent) = target.parent() else {
        bail!("{} has no parent", target.display());
    };
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".apw.{}", std::process::id()));
    let _ = fs::remove_file(&temporary);
    fs::copy(source, &temporary)?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755))?;
    fs::rename(&temporary, target)?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_asset_names_follow_the_target() {
        assert_eq!(
            asset_name("aarch64-apple-darwin"),
            "apw-0.5.2-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            asset_name("x86_64-apple-darwin"),
            "apw-0.5.2-x86_64-apple-darwin.tar.gz"
        );
    }

    #[test]
    fn the_release_url_is_pinned() {
        assert_eq!(
            release_url("apw-0.5.2-aarch64-apple-darwin.tar.gz"),
            "https://github.com/win0na/apw/releases/download/v0.5.2/apw-0.5.2-aarch64-apple-darwin.tar.gz"
        );
    }

    #[test]
    fn checksums_are_64_hex_characters() {
        let sum = "a".repeat(64);
        assert_eq!(parse_checksum(&format!("{sum}  file.tar.gz\n")), Some(sum));
        assert_eq!(parse_checksum("abc  file.tar.gz"), None);
        assert_eq!(parse_checksum(&"z".repeat(64)), None);
    }
}
