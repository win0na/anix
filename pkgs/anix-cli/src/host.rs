use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Host-local feature flags, relative to the repository root. The flake reads
/// the same file; keep the key list equal.
pub const HOST_RELATIVE: &str = "local/host.toml";

/// Which Tailscale process owns the macOS host node. The daemon is the
/// nix-darwin service (and the default when the key is absent); the app is
/// the standalone Tailscale.app GUI. Linux hosts ignore this key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TailscaleBackend {
    App,
    #[default]
    Daemon,
}

impl TailscaleBackend {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "app" => Some(Self::App),
            "daemon" => Some(Self::Daemon),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Daemon => "daemon",
        }
    }
}

/// The machine-local half of the configuration. `local/anix.toml` is shared;
/// this file is per checkout and survives `anix mac`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostFlags {
    pub tailscale: bool,
    pub rex: bool,
    /// Absent means the legacy daemon backend. `anix install` writes `"app"`
    /// on a fresh Mac when standalone Tailscale.app is already installed.
    pub tailscale_backend: Option<TailscaleBackend>,
}

impl HostFlags {
    /// The effective macOS backend. An absent key keeps the historical
    /// nix-darwin daemon so existing checkouts do not change behavior.
    pub fn backend(&self) -> TailscaleBackend {
        self.tailscale_backend.unwrap_or_default()
    }

    /// True when host Tailscale is on and the Mac must use Tailscale.app.
    pub fn uses_tailscale_app(&self) -> bool {
        self.tailscale && self.backend() == TailscaleBackend::App
    }

