use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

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
        toml::from_str(text.strip_prefix('\u{feff}').unwrap_or(text))
            .context("invalid host.toml")
    }

    /// Write both keys through a sibling temp file and one rename. A crash
    /// must not leave a truncated host.toml that breaks the flake. Comments
    /// and blank lines survive; the two flag lines are the machine's.
    pub fn write(self, root: &Path) -> Result<()> {
        let file = path(root);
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
            Self::parse(&existing)?;
        }
        let bom = existing.starts_with('\u{feff}');
        let existing = existing.strip_prefix('\u{feff}').unwrap_or(&existing);
        let mut contents = render(existing, self);
        if bom {
            contents.insert(0, '\u{feff}');
        }
        let permissions = fs::metadata(&file).ok().map(|metadata| metadata.permissions());
        let temp = temp_path(&file);
        let write = || -> Result<()> {
            let mut handle = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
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
            // renderer does not rewrite (a quoted key, for example) survive.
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
        assert!(HostFlags::parse("unknown = true\n").is_err());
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
}
