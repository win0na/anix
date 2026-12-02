use std::path::Path;

use anyhow::{bail, Result};

use crate::config::{self, Config};
use crate::install;
use crate::nix;
use crate::proc;
use crate::ui::{quote, Ui};

/// Create the first non-root user in a fresh NixOS-WSL image, write its
/// config, and boot the switch. Runs as root and touches nothing else: no
/// secrets, keys, Mac phase, or user install.
pub fn run(ui: &Ui, raw: &str) -> Result<u8> {
    if proc::probe("id", &["-u"]).as_deref() != Some("0") {
        ui.fail("--provision-user must run as root inside a fresh NixOS-WSL image");
        ui.note("run `anix install` as the user instead");
        return Ok(1);
    }
    if !Path::new("/etc/NIXOS").exists() {
        ui.fail("this is not a NixOS image");
        ui.note("run `anix install` as the user instead");
        return Ok(1);
    }
    if !crate::probe::is_wsl() {
        ui.fail("this NixOS host is not WSL");
        ui.note("run `anix install` as the user instead");
        return Ok(1);
    }

    let name = sanitize_user(raw)?;
    ui.info(&format!(
        "provisioning Linux user {name} (Windows user {raw})"
    ));

    let _ = nix::find();

    let Some(root) = crate::checkout::ensure(ui)? else {
        let cfg = config_for(&name);
        ui.note(&describe(&cfg));
        ui.note(&format!("would write {}", config::CONFIG_RELATIVE));
        ui.note(
            "would run install -d -m 700 /var/lib/anix-tmp && install -d -m 755 /var/lib/anix-build && TMPDIR=/var/lib/anix-tmp nixos-rebuild boot --flake path:<checkout>#anix --option build-dir /var/lib/anix-build",
        );
        return Ok(0);
    };

    let cfg = config_for(&name);
    if ui.dry_run {
        ui.note(&describe(&cfg));
        ui.note(&format!(
            "would write {}",
            root.join(config::CONFIG_RELATIVE).display()
        ));
        ui.note(&format!(
            "would run install -d -m 700 /var/lib/anix-tmp && install -d -m 755 /var/lib/anix-build && TMPDIR=/var/lib/anix-tmp nixos-rebuild boot --flake path:{}#anix --option build-dir /var/lib/anix-build",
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
    install::write_config(ui, &root, &cfg)?;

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
    ui.note(&format!(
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
}
