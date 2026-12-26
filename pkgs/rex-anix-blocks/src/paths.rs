//! Runtime directory naming shared with the Lua ttt actions.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Matches `path_token` in modules/rex/ttt-lib.lua byte for byte.
pub fn path_token(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut start = bytes.len();
    while start > 0 && bytes[start - 1].is_ascii_hexdigit() {
        start -= 1;
    }
    let tail = &bytes[start..];
    if tail.len() >= 8 {
        return String::from_utf8_lossy(&tail[tail.len() - 8..]).into_owned();
    }
    // Lua's `%W` keeps ASCII letters and digits only (not underscore).
    let clean: Vec<u8> = bytes
        .iter()
        .copied()
        .filter(u8::is_ascii_alphanumeric)
        .collect();
    if clean.is_empty() {
        return "anonanon".into();
    }
    let first = &clean[..clean.len().min(4)];
    let last = &clean[clean.len().saturating_sub(4)..];
    let mut out = Vec::with_capacity(first.len() + last.len());
    out.extend_from_slice(first);
    out.extend_from_slice(last);
    String::from_utf8_lossy(&out).into_owned()
}

pub fn runtime_dir_in(home: &Path, session_id: &str, window_id: &str) -> PathBuf {
    home.join(".cache").join("anix").join("ttt").join(format!(
        "{}-{}",
        path_token(session_id),
        path_token(window_id)
    ))
}

pub fn runtime_dir(session_id: &str, window_id: &str) -> Result<PathBuf, String> {
    let home = env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "HOME is not set".to_owned())?;
    Ok(runtime_dir_in(Path::new(&home), session_id, window_id))
}

pub fn ensure_runtime_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod 700 {}: {e}", dir.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_lua_tokens() {
        let cases = [
            ("session:01a2b388-25e8-77ea-a5b6-a31a5cfb550a", "5cfb550a"),
            ("window:01a2b388-2605-7ff4-945e-e92b9fa631d7", "9fa631d7"),
            ("session:abc", "sessnabc"),
            ("window:xyz", "windwxyz"),
            ("", "anonanon"),
            ("!!!", "anonanon"),
            ("a_b_c", "abcabc"),
            ("12345678", "12345678"),
            ("abc1234567890", "34567890"),
            ("deadBEEF", "deadBEEF"),
            ("---abcd---", "abcdabcd"),
            ("xy", "xyxy"),
            ("a b c d", "abcdabcd"),
        ];
        for (input, want) in cases {
            assert_eq!(path_token(input), want, "path_token({input:?})");
        }
    }

    #[test]
    fn builds_the_runtime_directory() {
        let dir = runtime_dir_in(
            Path::new("/home/m"),
            "session:01a2b388-25e8-77ea-a5b6-a31a5cfb550a",
            "window:01a2b388-2605-7ff4-945e-e92b9fa631d7",
        );
        assert_eq!(dir, Path::new("/home/m/.cache/anix/ttt/5cfb550a-9fa631d7"));
        let other = runtime_dir_in(Path::new("/home/m"), "abc", "def");
        assert_eq!(other, Path::new("/home/m/.cache/anix/ttt/abcabc-defdef"));
    }
}
