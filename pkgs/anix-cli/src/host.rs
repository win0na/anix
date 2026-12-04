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
        toml::from_str(&text).with_context(|| format!("could not parse {}", file.display()))
    }

    /// Write both keys through a sibling temp file and one rename. A crash
    /// must not leave a truncated host.toml that breaks the flake. Comments
    /// and blank lines survive; the two flag lines are the machine's.
    pub fn write(self, root: &Path) -> Result<()> {
        let file = path(root);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let existing = fs::read_to_string(&file).unwrap_or_default();
        let contents = render(&existing, self);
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
            fs::rename(&temp, &file)?;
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
    let mut out = String::new();
    let mut saw_tailscale = false;
    let mut saw_rex = false;
    for line in existing.lines() {
        let trimmed = line.trim_start();
        if let Some(replaced) = replace_key_line(line, "tailscale", flags.tailscale) {
            out.push_str(&replaced);
            out.push('\n');
            saw_tailscale = true;
        } else if let Some(replaced) = replace_key_line(line, "rex", flags.rex) {
            out.push_str(&replaced);
            out.push('\n');
            saw_rex = true;
        } else if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !saw_tailscale {
        out.push_str(&format!("tailscale = {}\n", flags.tailscale));
    }
    if !saw_rex {
        out.push_str(&format!("rex = {}\n", flags.rex));
    }
    out
}

fn replace_key_line(line: &str, key: &str, value: bool) -> Option<String> {
    let (found, rest) = line.split_once('=')?;
    if found.trim() != key {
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
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    file.with_file_name(format!(
        ".host.toml.{}.{}.tmp",
        std::process::id(),
        n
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
