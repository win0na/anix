use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::config::{self, Config};
use crate::install;
use crate::nix;
use crate::proc::{self, Mode};
use crate::ui::{quote, Ui};

/// Create the first non-root user in a fresh NixOS-WSL image, write its
/// config, and boot the switch. Runs as root and touches nothing else: no
/// secrets, keys, Mac phase, or user install.
pub fn run(ui: &Ui, raw: &str) -> Result<u8> {
    if proc::probe("id", &["-u"]).as_deref() != Some("0") {
        ui.fail("--provision-user must run as root inside a fresh NixOS-WSL image");
        ui.hint("run `anix install` as the user instead");
        return Ok(1);
    }
    if !Path::new("/etc/NIXOS").exists() {
        ui.fail("this is not a NixOS image");
        ui.hint("run `anix install` as the user instead");
        return Ok(1);
    }
    if !crate::probe::is_wsl() {
        ui.fail("this NixOS host is not WSL");
        ui.hint("run `anix install` as the user instead");
        return Ok(1);
    }

    let name = sanitize_user(raw)?;
    ui.info(&format!(
        "provisioning Linux user {name} (Windows user {raw})"
    ));
    // A distro that already has this login is provisioned; rerunning here
    // would overwrite a working checkout. The user runs the normal install.
    if user_exists(&name)? {
        ui.fail(&format!(
            "the user {name} already exists; run anix install as that user"
        ));
        return Ok(1);
    }

    let _ = nix::find();

    let root = match crate::checkout::ensure(ui) {
        Ok(Some(root)) => root,
        Ok(None) => {
            let cfg = config_for(&name);
            ui.note(&describe(&cfg));
            ui.would(&format!("write {}", config::CONFIG_RELATIVE));
            ui.would(
                "run install -d -m 700 /var/lib/anix-tmp && install -d -m 755 /var/lib/anix-build && TMPDIR=/var/lib/anix-tmp nixos-rebuild boot --flake path:<checkout>#anix --option build-dir /var/lib/anix-build",
            );
            return Ok(0);
        }
        Err(error) if error.is::<crate::checkout::MissingConfigRepo>() => {
            ui.fail(&error.to_string());
            return Ok(2);
        }
        Err(error) => return Err(error),
    };

    // A checkout reached through ANIX_ROOT may already hold the real config;
    // keep it (when it belongs to this user) instead of resetting it to the
    // fresh-image defaults.
    let (cfg, source) = choose_config(&name, &config::load_from(&root))?;
    if ui.dry_run {
        ui.note(&describe(&cfg));
        match source {
            ConfigSource::Existing => ui.would(&format!(
                "keep {}",
                root.join(config::CONFIG_RELATIVE).display()
            )),
            ConfigSource::New => ui.would(&format!(
                "write {}",
                root.join(config::CONFIG_RELATIVE).display()
            )),
        }
        ui.would(&format!(
            "run install -d -m 700 /var/lib/anix-tmp && install -d -m 755 /var/lib/anix-build && TMPDIR=/var/lib/anix-tmp nixos-rebuild boot --flake path:{}#anix --option build-dir /var/lib/anix-build",
            root.display()
        ));
        return Ok(0);
    }

    for secret in ["local/secrets", "local/secrets.yaml"] {
        if root.join(secret).exists() {
            bail!("this checkout already has secrets; refusing to provision over it");
        }
    }

    cfg.validate()?;
    if source == ConfigSource::New {
        install::write_config(ui, &root, &cfg)?;
    } else {
        ui.info(&format!(
            "keeping {}",
            root.join(config::CONFIG_RELATIVE).display()
        ));
    }

    // `nix::find` may add only the nix profile, which need not carry
    // nixos-rebuild; prefer the running system's copy when it exists.
    let rebuild = if Path::new("/run/current-system/sw/bin/nixos-rebuild").is_file() {
        "/run/current-system/sw/bin/nixos-rebuild"
    } else {
        "nixos-rebuild"
    };
    let flake = format!("path:{}#anix", root.display());
    // `/tmp` is a tmpfs and a from-source NixOS build (herdr/vscode/
    // home-manager) fills it, which shows up as SIGBUS or EIO.
    // `/var/lib/anix-build` and `/var/lib/anix-tmp` are on the root disk, and
    // their parent `/var/lib` is 0755, not world-writable: Nix refuses a
    // build directory whose parent is world-writable, which is why this lives
    // under /var/lib and not `/var/tmp`. TMPDIR covers nixos-rebuild's own
    // Python temporaries, which would otherwise still land on the tmpfs
    // `/tmp`.
    let script = format!(
        "install -d -m 700 /var/lib/anix-tmp && install -d -m 755 /var/lib/anix-build && TMPDIR=/var/lib/anix-tmp NIX_CONFIG='experimental-features = nix-command flakes' {} boot --flake {} --option build-dir /var/lib/anix-build",
        quote(rebuild),
        quote(&flake)
    );
    let ran = ui.run("sh", &["-c", &script])?;
    if !ran.ok() {
        bail!("nixos-rebuild boot failed; fix the error above and rerun the same command");
    }

    ui.ok(&format!("provisioned {name}"));
    ui.hint(&format!(
        "restart the distro, then run install.sh or `nix run …#anix -- install` as {name}"
    ));
    Ok(0)
}

