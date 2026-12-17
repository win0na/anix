use std::env;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anix_host::inventory::{Class, Inventory};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::json::Failure;

/// Host-local feature flags, relative to the repository root. The flake reads
/// the same file; keep the key list equal.
pub const HOST_RELATIVE: &str = "local/host.toml";

/// The machine-local half of the configuration. `local/anix.toml` is shared;
/// this file is per checkout and survives `anix mac`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostFlags {
    pub tailscale: bool,
    pub rex: bool,
}

impl HostFlags {
    /// Read the flags. An absent file means both features are off, which is
    /// the normal CI and pre-install state. A parse error or an unknown key is
    /// reported with the path so the user can fix the file.
    pub fn load(root: &Path) -> Result<Self> {
        let file = path(root);
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", file.display()));
            }
        };
        Self::parse(&text).with_context(|| format!("could not parse {}", file.display()))
    }

    /// Parse a host file body. A UTF-8 BOM is accepted because the writer
    /// preserves one and Windows editors add it; every caller uses this so a
    /// Mac copy and a Linux reload agree.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let value: toml::Value = toml::from_str(text).context("invalid host.toml")?;
        let table = value.as_table().context("host.toml must be a table")?;
        for (key, value) in table {
            if key != "tailscale" && key != "rex" {
                bail!("local/host.toml has unknown keys: {key}; allowed: tailscale, rex");
            }
            if !value.is_bool() {
                bail!("local/host.toml key {key} must be true or false");
            }
        }
        Ok(Self {
            tailscale: table
                .get("tailscale")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false),
            rex: table
                .get("rex")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false),
        })
    }

    /// Write both keys through a sibling temp file and one rename. A crash
    /// must not leave a truncated host.toml that breaks the flake. Comments
    /// and blank lines survive; the two flag lines are the machine's.
    pub fn write(self, root: &Path) -> Result<()> {
        let file = path(root);
        // A dotfile manager may link host.toml. Write through the link instead
        // of replacing it with a regular file and leaving the target stale.
        let file = write_target(&file)?;
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let existing = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", file.display()));
            }
        };
        // Refuse to rewrite a file that is not already a valid flag document.
        // That keeps a malformed multi-line string from being edited line by
        // line and leaving a corrupt file behind.
        if !existing.trim().is_empty() {
            Self::parse(&existing)
                .with_context(|| format!("could not parse {}", file.display()))?;
        }
        let bom = existing.starts_with('\u{feff}');
        let existing = existing.strip_prefix('\u{feff}').unwrap_or(&existing);
        let mut contents = render(existing, self);
        if bom {
            contents.insert(0, '\u{feff}');
        }
        // Re-parse what will be written. This catches a renderer mistake such
        // as a duplicate key before the rename, not after the next reload.
        Self::parse(contents.strip_prefix('\u{feff}').unwrap_or(&contents))
            .with_context(|| format!("refusing to write an invalid {}", file.display()))?;
        let permissions = fs::metadata(&file).ok().map(|metadata| metadata.permissions());
        let temp = temp_path(&file);
        let write = || -> Result<()> {
            let mut handle = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            handle.write_all(contents.as_bytes())?;
            handle.sync_all()?;
            drop(handle);
            if let Some(permissions) = &permissions {
                fs::set_permissions(&temp, permissions.clone())?;
            }
            fs::rename(&temp, &file)?;
            if let Some(parent) = file.parent() {
                if let Ok(directory) = fs::File::open(parent) {
                    let _ = directory.sync_all();
                }
            }
            Ok(())
        };
        if let Err(error) = write() {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        Ok(())
    }
}

/// Follow symlinks so the read, temp file, and rename all touch the final
/// target. A chain is valid as long as it terminates; replacing the first link
/// with a regular file would silently break a dotfile setup.
pub(crate) fn write_target(file: &Path) -> Result<PathBuf> {
    let mut current = file.to_path_buf();
    for _ in 0..8 {
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(current);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", current.display()));
            }
        };
        if !metadata.file_type().is_symlink() {
            return Ok(current);
        }
        let link = fs::read_link(&current)
            .with_context(|| format!("could not read the link {}", current.display()))?;
        current = if link.is_absolute() {
            link
        } else {
            current
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(link)
        };
    }
    bail!("too many symbolic links resolving {}", file.display());
}

