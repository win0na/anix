//! Read-only guest Files listing and search over the guest VFS.
//!
//! The FFI layer validates C strings and the output buffer protocol; this
//! module checks that the guest root already exists without creating it, walks
//! the guest namespace with bounded work, and encodes JSON entries for Swift.

use std::fs;
use std::io;
use std::path::Path;

use anix_emu::vfs::{GuestMetadata, OpenFile, Vfs, VfsError};

use crate::abi::AnixStatus;

/// Maximum number of entries included in one listing.
pub(crate) const MAX_LIST_ENTRIES: usize = 16_384;
/// Maximum number of directory entries visited by one search.
pub(crate) const MAX_SEARCH_ENTRIES: usize = 16_384;
/// Maximum depth search descends below its directory; direct children are 1.
pub(crate) const MAX_SEARCH_DEPTH: usize = 8;
/// Maximum number of matching entries returned by one search.
pub(crate) const MAX_SEARCH_RESULTS: usize = 256;
/// Maximum encoded JSON payload produced by listing or search.
pub(crate) const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

/// Bytes read from one directory per `getdents64` chunk.
const DIRENT_CHUNK_BYTES: usize = 64 * 1024;
/// Read-only directory open flags used by list and search.
const DIRECTORY_FLAGS: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;

/// One JSON entry for a listed or matched guest path.
#[derive(Clone, Debug)]
struct Entry {
    path: String,
    name: String,
    is_directory: bool,
    size: u64,
    modified_seconds: i64,
    modified_nanos: u32,
}

impl Entry {
    fn new(path: String, name: String, metadata: GuestMetadata) -> Self {
        let is_directory = metadata.mode & libc::S_IFMT as u32 == libc::S_IFDIR as u32;
        Self {
            path,
            name,
            is_directory,
            size: if is_directory { 0 } else { metadata.size },
            modified_seconds: metadata.mtime.seconds,
            modified_nanos: metadata.mtime.nanoseconds,
        }
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "path": &self.path,
            "name": &self.name,
            "is_directory": self.is_directory,
            "size": self.size,
            "modified_seconds": self.modified_seconds,
            "modified_nanos": self.modified_nanos,
        })
    }
}

/// Lists the immediate children of absolute guest directory `path` under
/// `root`.
///
/// `root` must already exist as a directory; it is never created. The result
/// is a JSON array of entry objects sorted by `path`, bounded to
/// [`MAX_LIST_ENTRIES`] entries and [`MAX_JSON_BYTES`] bytes. Synthetic `/proc`
/// and `/dev` entries and paths are omitted.
pub(crate) fn list(root: &Path, path: &str) -> Result<Vec<u8>, AnixStatus> {
    let path = validate_guest_path(path)?;
    let vfs = open_root(root)?;
    let resolved = vfs.resolve(Path::new("/"), path).map_err(map_vfs_error)?;
    let base = resolved.guest;
    if base.to_str().is_some_and(is_synthetic_path) {
        return encode_entries(&[]);
    }
    let mut directory = open_directory(&vfs, path)?;
    let mut entries = Vec::new();
    let mut processed = 0usize;

    'read: loop {
        if processed >= MAX_LIST_ENTRIES {
            break;
        }
        let chunk = directory
            .read_directory(DIRENT_CHUNK_BYTES)
            .map_err(map_vfs_error)?;
        if chunk.is_empty() {
            break;
        }
        let mut names = Vec::new();
        parse_dirents(&chunk, &mut names)?;
        for raw_name in names {
            if processed >= MAX_LIST_ENTRIES {
                break 'read;
            }
            processed += 1;
            let Ok(name) = std::str::from_utf8(&raw_name) else {
                continue;
            };
            let entry_path = join_guest_path(&base, name)?;
            if is_synthetic_path(&entry_path) {
                continue;
            }
            let metadata = vfs
                .statat(Path::new("/"), Path::new(&entry_path), true)
                .map_err(map_vfs_error)?;
            entries.push(Entry::new(entry_path, name.to_owned(), metadata));
        }
    }

    entries.sort_by(|left, right| left.path.cmp(&right.path));
    encode_entries(&entries)
}