    /// True when host Tailscale is on and the Mac must use the nix-darwin
    /// daemon (Linux hosts ignore the backend field).
    pub fn uses_tailscale_daemon(&self) -> bool {
        self.tailscale && self.backend() == TailscaleBackend::Daemon
    }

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
            match key.as_str() {
                "tailscale" | "rex" => {
                    if !value.is_bool() {
                        bail!("local/host.toml key {key} must be true or false");
                    }
                }
                "tailscaleBackend" => {
                    let Some(text) = value.as_str() else {
                        bail!("local/host.toml key tailscaleBackend must be \"app\" or \"daemon\"");
                    };
                    if TailscaleBackend::parse(text).is_none() {
                        bail!("local/host.toml key tailscaleBackend must be \"app\" or \"daemon\"");
                    }
                }
                _ => bail!(
                    "local/host.toml has unknown keys: {key}; allowed: tailscale, tailscaleBackend, rex"
                ),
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
            tailscale_backend: table
                .get("tailscaleBackend")
                .and_then(toml::Value::as_str)
                .and_then(TailscaleBackend::parse),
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
    let mut saw_backend = false;
    for line in existing.split_inclusive('\n') {
        let raw = line.strip_suffix('\n').unwrap_or(line);
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(replaced) = replace_key_line(raw, "tailscale", flags.tailscale) {
            out.push_str(&replaced);
            out.push_str(ending);
            saw_tailscale = true;
        } else if key_matches(raw, "tailscaleBackend") {
            saw_backend = true;
            if let Some(backend) = flags.tailscale_backend {
                let replaced = replace_key_line_str(
                    raw,
                    "tailscaleBackend",
                    &format!("\"{}\"", backend.as_str()),
                )
                .unwrap_or_else(|| raw.to_string());
                out.push_str(&replaced);
            } else {
                // A missing field means the legacy daemon default. Do not
                // erase an explicit key the caller did not carry forward.
                out.push_str(raw);
            }
            out.push_str(ending);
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
    if !saw_backend {
        if let Some(backend) = flags.tailscale_backend {
            out.push_str(&format!(
                "tailscaleBackend = \"{}\"{ending}",
                backend.as_str()
            ));
        }
    }
    out
}

fn normalized_key(line: &str) -> Option<&str> {
    let (found, _) = line.split_once('=')?;
    let found = found.trim();
    Some(
        found
            .strip_prefix('"')
            .and_then(|quoted| quoted.strip_suffix('"'))
            .or_else(|| {
                found
                    .strip_prefix('\'')
                    .and_then(|quoted| quoted.strip_suffix('\''))
            })
            .unwrap_or(found),
    )
}

fn key_matches(line: &str, key: &str) -> bool {
    normalized_key(line) == Some(key)
}

fn replace_key_line(line: &str, key: &str, value: bool) -> Option<String> {
    replace_key_line_str(line, key, &value.to_string())
}

fn replace_key_line_str(line: &str, key: &str, rendered: &str) -> Option<String> {
    if !key_matches(line, key) {
        return None;
    }
    let (_, rest) = line.split_once('=')?;
    let comment = rest
        .find(|character: char| character == '#' || character == ';')
        .map(|index| rest[index..].trim())
        .filter(|comment| !comment.is_empty());
    Some(match comment {
        Some(comment) => format!("{key} = {rendered} {comment}"),
        None => format!("{key} = {rendered}"),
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
                rex: true,
                tailscale_backend: None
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
            tailscale_backend: None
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
            tailscale_backend: None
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
            tailscale_backend: None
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
                rex: false,
                tailscale_backend: None
            }
        );
        let error = HostFlags::parse("unknown = true\n").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("allowed: tailscale, tailscaleBackend, rex"),
            "{error:#}"
        );
    }

    #[test]
    fn tailscale_backend_parses_defaults_and_roundtrips() {
        assert_eq!(
            HostFlags::parse("tailscale = true\nrex = true\n")
                .unwrap()
                .backend(),
            TailscaleBackend::Daemon
        );
        let flags = HostFlags::parse(
            "tailscale = true\ntailscaleBackend = \"app\" # GUI\nrex = true\n",
        )
        .unwrap();
        assert_eq!(flags.tailscale_backend, Some(TailscaleBackend::App));
        assert!(flags.uses_tailscale_app());
        assert!(!flags.uses_tailscale_daemon());

        let dir = tempdir();
        fs::write(
            path(&dir),
            "tailscale = true\ntailscaleBackend = \"app\" # GUI\nrex = true\n",
        )
        .unwrap();
        flags.write(&dir).unwrap();
        let text = fs::read_to_string(path(&dir)).unwrap();
        assert!(
            text.contains("tailscaleBackend = \"app\" # GUI"),
            "{text}"
        );
        assert_eq!(HostFlags::load(&dir).unwrap(), flags);

        // Writing a fresh file with a backend appends the quoted key.
        let dir = tempdir();
        HostFlags {
            tailscale: true,
            rex: false,
            tailscale_backend: Some(TailscaleBackend::App)
        }
        .write(&dir)
        .unwrap();
        let text = fs::read_to_string(path(&dir)).unwrap();
        assert!(text.contains("tailscaleBackend = \"app\""), "{text}");
        assert_eq!(
            HostFlags::load(&dir).unwrap().tailscale_backend,
            Some(TailscaleBackend::App)
        );
    }

    #[test]
    fn an_invalid_tailscale_backend_is_rejected() {
        for text in [
            "tailscaleBackend = \"service\"\n",
            "tailscaleBackend = true\n",
        ] {
            let error = HostFlags::parse(text).unwrap_err();
            assert!(
                format!("{error:#}").contains("tailscaleBackend"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn a_rewrite_refuses_a_file_that_does_not_parse() {
        let dir = tempdir();
        fs::write(path(&dir), "tailscale = \"\"\"true\"\"\"\n").unwrap();
        assert!(HostFlags {
            tailscale: true,
            rex: false,
            tailscale_backend: None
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
            tailscale_backend: None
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
                rex: false,
                tailscale_backend: None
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
            tailscale_backend: None
        }
        .write(&dir)
        .unwrap();
        assert_eq!(
            HostFlags::load(&dir).unwrap(),
            HostFlags {
                tailscale: true,
                rex: true,
                tailscale_backend: None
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
            tailscale_backend: None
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
                rex: true,
                tailscale_backend: None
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
            tailscale_backend: None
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
                rex: true,
                tailscale_backend: None
            }
        );
    }
}