/// Rewrite the two known keys and leave comments/blank lines in place. A key
/// line keeps a trailing `#`/`;` comment. Unknown keys cannot reach here:
/// `load` rejects them before any writer runs.
fn render(existing: &str, flags: HostFlags) -> String {
    let ending = if existing.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::new();
    let mut saw_tailscale = false;
    let mut saw_rex = false;
    for line in existing.split_inclusive('\n') {
        let raw = line.strip_suffix('\n').unwrap_or(line);
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(replaced) = replace_key_line(raw, "tailscale", flags.tailscale) {
            out.push_str(&replaced);
            out.push_str(ending);
            saw_tailscale = true;
        } else if let Some(replaced) = replace_key_line(raw, "rex", flags.rex) {
            out.push_str(&replaced);
            out.push_str(ending);
            saw_rex = true;
        } else {
            // Comments, blank lines, and any line `load` accepted but this
            // renderer does not rewrite survive.
            out.push_str(raw);
            out.push_str(ending);
        }
    }
    if !saw_tailscale {
        out.push_str(&format!("tailscale = {}{ending}", flags.tailscale));
    }
    if !saw_rex {
        out.push_str(&format!("rex = {}{ending}", flags.rex));
    }
    out
}

fn replace_key_line(line: &str, key: &str, value: bool) -> Option<String> {
    let (found, rest) = line.split_once('=')?;
    let found = found.trim();
    let found = found
        .strip_prefix('"')
        .and_then(|quoted| quoted.strip_suffix('"'))
        .or_else(|| {
            found
                .strip_prefix('\'')
                .and_then(|quoted| quoted.strip_suffix('\''))
        })
        .unwrap_or(found);
    if found != key {
        return None;
    }
    let comment = rest
        .find(|character: char| character == '#' || character == ';')
        .map(|index| rest[index..].trim())
        .filter(|comment| !comment.is_empty());
    Some(match comment {
        Some(comment) => format!("{key} = {value} {comment}"),
        None => format!("{key} = {value}"),
    })
}

fn temp_path(file: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    file.with_file_name(format!(
        ".host.toml.{}.{}.tmp",
        std::process::id(),
        stamp
    ))
}

pub fn path(root: &Path) -> PathBuf {
    root.join(HOST_RELATIVE)
}

/// The host one command was told to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTarget {
    /// The inventory host name.
    pub name: String,
    /// Whether this is the machine the command runs on, not a remote host.
    pub local: bool,
}

impl HostTarget {
    /// Validate the name and compare it with this machine.
    pub fn new(name: &str) -> Result<Self, Failure> {
        validate_name(name)?;
        Ok(Self {
            name: name.to_string(),
            local: name == local_host(),
        })
    }
}

/// The inventory name rule without the reserved-name check. The WSL machine
/// still calls itself `anix` while the inventory migration is in progress, so
/// that legacy name is accepted here; the inventory schema rejects it only
/// when it is declared as an entry.
pub fn validate_name(name: &str) -> Result<(), Failure> {
    anix_host::inventory::check_host_name_shape(name)
        .map_err(|error| Failure::usage(error.to_string()))
}

/// The host named by the arguments: `--host` wins, then `ANIX_HOST`. An empty
/// environment value is unset, not a host named "".
pub fn select_host(explicit: Option<&str>, environment: Option<&str>) -> Option<String> {
    explicit
        .map(str::to_string)
        .or_else(|| environment.filter(|value| !value.is_empty()).map(str::to_string))
}

/// Resolve one host with the shared precedence: the explicit argument, then a
/// non-empty `ANIX_HOST`, then `default`, then this machine.
pub fn resolve_host(
    explicit: Option<&str>,
    environment: Option<&str>,
    default: Option<&str>,
) -> Result<HostTarget, Failure> {
    let name = select_host(explicit, environment)
        .or_else(|| default.map(str::to_string))
        .unwrap_or_else(local_host);
    HostTarget::new(&name)
}

/// The host of a command that acts on this machine by default: `--host`, then
/// `ANIX_HOST`, then the active default, checked against the merged inventory.
pub fn resolve(explicit: Option<&str>) -> Result<HostTarget, Failure> {
    let default = default_host()?;
    resolve_with_default(explicit, &default)
}