fn describe(cfg: &Config) -> String {
    format!(
        "anix = {}, amac = {}, projectsDir = {}, timeZone = {}",
        cfg.anix, cfg.amac, cfg.projects_dir, cfg.time_zone
    )
}

/// Whether `id -u <name>` resolves: the account already exists.
///
/// NixOS has no `/usr/bin/id`, and a fresh image's `wsl --exec` PATH does not
/// contain `/run/current-system/sw/bin`, so the running system's copy is tried
/// absolutely first and `id` second. A probe that cannot run is not an absent
/// account: only `no such user`/`unknown user` means absent, so a broken distro
/// cannot re-provision over an existing login.
fn user_exists(name: &str) -> Result<bool> {
    let mut last_error = None;
    for program in ["/run/current-system/sw/bin/id", "id"] {
        let output = match proc::run(program, &["-u", name], Mode::Capture) {
            Ok(output) => output,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        return user_probe_result(output.success(), &output.stderr)
            .with_context(|| format!("probing {name}"));
    }
    Err(last_error
        .expect("at least one id probe was attempted")
        .context(format!("probing {name}")))
}

/// Whether an `id -u` probe failure means the account is absent. Anything else
/// (a missing distro, a missing binary, a killed process) is a probe failure,
/// not an answer. Pure, for tests.
fn user_probe_result(success: bool, stderr: &str) -> Result<bool> {
    if success {
        return Ok(true);
    }
    let text = stderr.to_ascii_lowercase();
    if text.contains("no such user") || text.contains("unknown user") {
        return Ok(false);
    }
    bail!("could not tell whether the user exists: {stderr}")
}

/// Where the config being provisioned came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigSource {
    /// A `local/anix.toml` already in the checkout, kept as it is.
    Existing,
    /// No config yet, so the fresh-image defaults are written.
    New,
}

/// Keep a checkout's existing config when it belongs to `name`, so time zone
/// and project settings survive; only an empty checkout gets defaults. A
/// config naming another account is a refusal, not an overwrite.
fn choose_config(name: &str, loaded: &config::Loaded) -> Result<(Config, ConfigSource)> {
    if loaded.path.is_none() {
        let cfg = config_for(name);
        cfg.validate()?;
        return Ok((cfg, ConfigSource::New));
    }
    if let Some(error) = &loaded.error {
        bail!("{}: {error}", config::CONFIG_RELATIVE);
    }
    let cfg = loaded.config.clone();
    cfg.validate()?;
    if cfg.anix != name {
        bail!(
            "{} configures {}, not {name}; move it aside before provisioning",
            config::CONFIG_RELATIVE,
            cfg.anix
        );
    }
    Ok((cfg, ConfigSource::Existing))
}

/// Turn a Windows account name into a Linux login. A `DOMAIN\name` prefix and
/// an `@domain` suffix are dropped, the rest is lowercased, whitespace and
/// dots become dashes, and the result is forced into `[a-z_][a-z0-9_-]*`.
fn sanitize_user(raw: &str) -> Result<String> {
    let mut rest = raw.trim();
    if let Some((_, after)) = rest.split_once('\\') {
        rest = after;
    }
    if let Some((before, _)) = rest.split_once('@') {
        rest = before;
    }

    let mut mapped = String::new();
    for ch in rest.chars() {
        let ch = ch.to_ascii_lowercase();
        if ch.is_ascii_whitespace() || ch == '.' {
            mapped.push('-');
        } else {
            mapped.push(ch);
        }
    }
    let mut collapsed = String::new();
    for ch in mapped.chars() {
        if ch == '-' && collapsed.ends_with('-') {
            continue;
        }
        collapsed.push(ch);
    }
    let trimmed = collapsed.trim_matches('-');
    let mut name = if trimmed.is_empty() {
        "anix".to_string()
    } else {
        trimmed.to_string()
    };
    if !name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_') {
        name.insert(0, 'u');
    }
    if name.chars().count() > 32 {
        name = name.chars().take(32).collect();
        name = name.trim_end_matches('-').to_string();
        if name.is_empty() {
            name = "anix".to_string();
        }
    }

    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first == '_' => {}
        _ => bail!("could not make a login name from {raw:?}"),
    }
    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-') {
        bail!("could not make a login name from {raw:?}; use letters, digits, dot, dash, or underscore");
    }
    Ok(name)
}

