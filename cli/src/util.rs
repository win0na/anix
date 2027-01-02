use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

pub fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

/// Build a command, optionally prepending a fake bin directory to PATH for
/// tests. This never mutates the parent process environment.
pub fn command(program: &str, bin_dir: Option<&Path>) -> Command {
    let mut command = Command::new(program);
    if let Some(dir) = bin_dir {
        let old = env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![dir.as_os_str().to_os_string()];
        paths.extend(env::split_paths(&old).map(|path| path.into_os_string()));
        if let Ok(joined) = env::join_paths(paths) {
            command.env("PATH", joined);
        }
    }
    command
}

pub fn find_in_path(program: &str, bin_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = bin_dir {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn summarize_output(stderr: &[u8], stdout: &[u8]) -> String {
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(stderr),
        String::from_utf8_lossy(stdout)
    );
    let lines: Vec<&str> = combined
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("warning:"))
        .collect();
    if lines.is_empty() {
        return "no error output".to_string();
    }
    let start = lines
        .iter()
        .position(|line| line.starts_with("error:"))
        .unwrap_or(lines.len().saturating_sub(8));
    let tail = &lines[start..];
    let selected = if tail.len() > 12 {
        &tail[tail.len() - 12..]
    } else {
        tail
    };
    selected.join("\n")
}

pub fn create_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting permissions on {}", path.display()))?;
    }
    Ok(())
}

pub fn write_private_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("creating private file {}", path.display()))?;
    if let Err(err) = file.write_all(bytes).and_then(|_| file.flush()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(err).with_context(|| format!("writing {}", path.display()));
    }
    drop(file);
    set_private_permissions(path)?;
    Ok(())
}

pub fn write_private_replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        if !parent.exists() {
            bail!("parent directory {} does not exist", parent.display());
        }
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}", unique_suffix()));
    write_private_new(&temp, bytes)?;
    if let Err(err) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(err).with_context(|| format!("replacing {}", path.display()));
    }
    set_private_permissions(path)?;
    Ok(())
}

pub fn set_private_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting permissions on {}", path.display()))?;
    }
    Ok(())
}

pub fn is_private_file(path: &Path) -> Option<bool> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode() & 0o077 == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        Some(true)
    }
}

pub fn mode_string(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(format!("{:04o}", meta.permissions().mode() & 0o777))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

pub fn write_replaced(path: &Path, content: &str) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        if !parent.exists() {
            bail!("parent directory {} does not exist", parent.display());
        }
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}", unique_suffix()));
    fs::write(&temp, content).with_context(|| format!("writing {}", temp.display()))?;
    if let Err(err) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(err).with_context(|| format!("replacing {}", path.display()));
    }
    Ok(())
}

pub fn random_bytes(len: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    let mut file = fs::File::open("/dev/urandom").context("opening /dev/urandom")?;
    file.read_exact(&mut bytes)
        .context("reading random bytes from /dev/urandom")?;
    Ok(bytes)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn require_confirmation(description: &str, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    if dry_run || yes {
        return Ok(());
    }
    if json || !io::stdin().is_terminal() {
        bail!(
            "confirmation required for {description}; pass --yes (or --dry-run to preview without changes)"
        );
    }
    prompt(description)
}

/// Prompt only for interactive humans. Non-interactive and JSON callers are
/// not blocked for non-destructive setup actions.
pub fn prompt_if_interactive(
    description: &str,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<()> {
    if dry_run || yes || json || !io::stdin().is_terminal() {
        return Ok(());
    }
    prompt(description)
}

fn prompt(description: &str) -> Result<()> {
    print!("Apply {description}? [y/N] ");
    io::stdout().flush().ok();
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .context("reading confirmation from stdin")?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => bail!("aborted: no changes applied"),
    }
}

pub fn render_command_arg(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,~#".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub fn looks_sops_encrypted(content: &str) -> bool {
    content.contains("ENC[")
        || content
            .lines()
            .any(|line| line.trim_start().starts_with("sops:"))
        || content.contains("sops_version:")
        || content.contains("mac:")
}