/// `resolve` with a command-specific default, such as the Mac host for
/// `anix mac` rather than this machine. Only a host the caller named is checked
/// against the inventory; the configured default keeps its existing behavior.
pub fn resolve_with_default(explicit: Option<&str>, default: &str) -> Result<HostTarget, Failure> {
    let environment = env::var("ANIX_HOST").ok();
    let selected = select_host(explicit, environment.as_deref());
    let target = resolve_host(selected.as_deref(), None, Some(default))?;
    if selected.is_some() {
        check_declared(&target.name)?;
    }
    Ok(target)
}

/// The active default: this machine's merged-inventory entry when the config
/// checkout declares one, else the existing local default (`anix`/`amac`).
pub fn default_host() -> Result<String, Failure> {
    Ok(read_inventory()?
        .as_ref()
        .and_then(local_entry)
        .unwrap_or_else(legacy_local_host))
}

/// The name this machine has in the merged inventory, or the legacy name.
pub fn local_host() -> String {
    read_inventory()
        .ok()
        .flatten()
        .and_then(|inventory| local_entry(&inventory))
        .unwrap_or_else(legacy_local_host)
}

/// The existing local default from the platform alone.
fn legacy_local_host() -> String {
    crate::probe::host(env::consts::OS).to_string()
}

/// The class an inventory entry for this machine would use.
fn local_class() -> Option<Class> {
    match env::consts::OS {
        "macos" => Some(Class::Darwin),
        "ios" => Some(Class::Ios),
        "windows" => Some(Class::Windows),
        "linux" if crate::probe::is_wsl() => Some(Class::NixosWsl),
        "linux" => Some(Class::Nixos),
        _ => None,
    }
}

/// This machine's entry: an exact legacy-name match, else the only entry of
/// the platform's class. Several entries of one class are ambiguous and fall
/// back to the legacy default.
fn local_entry(inventory: &Inventory) -> Option<String> {
    local_entry_in(inventory, &legacy_local_host(), local_class())
}

fn local_entry_in(inventory: &Inventory, legacy: &str, class: Option<Class>) -> Option<String> {
    if inventory.host(legacy).is_some() {
        return Some(legacy.to_string());
    }
    let class = class?;
    let mut matches = inventory
        .hosts
        .iter()
        .filter(|host| host.class == class);
    let first = matches.next()?;
    matches.next().is_none().then(|| first.name.clone())
}

/// The merged inventory of the config checkout, when one is readable.
fn read_inventory() -> Result<Option<Inventory>, Failure> {
    let cwd = env::current_dir().map_err(|error| {
        Failure::usage(format!("could not read the working directory: {error}"))
    })?;
    let Some(root) = crate::config::checkout_root(&cwd) else {
        return Ok(None);
    };
    crate::ios::merged_inventory(&root)
}

/// The inventory class of `name`, when the config checkout declares it.
pub fn class(name: &str) -> Option<Class> {
    read_inventory()
        .ok()
        .flatten()?
        .host(name)
        .map(|host| host.class)
}