/// Searches `directory` under `root` for guest entry names containing `query`,
/// ignoring ASCII/Unicode case.
///
/// Traversal is depth-first over sorted names, never follows symlinks, skips
/// synthetic `/proc` and `/dev` subtrees, and stops at the configured entry,
/// depth, result, and JSON bounds. An empty `query` returns an empty JSON
/// array after `directory` is validated.
pub(crate) fn search(root: &Path, directory: &str, query: &str) -> Result<Vec<u8>, AnixStatus> {
    let directory_path = validate_guest_path(directory)?;
    let vfs = open_root(root)?;
    let resolved = vfs
        .resolve(Path::new("/"), directory_path)
        .map_err(map_vfs_error)?;
    let base = resolved.guest;
    if base.to_str().is_some_and(is_synthetic_path) {
        return encode_entries(&[]);
    }
    // Opening with O_DIRECTORY validates existence and directory type before
    // an empty query short-circuits.
    let root_directory = open_directory(&vfs, directory_path)?;
    drop(root_directory);
    if query.is_empty() {
        return encode_entries(&[]);
    }

    let needle = query.to_lowercase();
    let mut results = Vec::new();
    let mut visited = 0usize;
    search_directory(&vfs, &base, 1, &needle, &mut results, &mut visited)?;
    results.sort_by(|left, right| left.path.cmp(&right.path));
    encode_entries(&results)
}