/// The config a fresh image gets: no Mac host yet, UTC, and projects under the
/// new user's home.
fn config_for(name: &str) -> Config {
    let mut cfg = Config::default();
    cfg.anix = name.to_string();
    cfg.amac = name.to_string();
    cfg.projects_dir = format!("/home/{name}/src");
    cfg.time_zone = "UTC".to_string();
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_domain_and_maps_separators() {
        assert_eq!(sanitize_user("DOMAIN\\John Doe").unwrap(), "john-doe");
        assert_eq!(sanitize_user("winnie@example.com").unwrap(), "winnie");
        assert_eq!(sanitize_user("Jane.Doe").unwrap(), "jane-doe");
        assert_eq!(sanitize_user("  WINONA  ").unwrap(), "winona");
    }

    #[test]
    fn prefixes_a_leading_digit_or_symbol() {
        assert_eq!(sanitize_user("123").unwrap(), "u123");
        assert_eq!(sanitize_user("-x").unwrap(), "x");
        assert_eq!(sanitize_user("_svc").unwrap(), "_svc");
    }

    #[test]
    fn falls_back_when_nothing_is_left() {
        assert_eq!(sanitize_user("").unwrap(), "anix");
        assert_eq!(sanitize_user("--").unwrap(), "anix");
        assert_eq!(sanitize_user("..").unwrap(), "anix");
        assert_eq!(sanitize_user("DOMAIN\\").unwrap(), "anix");
    }

    #[test]
    fn truncates_a_long_name_to_32_characters() {
        let long = "a".repeat(40);
        let name = sanitize_user(&long).unwrap();
        assert_eq!(name.chars().count(), 32);
        assert_eq!(name, "a".repeat(32));

        let prefixed = sanitize_user(&"1".repeat(40)).unwrap();
        assert_eq!(prefixed.chars().count(), 32);
        assert!(prefixed.starts_with("u1"));

        // A dash at the 32nd character is trimmed, not left on the login.
        let dashed = format!("{}-bbbbb", "a".repeat(31));
        assert_eq!(sanitize_user(&dashed).unwrap(), "a".repeat(31));
    }

    #[test]
    fn rejects_a_name_that_stays_unusable() {
        assert!(sanitize_user("José").is_err());
        assert!(sanitize_user("a$b").is_err());
    }

    #[test]
    fn the_config_targets_the_new_user() {
        let cfg = config_for("john-doe");
        assert_eq!(cfg.anix, "john-doe");
        assert_eq!(cfg.amac, "john-doe");
        assert_eq!(cfg.projects_dir, "/home/john-doe/src");
        assert_eq!(cfg.time_zone, "UTC");
        cfg.validate().unwrap();
    }

    fn loaded(anix: &str, time_zone: &str) -> config::Loaded {
        let mut cfg = Config::default();
        cfg.anix = anix.to_string();
        cfg.amac = anix.to_string();
        cfg.projects_dir = format!("/home/{anix}/src");
        cfg.time_zone = time_zone.to_string();
        config::Loaded {
            config: cfg,
            path: Some(Path::new("/root/.config/anix-config/local/anix.toml").to_path_buf()),
            root: None,
            error: None,
            time_zone_set: true,
        }
    }

    #[test]
    fn an_empty_checkout_gets_the_fresh_image_defaults() {
        let none = config::Loaded {
            config: Config::default(),
            path: None,
            root: None,
            error: None,
            time_zone_set: false,
        };
        let (cfg, source) = choose_config("john-doe", &none).unwrap();
        assert_eq!(source, ConfigSource::New);
        assert_eq!(cfg, config_for("john-doe"));
    }

    #[test]
    fn an_existing_config_for_the_same_user_is_kept() {
        let (cfg, source) =
            choose_config("john-doe", &loaded("john-doe", "Europe/Berlin")).unwrap();
        assert_eq!(source, ConfigSource::Existing);
        // A rerun must not reset the time zone chosen by the user's install.
        assert_eq!(cfg.time_zone, "Europe/Berlin");
    }

    #[test]
    fn a_config_for_another_user_is_a_refusal() {
        let error = choose_config("john-doe", &loaded("someone-else", "UTC")).unwrap_err();
        assert!(error.to_string().contains("someone-else"), "{error}");
        assert!(error.to_string().contains("john-doe"), "{error}");
    }

    #[test]
    fn a_broken_config_is_a_refusal() {
        let mut broken = loaded("john-doe", "UTC");
        broken.error = Some("could not parse".to_string());
        assert!(choose_config("john-doe", &broken).is_err());
    }

    #[test]
    fn an_existing_user_is_not_provisioned_again() {
        // `id -u` resolves for root on every host, so the check does not
        // depend on USER/LOGNAME (unset in the Nix build sandbox).
        assert!(user_exists("root").unwrap());
        // Only "no such user" reads as absent; a probe failure is an error,
        // never an absent login that would be provisioned over.
        assert!(!user_exists("anix-no-such-user-7f3a").unwrap());
    }

    #[test]
    fn a_user_probe_failure_is_not_an_absent_user() {
        assert_eq!(user_probe_result(true, "").unwrap(), true);
        assert_eq!(
            user_probe_result(false, "id: 'winona': no such user").unwrap(),
            false
        );
        // A missing distro or an unusable binary must stop the run with the
        // output, not look like the image's userless state.
        let error = user_probe_result(
            false,
            "There is no distribution with the supplied name.",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("no distribution"), "{error}");
        assert!(user_probe_result(false, "id: unknown user").is_ok());
    }
}
