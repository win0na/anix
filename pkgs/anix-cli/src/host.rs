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
    /// must not leave a truncated host.toml that breaks the flake.
    pub fn write(self, root: &Path) -> Result<()> {
        let file = path(root);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let contents = format!("tailscale = {}\nrex = {}\n", self.tailscale, self.rex);
        let temp = file.with_extension("toml.tmp");
        let write = || -> Result<()> {
            let mut handle = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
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