/// Recursively searches `directory`; `depth` is the depth of its children.
fn search_directory(
    vfs: &Vfs,
    directory: &Path,
    depth: usize,
    needle: &str,
    results: &mut Vec<Entry>,
    visited: &mut usize,
) -> Result<(), AnixStatus> {
    if results.len() >= MAX_SEARCH_RESULTS || *visited >= MAX_SEARCH_ENTRIES {
        return Ok(());
    }
    let mut file = open_directory(vfs, directory)?;

    'read: loop {
        if results.len() >= MAX_SEARCH_RESULTS || *visited >= MAX_SEARCH_ENTRIES {
            break;
        }
        let chunk = file
            .read_directory(DIRENT_CHUNK_BYTES)
            .map_err(map_vfs_error)?;
        if chunk.is_empty() {
            break;
        }
        let mut names = Vec::new();
        parse_dirents(&chunk, &mut names)?;
        for raw_name in names {
            if results.len() >= MAX_SEARCH_RESULTS || *visited >= MAX_SEARCH_ENTRIES {
                break 'read;
            }
            *visited += 1;
            let Ok(name) = std::str::from_utf8(&raw_name) else {
                continue;
            };
            let entry_path = join_guest_path(directory, name)?;
            if is_synthetic_path(&entry_path) {
                continue;
            }
            let metadata = vfs
                .statat(Path::new("/"), Path::new(&entry_path), true)
                .map_err(map_vfs_error)?;
            let entry = Entry::new(entry_path, name.to_owned(), metadata);
            if name.to_lowercase().contains(needle) {
                results.push(entry.clone());
                if results.len() >= MAX_SEARCH_RESULTS {
                    return Ok(());
                }
            }
            if entry.is_directory
                && depth < MAX_SEARCH_DEPTH
                && !is_synthetic_path(&entry.path)
                && *visited < MAX_SEARCH_ENTRIES
            {
                search_directory(
                    vfs,
                    Path::new(&entry.path),
                    depth + 1,
                    needle,
                    results,
                    visited,
                )?;
                if results.len() >= MAX_SEARCH_RESULTS || *visited >= MAX_SEARCH_ENTRIES {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// Opens an existing guest root without creating it, checking the host
/// directory first so a missing root never turns into a new directory.
fn open_root(root: &Path) -> Result<Vfs, AnixStatus> {
    if root.as_os_str().is_empty() {
        return Err(AnixStatus::InvalidArgument);
    }
    let metadata = fs::metadata(root).map_err(root_error)?;
    if !metadata.is_dir() {
        return Err(AnixStatus::NotDirectory);
    }
    Vfs::new(root).map_err(root_error)
}

fn root_error(error: io::Error) -> AnixStatus {
    match error.kind() {
        io::ErrorKind::NotFound => AnixStatus::NotFound,
        _ => AnixStatus::Io,
    }
}

fn validate_guest_path(path: &str) -> Result<&Path, AnixStatus> {
    if path.is_empty() {
        return Err(AnixStatus::InvalidArgument);
    }
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(AnixStatus::InvalidArgument);
    }
    Ok(path)
}

fn open_directory(vfs: &Vfs, path: &Path) -> Result<OpenFile, AnixStatus> {
    vfs.open(Path::new("/"), path, DIRECTORY_FLAGS)
        .map_err(map_vfs_error)
}

fn map_vfs_error(error: VfsError) -> AnixStatus {
    match error {
        VfsError::NotFound => AnixStatus::NotFound,
        VfsError::IsADirectory | VfsError::NotADirectory => AnixStatus::NotDirectory,
        VfsError::AccessDenied | VfsError::PermissionDenied | VfsError::SymlinkLoop => {
            AnixStatus::AccessDenied
        }
        _ => AnixStatus::Io,
    }
}

/// Parses `linux_dirent64` records from one `getdents64` chunk into sorted
/// non-dot names, skipping non-UTF-8 names at the caller.
fn parse_dirents(chunk: &[u8], names: &mut Vec<Vec<u8>>) -> Result<(), AnixStatus> {
    let mut offset = 0usize;
    while offset < chunk.len() {
        let record = &chunk[offset..];
        if record.len() < 19 {
            return Err(AnixStatus::Io);
        }
        let reclen = u16::from_le_bytes([record[16], record[17]]) as usize;
        if reclen < 19 || reclen > record.len() {
            return Err(AnixStatus::Io);
        }
        let record = &record[..reclen];
        let field = &record[19..];
        let Some(nul) = field.iter().position(|&byte| byte == 0) else {
            return Err(AnixStatus::Io);
        };
        let name = &field[..nul];
        if name != b"." && name != b".." {
            names.push(name.to_vec());
        }
        offset += reclen;
    }
    names.sort();
    Ok(())
}

/// Joins a normalized absolute guest directory with one UTF-8 entry name.
fn join_guest_path(base: &Path, name: &str) -> Result<String, AnixStatus> {
    let base = base.to_str().ok_or(AnixStatus::Io)?;
    if base == "/" {
        Ok(format!("/{name}"))
    } else {
        Ok(format!("{}/{}", base.trim_end_matches('/'), name))
    }
}

fn is_synthetic_path(path: &str) -> bool {
    path == "/proc" || path.starts_with("/proc/") || path == "/dev" || path.starts_with("/dev/")
}

fn encode_entries(entries: &[Entry]) -> Result<Vec<u8>, AnixStatus> {
    let values: Vec<serde_json::Value> = entries.iter().map(Entry::to_json).collect();
    let bytes = serde_json::to_vec(&values).map_err(|_| AnixStatus::Io)?;
    if bytes.len() > MAX_JSON_BYTES {
        return Err(AnixStatus::Io);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{list, search, MAX_SEARCH_RESULTS};
    use crate::abi::AnixStatus;
    use crate::test_image::TempDir;
    use serde_json::Value;
    use std::collections::BTreeSet;
    use std::fs;

    fn decode(bytes: &[u8]) -> Vec<Value> {
        let value: Value = serde_json::from_slice(bytes).expect("valid JSON");
        value.as_array().expect("JSON array").clone()
    }

    fn assert_entry_shape(entry: &Value) {
        let object = entry.as_object().expect("entry object");
        let keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = [
            "path",
            "name",
            "is_directory",
            "size",
            "modified_seconds",
            "modified_nanos",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected);
        assert!(entry["path"].is_string());
        assert!(entry["name"].is_string());
        assert!(entry["is_directory"].is_boolean());
        assert!(entry["size"].is_u64());
        assert!(entry["modified_seconds"].is_i64());
        assert!(entry["modified_nanos"].is_u64());
    }

    #[test]
    fn list_returns_sorted_entries_and_exact_json_shape() {
        let temp = TempDir::new("files-list");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"").unwrap();
        fs::write(root.join("b.txt"), b"hello").unwrap();
        fs::write(root.join("café.txt"), "olé".as_bytes()).unwrap();
        fs::write(root.join("sub").join("é.txt"), b"x").unwrap();

        let listed = decode(&list(&root, "/").unwrap());
        let paths: Vec<&str> = listed
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["/a.txt", "/b.txt", "/café.txt", "/sub"]);
        for entry in &listed {
            assert_entry_shape(entry);
        }
        assert_eq!(listed[0]["name"], "a.txt");
        assert_eq!(listed[0]["is_directory"], false);
        assert_eq!(listed[0]["size"], 0);
        assert_eq!(listed[1]["size"], 5);
        assert_eq!(listed[2]["name"], "café.txt");
        assert_eq!(listed[2]["size"], "olé".len());
        assert_eq!(listed[3]["name"], "sub");
        assert_eq!(listed[3]["is_directory"], true);
        assert_eq!(listed[3]["size"], 0);

        let sub = decode(&list(&root, "/sub").unwrap());
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0]["path"], "/sub/é.txt");
        assert_eq!(sub[0]["name"], "é.txt");
        assert_eq!(sub[0]["size"], 1);
    }

    #[test]
    fn list_and_search_report_root_and_path_errors() {
        let temp = TempDir::new("files-errors");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("file.txt"), b"data").unwrap();

        let missing = temp.path().join("missing-root");
        assert_eq!(list(&missing, "/").unwrap_err(), AnixStatus::NotFound);
        assert!(!missing.exists());
        assert_eq!(
            search(&missing, "/", "x").unwrap_err(),
            AnixStatus::NotFound
        );
        assert!(!missing.exists());

        let file_root = temp.path().join("file-root");
        fs::write(&file_root, b"not a directory").unwrap();
        assert_eq!(list(&file_root, "/").unwrap_err(), AnixStatus::NotDirectory);
        assert_eq!(
            search(&file_root, "/", "x").unwrap_err(),
            AnixStatus::NotDirectory
        );

        assert_eq!(list(&root, "sub").unwrap_err(), AnixStatus::InvalidArgument);
        assert_eq!(
            search(&root, "sub", "x").unwrap_err(),
            AnixStatus::InvalidArgument
        );
        assert_eq!(list(&root, "").unwrap_err(), AnixStatus::InvalidArgument);
        assert_eq!(
            search(&root, "", "x").unwrap_err(),
            AnixStatus::InvalidArgument
        );

        assert_eq!(
            list(&root, "/file.txt").unwrap_err(),
            AnixStatus::NotDirectory
        );
        assert_eq!(list(&root, "/missing").unwrap_err(), AnixStatus::NotFound);
        assert_eq!(
            search(&root, "/file.txt", "x").unwrap_err(),
            AnixStatus::NotDirectory
        );
        assert_eq!(
            search(&root, "/missing", "x").unwrap_err(),
            AnixStatus::NotFound
        );

        assert_eq!(
            list(&root, "/../outside").unwrap_err(),
            AnixStatus::AccessDenied
        );
        assert_eq!(
            search(&root, "/../outside", "x").unwrap_err(),
            AnixStatus::AccessDenied
        );
        assert_eq!(
            search(&root, "/sub/../..", "x").unwrap_err(),
            AnixStatus::AccessDenied
        );
    }

    #[cfg(unix)]
    #[test]
    fn list_skips_non_utf8_names_and_rejects_symlink_escape() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("files-list-unix");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("good.txt"), b"ok").unwrap();
        let bad_name = OsString::from_vec(b"bad-\xff.txt".to_vec());
        fs::write(root.join(&bad_name), b"bad").unwrap();
        symlink("../outside", root.join("escape")).unwrap();

        let listed = decode(&list(&root, "/").unwrap());
        let paths: Vec<&str> = listed
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["/escape", "/good.txt"]);
        let escape = &listed[0];
        assert_eq!(escape["name"], "escape");
        assert_eq!(escape["is_directory"], false);
        assert_eq!(escape["size"], "../outside".len());

        assert_eq!(
            list(&root, "/escape").unwrap_err(),
            AnixStatus::AccessDenied
        );
        assert_eq!(
            list(&root, "/escape/secret").unwrap_err(),
            AnixStatus::AccessDenied
        );
        assert_eq!(
            search(&root, "/escape", "secret").unwrap_err(),
            AnixStatus::AccessDenied
        );
    }

    #[test]
    fn search_matches_names_case_insensitively_and_recurses() {
        let temp = TempDir::new("files-search");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("Alpha/BetaDir")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        fs::write(root.join("Alpha/Beta.txt"), b"1").unwrap();
        fs::write(root.join("Alpha/notes.txt"), b"22").unwrap();
        fs::write(root.join("Alpha/BetaDir/inner.txt"), b"333").unwrap();
        fs::write(root.join("other/gamma.md"), b"4444").unwrap();

        let beta = decode(&search(&root, "/", "bEtA").unwrap());
        let beta_paths: Vec<&str> = beta
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert_eq!(beta_paths, ["/Alpha/Beta.txt", "/Alpha/BetaDir"]);
        for entry in &beta {
            assert_entry_shape(entry);
        }
        assert_eq!(beta[1]["is_directory"], true);
        assert_eq!(beta[1]["size"], 0);

        let notes = decode(&search(&root, "/", "NOTES").unwrap());
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0]["path"], "/Alpha/notes.txt");
        assert_eq!(notes[0]["size"], 2);

        let alpha = decode(&search(&root, "/", "alpha").unwrap());
        assert_eq!(alpha.len(), 1);
        assert_eq!(alpha[0]["path"], "/Alpha");
        assert_eq!(alpha[0]["is_directory"], true);

        let scoped = decode(&search(&root, "/Alpha", "inner").unwrap());
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0]["path"], "/Alpha/BetaDir/inner.txt");
    }

    #[test]
    fn search_stops_below_maximum_depth() {
        let temp = TempDir::new("files-depth");
        let root = temp.path().join("root");
        let mut directory = root.clone();
        for level in 1..=7 {
            directory.push(format!("d{level}"));
        }
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("match-depth8.txt"), b"eight").unwrap();
        directory.push("d8");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("match-depth9.txt"), b"nine").unwrap();

        let found = decode(&search(&root, "/", "match").unwrap());
        let paths: Vec<&str> = found
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["/d1/d2/d3/d4/d5/d6/d7/match-depth8.txt"]);
    }

    #[test]
    fn search_caps_results_at_maximum() {
        let temp = TempDir::new("files-search-cap");
        let root = temp.path().join("root");
        let directory = root.join("cap");
        fs::create_dir_all(&directory).unwrap();
        for index in 0..300 {
            fs::write(directory.join(format!("match-{index:03}.txt")), b"x").unwrap();
        }

        let found = decode(&search(&root, "/cap", "match").unwrap());
        assert_eq!(found.len(), MAX_SEARCH_RESULTS);
        assert_eq!(found[0]["name"], "match-000.txt");
        assert_eq!(found[MAX_SEARCH_RESULTS - 1]["name"], "match-255.txt");
        assert_eq!(found[MAX_SEARCH_RESULTS - 1]["path"], "/cap/match-255.txt");
    }

    #[test]
    fn search_empty_query_and_validation_order() {
        let temp = TempDir::new("files-search-empty");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("file.txt"), b"x").unwrap();

        assert_eq!(search(&root, "/", "").unwrap().as_slice(), b"[]");
        assert_eq!(
            search(&root, "/file.txt", "").unwrap_err(),
            AnixStatus::NotDirectory
        );
        assert_eq!(
            search(&root, "/missing", "").unwrap_err(),
            AnixStatus::NotFound
        );
        let missing = root.join("missing");
        assert_eq!(search(&missing, "/", "").unwrap_err(), AnixStatus::NotFound);
    }

    #[test]
    fn list_and_search_hide_synthetic_proc_and_dev_paths() {
        let temp = TempDir::new("files-synthetic");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("proc").join("leak")).unwrap();
        fs::write(root.join("proc").join("leak").join("secret.txt"), b"x").unwrap();
        fs::create_dir_all(root.join("dev")).unwrap();
        fs::write(root.join("dev").join("null"), b"null").unwrap();
        fs::write(root.join("visible.txt"), b"ok").unwrap();

        let listed = decode(&list(&root, "/").unwrap());
        let names: Vec<&str> = listed
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["visible.txt"]);
        assert_eq!(search(&root, "/", "leak").unwrap().as_slice(), b"[]");
        assert_eq!(search(&root, "/", "null").unwrap().as_slice(), b"[]");
        assert_eq!(list(&root, "/proc").unwrap().as_slice(), b"[]");
        assert_eq!(search(&root, "/proc", "leak").unwrap().as_slice(), b"[]");
        assert_eq!(list(&root, "/dev").unwrap().as_slice(), b"[]");
        assert_eq!(search(&root, "/dev", "null").unwrap().as_slice(), b"[]");
    }

    #[cfg(unix)]
    #[test]
    fn search_does_not_follow_symlink_targets_outside_root() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new("files-search-link");
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();
        symlink("../outside", root.join("link")).unwrap();
        symlink(&outside, root.join("abs-link")).unwrap();
        fs::write(root.join("visible.txt"), b"inside").unwrap();

        let found = decode(&search(&root, "/", "secret").unwrap());
        assert!(found.is_empty());

        let links = decode(&search(&root, "/", "link").unwrap());
        let paths: Vec<&str> = links
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["/abs-link", "/link"]);
        for entry in &links {
            assert_eq!(entry["is_directory"], false);
            let path = entry["path"].as_str().unwrap();
            assert_eq!(entry["name"], path.trim_start_matches('/'));
        }

        let visible = decode(&search(&root, "/", "visible").unwrap());
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0]["path"], "/visible.txt");
    }
}
