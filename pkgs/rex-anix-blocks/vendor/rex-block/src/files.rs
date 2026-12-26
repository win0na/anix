//! Paths as people write them, and the files in a folder.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// Folders with many files that are never the user's own.
const SKIP: [&str; 3] = ["node_modules", "target", "__pycache__"];
const MOST: usize = 20_000;

/// Replaces a leading `~` with the home folder.
pub fn expand(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            let home = env::var_os("HOME").unwrap_or_default();
            PathBuf::from(home).join(rest.trim_start_matches('/'))
        }
        _ => path.into(),
    }
}

/// Writes the home folder as `~`, to save room.
pub fn shorten(path: &str) -> String {
    let home = env::var("HOME").unwrap_or_default();
    match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

/// Lists the wanted files in a folder and its subfolders, as paths relative to the folder.
/// Numbers in names are sorted by value. Leaves out hidden files, and does not follow
/// symbolic links, because they can form loops.
pub fn find(dir: &Path, wanted: impl Fn(&Path) -> bool) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(next) = dirs.pop() {
        let entries = match fs::read_dir(&next) {
            Ok(entries) => entries,
            Err(e) if next == dir => return Err(format!("{}: {e}", dir.display())),
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            let name = name.to_string_lossy();
            match entry.file_type() {
                _ if name.starts_with('.') => {}
                Ok(t) if t.is_dir() && !SKIP.contains(&&*name) => dirs.push(path),
                Ok(t) if t.is_file() && wanted(&path) => {
                    let short = path.strip_prefix(dir).unwrap_or(&path);
                    found.push(short.to_string_lossy().into_owned());
                }
                _ => {}
            }
        }
        if found.len() >= MOST {
            break;
        }
    }
    found.sort_by(|a, b| compare(a, b));
    Ok(found)
}

/// Compares names without regard to case, and numbers in them by value, so that "2" comes
/// before "10".
pub fn compare(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let mut number = [String::new(), String::new()];
                for (chars, digits) in [&mut x, &mut y].into_iter().zip(&mut number) {
                    while let Some(d) = chars.next_if(char::is_ascii_digit) {
                        if d != '0' || !digits.is_empty() {
                            digits.push(d);
                        }
                    }
                }
                let [p, q] = number;
                match p.len().cmp(&q.len()).then(p.cmp(&q)) {
                    Ordering::Equal => {}
                    other => return other,
                }
            }
            (Some(p), Some(q)) => {
                match p.to_lowercase().cmp(q.to_lowercase()) {
                    Ordering::Equal => {}
                    other => return other,
                }
                x.next();
                y.next();
            }
            (p, q) => return p.is_some().cmp(&q.is_some()).then_with(|| a.cmp(b)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_home_folder_as_a_tilde() {
        let full = expand("~/data/a.csv");
        assert!(!full.starts_with("~"));
        assert_eq!(shorten(&full.to_string_lossy()), "~/data/a.csv");
        assert_eq!(shorten("/elsewhere"), "/elsewhere");
        assert_eq!(expand("~other"), PathBuf::from("~other"));
    }

    #[test]
    fn sorts_numbers_by_value() {
        let mut names = [
            "10 b",
            "2 c",
            "a",
            "B",
            "02 b",
            "x100000000000000000000",
            "x9",
        ];
        names.sort_by(|a, b| compare(a, b));
        assert_eq!(
            names,
            [
                "02 b",
                "2 c",
                "10 b",
                "a",
                "B",
                "x9",
                "x100000000000000000000"
            ]
        );
    }

    #[test]
    fn finds_files_in_folders_below() {
        let dir = env::temp_dir().join(format!("rex-block-files-{}", std::process::id()));
        fs::create_dir_all(dir.join("b/.hidden")).unwrap();
        for name in ["b/2.x", "b/10.x", "b/.hidden/c.x", ".d.x", "e.y", "a.x"] {
            fs::write(dir.join(name), "").unwrap();
        }
        let wanted = |p: &Path| p.extension().is_some_and(|e| e == "x");
        assert_eq!(find(&dir, wanted).unwrap(), ["a.x", "b/2.x", "b/10.x"]);
        assert!(find(&dir.join("none"), wanted).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