/// An unknown host is a usage error once an inventory can answer. The legacy
/// local name stays valid while this machine still uses it.
fn check_declared(name: &str) -> Result<(), Failure> {
    let Some(inventory) = read_inventory()? else {
        return Ok(());
    };
    let hosts: Vec<String> = inventory
        .hosts
        .iter()
        .map(|host| host.name.clone())
        .collect();
    if hosts.iter().any(|host| host == name) || name == legacy_local_host() {
        return Ok(());
    }
    Err(Failure::usage(format!(
        "unknown host {name}; valid hosts: {}",
        crate::ios::listed(&hosts)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn tempdir() -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("anix-cli-host-{}-{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("local")).unwrap();
        dir
    }

    #[test]
    fn an_absent_file_means_both_off() {
        let dir = tempdir();
        assert_eq!(HostFlags::load(&dir).unwrap(), HostFlags::default());
        assert!(!HostFlags::default().tailscale);
        assert!(!HostFlags::default().rex);
    }

    #[test]
    fn reads_both_keys() {
        let dir = tempdir();
        fs::write(path(&dir), "tailscale = true\nrex = true\n").unwrap();
        assert_eq!(
            HostFlags::load(&dir).unwrap(),
            HostFlags {
                tailscale: true,
                rex: true
            }
        );
    }

    #[test]
    fn an_unknown_key_names_the_path() {
        let dir = tempdir();
        fs::write(path(&dir), "tailscale = true\nextra = true\n").unwrap();
        let error = HostFlags::load(&dir).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("host.toml"), "{message}");
        assert!(message.contains("unknown"), "{message}");
    }

    #[test]
    fn a_roundtrip_writes_both_keys() {
        let dir = tempdir();
        let flags = HostFlags {
            tailscale: true,
            rex: false,
        };
        flags.write(&dir).unwrap();
        assert_eq!(HostFlags::load(&dir).unwrap(), flags);
        let text = fs::read_to_string(path(&dir)).unwrap();
        assert!(text.contains("tailscale = true"), "{text}");
        assert!(text.contains("rex = false"), "{text}");
    }

    #[test]
    fn a_rewrite_keeps_comments_and_blank_lines() {
        let dir = tempdir();
        fs::write(
            path(&dir),
            "# machine-local flags\n\ntailscale = false # Tailscale node\nrex = true\n",
        )
        .unwrap();
        let flags = HostFlags {
            tailscale: true,
            rex: false,
        };
        flags.write(&dir).unwrap();
        let text = fs::read_to_string(path(&dir)).unwrap();
        assert_eq!(
            text,
            "# machine-local flags\n\ntailscale = true # Tailscale node\nrex = false\n"
        );
    }

    #[test]
    fn a_crlf_bom_file_keeps_its_ending() {
        let dir = tempdir();
        fs::write(path(&dir), "\u{feff}tailscale = false\r\n# keep\r\n").unwrap();
        let flags = HostFlags {
            tailscale: true,
            rex: true,
        };
        flags.write(&dir).unwrap();
        assert_eq!(
            fs::read_to_string(path(&dir)).unwrap(),
            "\u{feff}tailscale = true\r\n# keep\r\nrex = true\r\n"
        );
    }

    #[test]
    fn parse_accepts_a_bom_and_rejects_unknown_keys() {
        assert_eq!(
            HostFlags::parse("\u{feff}tailscale = true\n").unwrap(),
            HostFlags {
                tailscale: true,
                rex: false
            }
        );
        let error = HostFlags::parse("unknown = true\n").unwrap_err();
        assert!(
            error.to_string().contains("allowed: tailscale, rex"),
            "{error:#}"
        );
    }

    #[test]
    fn a_rewrite_refuses_a_file_that_does_not_parse() {
        let dir = tempdir();
        fs::write(path(&dir), "tailscale = \"\"\"true\"\"\"\n").unwrap();
        assert!(HostFlags {
            tailscale: true,
            rex: false,
        }
        .write(&dir)
        .is_err());
    }

    #[test]
    fn a_rewrite_keeps_the_existing_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir();
        fs::write(path(&dir), "tailscale = false\nrex = false\n").unwrap();
        fs::set_permissions(path(&dir), fs::Permissions::from_mode(0o600)).unwrap();
        HostFlags {
            tailscale: true,
            rex: true,
        }
        .write(&dir)
        .unwrap();
        assert_eq!(
            fs::metadata(path(&dir)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_missing_key_defaults_to_false() {
        let dir = tempdir();
        fs::write(path(&dir), "tailscale = true\n").unwrap();
        assert_eq!(
            HostFlags::load(&dir).unwrap(),
            HostFlags {
                tailscale: true,
                rex: false
            }
        );
    }

    #[test]
    fn single_quoted_keys_are_replaced_not_duplicated() {
        let dir = tempdir();
        fs::write(path(&dir), "'tailscale' = false\n'rex' = false\n").unwrap();
        HostFlags {
            tailscale: true,
            rex: true,
        }
        .write(&dir)
        .unwrap();
        assert_eq!(
            HostFlags::load(&dir).unwrap(),
            HostFlags {
                tailscale: true,
                rex: true
            }
        );
        let text = fs::read_to_string(path(&dir)).unwrap();
        assert_eq!(text.matches("tailscale").count(), 1, "{text}");
        assert_eq!(text.matches("rex").count(), 1, "{text}");
    }

    #[test]
    fn a_symlinked_file_is_written_through() {
        use std::os::unix::fs::symlink;
        let dir = tempdir();
        let target = dir.join("dotfiles-host.toml");
        fs::write(&target, "tailscale = false\nrex = false\n").unwrap();
        symlink(&target, path(&dir)).unwrap();
        HostFlags {
            tailscale: true,
            rex: true,
        }
        .write(&dir)
        .unwrap();
        assert!(fs::symlink_metadata(path(&dir))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            HostFlags::parse(&fs::read_to_string(&target).unwrap()).unwrap(),
            HostFlags {
                tailscale: true,
                rex: true
            }
        );
    }

    #[test]
    fn a_chain_of_symlinks_is_written_through_to_the_end() {
        use std::os::unix::fs::symlink;
        let dir = tempdir();
        let target = dir.join("private-host.toml");
        let middle = dir.join("dotfiles-host.toml");
        fs::write(&target, "tailscale = false\nrex = false\n").unwrap();
        symlink(&target, &middle).unwrap();
        symlink(&middle, path(&dir)).unwrap();
        HostFlags {
            tailscale: true,
            rex: true,
        }
        .write(&dir)
        .unwrap();
        assert!(fs::symlink_metadata(path(&dir))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(fs::symlink_metadata(&middle).unwrap().file_type().is_symlink());
        assert_eq!(
            HostFlags::parse(&fs::read_to_string(&target).unwrap()).unwrap(),
            HostFlags {
                tailscale: true,
                rex: true
            }
        );
    }

    fn inventory(entries: &str) -> Inventory {
        anix_host::inventory::parse(&format!("version = 1\n{entries}")).unwrap()
    }

    const AWSL: &str = "[[hosts]]\nname = \"awsl\"\nclass = \"nixos-wsl\"\n\
        system = \"x86_64-linux\"\nroles = []\n";
    const AMAC: &str = "[[hosts]]\nname = \"amac\"\nclass = \"darwin\"\n\
        system = \"aarch64-darwin\"\nroles = []\n";

    #[test]
    fn the_explicit_host_wins_over_the_environment() {
        assert_eq!(
            resolve_host(Some("amac"), Some("anix"), Some("anix"))
                .unwrap()
                .name,
            "amac"
        );
        assert_eq!(
            resolve_host(None, Some("amac"), Some("anix")).unwrap().name,
            "amac"
        );
        assert_eq!(resolve_host(None, None, Some("amac")).unwrap().name, "amac");
    }

    #[test]
    fn an_empty_environment_value_is_ignored() {
        assert_eq!(select_host(None, Some("")), None);
        assert_eq!(
            resolve_host(None, Some(""), Some("anix")).unwrap().name,
            "anix"
        );
        assert_eq!(
            resolve_host(Some("amac"), Some(""), None).unwrap().name,
            "amac"
        );
    }

    #[test]
    fn an_invalid_host_name_is_a_usage_error() {
        for name in ["", "a", "1phone", "Aphone", "aphone-", "a phone"] {
            let failure = resolve_host(Some(name), None, None).unwrap_err();
            assert_eq!(failure.code, crate::json::USAGE, "{name}");
        }
    }

    #[test]
    fn the_legacy_anix_name_is_accepted() {
        let target = resolve_host(Some("anix"), None, None).unwrap();
        assert_eq!(target.name, "anix");
        assert_eq!(target.local, "anix" == local_host());
    }

    #[test]
    fn a_target_is_local_only_for_this_machine() {
        let local = local_host();
        assert!(resolve_host(Some(&local), None, None).unwrap().local);
        let remote = if local == "anix" { "amac" } else { "anix" };
        assert!(!resolve_host(Some(remote), None, None).unwrap().local);
    }

    #[test]
    fn the_inventory_entry_for_this_machine_is_the_default() {
        // An exact legacy-name match wins over the class.
        assert_eq!(
            local_entry_in(&inventory(AMAC), "amac", Some(Class::Nixos)),
            Some("amac".to_string())
        );
        // Otherwise the single entry of this platform's class.
        assert_eq!(
            local_entry_in(&inventory(AWSL), "anix", Some(Class::NixosWsl)),
            Some("awsl".to_string())
        );
        // No entry of the class, no class, or several candidates: no default.
        assert_eq!(
            local_entry_in(&inventory(AWSL), "anix", Some(Class::Darwin)),
            None
        );
        assert_eq!(local_entry_in(&inventory(AWSL), "anix", None), None);
        assert_eq!(
            local_entry_in(
                &inventory(&format!("{AWSL}{AWSL}")),
                "anix",
                Some(Class::NixosWsl)
            ),
            None
        );
        assert_eq!(local_entry_in(&Inventory::default(), "anix", None), None);
    }
}
