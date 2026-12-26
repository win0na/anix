//! Structured ttt diff handoff: RPC first, atomic request-file fallback,
//! and no duplicate attempt after a complete RPC frame.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::{git, log, opener, paths, proc, rpc};

pub const FALLBACK_TTL_SECS: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffOutcome {
    Sent,
    NoReceiver,
    TooLarge,
    Invalid(String),
    Failed(String),
}

#[derive(Clone, Debug)]
pub(crate) struct HandoffRequest {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) path: String,
    pub(crate) patch: String,
    pub(crate) ts: u64,
}

#[derive(Serialize)]
struct FallbackRequest<'a> {
    id: &'a str,
    title: &'a str,
    path: &'a str,
    patch: &'a str,
    ts: u64,
}

static REQUEST_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(crate) fn next_fallback_id() -> String {
    let seq = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{}-{}-{}-{seq}",
        std::process::id(),
        elapsed.as_secs(),
        elapsed.subsec_nanos()
    )
}

pub(crate) fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Matches the plugin's freshness check: ts may be up to 5s ahead, but is
/// stale once it is more than 60s old.
pub(crate) fn timestamp_fresh(ts: u64, now: u64) -> bool {
    ts <= now.saturating_add(5) && now.saturating_sub(ts) <= FALLBACK_TTL_SECS
}

pub(crate) fn age_expired(mtime_secs: u64, now: u64) -> bool {
    now.saturating_sub(mtime_secs) > FALLBACK_TTL_SECS
}

impl HandoffRequest {
    pub(crate) fn new(title: &str, path: &str, patch: &str) -> Self {
        Self {
            id: next_fallback_id(),
            title: title.to_owned(),
            path: path.to_owned(),
            patch: patch.to_owned(),
            ts: now_secs(),
        }
    }
}

fn patch_has_hunk(patch: &str) -> bool {
    patch.starts_with("@@") || patch.contains("\n@@")
}

fn validate_patch(patch: &str) -> Result<(), HandoffOutcome> {
    if patch.len() > git::MAX_HANDOFF_PATCH_BYTES {
        return Err(HandoffOutcome::TooLarge);
    }
    if patch.trim().is_empty() {
        return Err(HandoffOutcome::Invalid("empty diff patch".into()));
    }
    if !patch_has_hunk(patch) {
        return Err(HandoffOutcome::Invalid("diff patch has no hunks".into()));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransportChoice {
    Rpc,
    Fallback,
    NoReceiver,
}

fn choose_transport(has_rpc: bool, live_socket: bool) -> TransportChoice {
    if has_rpc {
        TransportChoice::Rpc
    } else if live_socket {
        TransportChoice::Fallback
    } else {
        TransportChoice::NoReceiver
    }
}

fn live_ttt_socket(runtime_dir: &Path, uid: u32) -> bool {
    let socket_dir = runtime_dir.join(format!("ttt-{uid}"));
    let Ok(entries) = fs::read_dir(socket_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("sock") {
            continue;
        }
        if UnixStream::connect(&path).is_ok() {
            return true;
        }
    }
    false
}

pub(crate) fn write_fallback(runtime_dir: &Path, request: &HandoffRequest) -> Result<(), String> {
    if !is_safe_id(&request.id) {
        return Err("fallback request id is not safe".into());
    }
    if request.patch.is_empty() || request.patch.len() > git::MAX_HANDOFF_PATCH_BYTES {
        return Err("fallback request patch size is out of range".into());
    }
    let now = now_secs();
    if !timestamp_fresh(request.ts, now) {
        return Err("fallback request timestamp is stale".into());
    }
    let dir = rpc::ensure_fallback_dir(runtime_dir)?;
    let body = serde_json::to_vec(&FallbackRequest {
        id: &request.id,
        title: &request.title,
        path: &request.path,
        patch: &request.patch,
        ts: request.ts,
    })
    .map_err(|error| format!("encode fallback request: {error}"))?;
    let request_path = dir.join(format!("{}.req", request.id));
    let temp_path = dir.join(format!(".{}.tmp", request.id));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp_path)
        .map_err(|error| format!("create {}: {error}", temp_path.display()))?;
    if let Err(error) = file.write_all(&body) {
        drop(file);
        let _ = fs::remove_file(&temp_path);
        return Err(format!("write {}: {error}", temp_path.display()));
    }
    drop(file);
    if let Err(error) = fs::rename(&temp_path, &request_path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "rename {} to {}: {error}",
            temp_path.display(),
            request_path.display()
        ));
    }
    Ok(())
}

/// Returns Ok(true) when a live ttt socket existed and the request file was
/// written atomically, Ok(false) when there is no receiver, and Err when the
/// fallback write itself failed.
pub(crate) fn fallback_if_live(
    runtime_dir: &Path,
    request: &HandoffRequest,
) -> Result<bool, String> {
    let uid = unsafe { libc::getuid() };
    if !live_ttt_socket(runtime_dir, uid) {
        return Ok(false);
    }
    write_fallback(runtime_dir, request)?;
    Ok(true)
}

/// The queue/write failure path before any RPC bytes were sent. If a live ttt
/// socket exists, the fallback is written atomically and the handoff is Sent;
/// otherwise NoReceiver is returned with no retry.
fn finish_fallback(runtime_dir: &Path, request: &HandoffRequest, reason: &str) -> HandoffOutcome {
    match fallback_if_live(runtime_dir, request) {
        Ok(true) => HandoffOutcome::Sent,
        Ok(false) => HandoffOutcome::NoReceiver,
        Err(error) => {
            HandoffOutcome::Failed(format!("fallback request failed after {reason}: {error}"))
        }
    }
}

/// Delivers to a runtime directory that was already canonicalized and
/// validated. Exposed to crate tests; try_handoff performs the validation.
pub(crate) fn deliver_to_runtime(
    runtime_dir: &Path,
    title: &str,
    path: &str,
    patch: &str,
) -> HandoffOutcome {
    if let Err(outcome) = validate_patch(patch) {
        return outcome;
    }
    let request = HandoffRequest::new(title, path, patch);
    let uid = unsafe { libc::getuid() };
    let has_rpc = rpc::has_route(runtime_dir);
    let live_socket = if has_rpc {
        false
    } else {
        live_ttt_socket(runtime_dir, uid)
    };
    match choose_transport(has_rpc, live_socket) {
        TransportChoice::Rpc => match rpc::enqueue_handoff(runtime_dir, request) {
            rpc::HandoffEnqueue::Queued => HandoffOutcome::Sent,
            rpc::HandoffEnqueue::QueueFailed(request, reason) => {
                log::line(&format!(
                    "rex-diff: rpc enqueue failed before any frame: {reason}"
                ));
                finish_fallback(runtime_dir, &request, &reason)
            }
            rpc::HandoffEnqueue::NoRoute(request) => {
                // The route vanished between has_route and enqueue; no bytes
                // were queued, so the fallback is still exactly-once.
                finish_fallback(runtime_dir, &request, "rpc route disappeared")
            }
        },
        TransportChoice::Fallback => finish_fallback(runtime_dir, &request, "no live rpc receiver"),
        TransportChoice::NoReceiver => HandoffOutcome::NoReceiver,
    }
}

/// Called from the shared worker after a diff patch is ready. Returns quickly;
/// acknowledgement, timeouts and cleanup stay on background threads.
pub fn try_handoff(
    session_id: &str,
    source_block_id: &str,
    title: &str,
    path: &str,
    patch: &str,
) -> HandoffOutcome {
    if let Err(outcome) = validate_patch(patch) {
        return outcome;
    }
    let view = match proc::session_view(session_id) {
        Ok(view) => view,
        Err(error) => {
            return HandoffOutcome::Failed(format!("session.view failed: {error}"));
        }
    };
    let Some(window_id) = opener::find_window_with_block(&view, source_block_id) else {
        return HandoffOutcome::Failed(format!(
            "source block {source_block_id} is not in a window"
        ));
    };
    let runtime = match paths::runtime_dir(session_id, &window_id) {
        Ok(runtime) => runtime,
        Err(error) => return HandoffOutcome::Failed(error),
    };
    let runtime_dir = match rpc::validate_runtime_dir(&runtime) {
        Ok(runtime_dir) => runtime_dir,
        Err(rpc::RuntimeDirError::NotFound) => return HandoffOutcome::NoReceiver,
        Err(rpc::RuntimeDirError::Invalid(reason)) => {
            return HandoffOutcome::Invalid(reason);
        }
    };
    deliver_to_runtime(&runtime_dir, title, path, patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    const MAX_SOCKET_PATH_BYTES: usize = 103;

    fn short_temp_root() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
        for _ in 0..64 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            let mut value = nanos
                ^ (std::process::id() as u64).rotate_left(17)
                ^ NEXT
                    .fetch_add(1, Ordering::Relaxed)
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut suffix = String::with_capacity(6);
            for _ in 0..6 {
                suffix.push(ALPHABET[(value % 36) as usize] as char);
                value /= 36;
            }
            let path = PathBuf::from(format!("/tmp/rx-{suffix}"));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                    assert!(path.as_os_str().len() <= 16);
                    return path;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create {}: {error}", path.display()),
            }
        }
        panic!("could not create a unique short temp root under /tmp");
    }

    fn assert_socket_path_fits(path: &Path) {
        assert!(
            path.as_os_str().len() <= MAX_SOCKET_PATH_BYTES,
            "socket path exceeds the 103-byte Darwin sun_path limit: {}",
            path.display()
        );
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            Self(short_temp_root())
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn validates_patch_size_emptiness_and_hunks() {
        assert_eq!(
            validate_patch(""),
            Err(HandoffOutcome::Invalid("empty diff patch".into()))
        );
        assert_eq!(
            validate_patch(" \n\t"),
            Err(HandoffOutcome::Invalid("empty diff patch".into()))
        );
        assert_eq!(
            validate_patch("diff --git a/f b/f\n--- a/f\n+++ b/f\n"),
            Err(HandoffOutcome::Invalid("diff patch has no hunks".into()))
        );
        assert_eq!(validate_patch("@@ -1 +1 @@\n-a\n+b\n"), Ok(()));
        assert_eq!(
            validate_patch("diff --git a/f b/f\n@@ -1 +1 @@\n-a\n+b\n"),
            Ok(())
        );
        let huge = "a".repeat(git::MAX_HANDOFF_PATCH_BYTES + 1);
        assert_eq!(validate_patch(&huge), Err(HandoffOutcome::TooLarge));
    }

    #[test]
    fn ids_are_unique_safe_and_pid_stamped() {
        let first = next_fallback_id();
        let second = next_fallback_id();
        assert_ne!(first, second);
        assert!(is_safe_id(&first));
        assert!(is_safe_id(&second));
        assert!(first.starts_with(&format!("{}-", std::process::id())));
        assert!(!is_safe_id(""));
        assert!(!is_safe_id("a/b"));
        assert!(!is_safe_id("a.b"));
        assert!(!is_safe_id(&"a".repeat(81)));
    }

    #[test]
    fn ttl_and_freshness_boundaries() {
        let now = 1_700_000_000;
        assert!(timestamp_fresh(now, now));
        assert!(timestamp_fresh(now - FALLBACK_TTL_SECS, now));
        assert!(!timestamp_fresh(now - FALLBACK_TTL_SECS - 1, now));
        assert!(timestamp_fresh(now + 5, now));
        assert!(!timestamp_fresh(now + 6, now));
        assert!(!age_expired(now - FALLBACK_TTL_SECS, now));
        assert!(age_expired(now - FALLBACK_TTL_SECS - 1, now));
        assert!(!age_expired(now, now));
    }

    #[test]
    fn transport_choice_roots() {
        assert_eq!(choose_transport(true, true), TransportChoice::Rpc);
        assert_eq!(choose_transport(true, false), TransportChoice::Rpc);
        assert_eq!(choose_transport(false, true), TransportChoice::Fallback);
        assert_eq!(choose_transport(false, false), TransportChoice::NoReceiver);
    }

    #[test]
    fn try_handoff_rejects_bad_patch_before_talking_to_rex() {
        assert_eq!(
            try_handoff("session:test", "block:test", "t", "/p", ""),
            HandoffOutcome::Invalid("empty diff patch".into())
        );
        assert_eq!(
            try_handoff(
                "session:test",
                "block:test",
                "t",
                "/p",
                "diff --git a/f b/f\n--- a/f\n+++ b/f\n"
            ),
            HandoffOutcome::Invalid("diff patch has no hunks".into())
        );
        let huge = "x".repeat(git::MAX_HANDOFF_PATCH_BYTES + 1);
        assert_eq!(
            try_handoff("session:test", "block:test", "t", "/p", &huge),
            HandoffOutcome::TooLarge
        );
    }

    #[test]
    fn fallback_writes_atomic_request_and_uses_tmp_then_rename() {
        let temp = TempDir::new();
        let rexdir = temp.0.join("rex-diff");
        let request = HandoffRequest::new(
            "t (diff)",
            "/tmp/t",
            "diff --git a/t b/t\n@@ -1 +1 @@\n-a\n+b\n",
        );
        write_fallback(&temp.0, &request).unwrap();
        let request_path = rexdir.join(format!("{}.req", request.id));
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(&request_path).unwrap()).unwrap();
        assert_eq!(value["id"], request.id);
        assert_eq!(value["title"], "t (diff)");
        assert_eq!(value["path"], "/tmp/t");
        assert_eq!(value["patch"], request.patch);
        assert_eq!(value["ts"], request.ts);
        assert_eq!(fs::symlink_metadata(&rexdir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            fs::symlink_metadata(&request_path).unwrap().mode() & 0o777,
            0o600
        );
        let leftovers: Vec<_> = fs::read_dir(&rexdir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn deliver_outcome_without_receiver_then_fallback_with_live_socket() {
        let temp = TempDir::new();
        let runtime = temp.0.join("abc12345-def67890");
        fs::create_dir_all(&runtime).unwrap();
        let patch = "diff --git a/f b/f\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(
            deliver_to_runtime(&runtime, "f (diff)", "/tmp/f", patch),
            HandoffOutcome::NoReceiver
        );
        let ttt_dir = runtime.join(format!("ttt-{}", unsafe { libc::getuid() }));
        fs::create_dir_all(&ttt_dir).unwrap();
        let socket_path = ttt_dir.join("1.sock");
        assert_socket_path_fits(&socket_path);
        let listener = UnixListener::bind(&socket_path).unwrap();
        assert_eq!(
            deliver_to_runtime(&runtime, "f (diff)", "/tmp/f", patch),
            HandoffOutcome::Sent
        );
        let rexdir = runtime.join("rex-diff");
        let entries: Vec<_> = fs::read_dir(&rexdir).unwrap().collect();
        assert_eq!(entries.len(), 1);
        let name = entries[0]
            .as_ref()
            .unwrap()
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert!(name.ends_with(".req"));
        drop(listener);
    }

    #[test]
    fn stale_fallback_request_is_not_written() {
        let temp = TempDir::new();
        let mut request =
            HandoffRequest::new("t", "/t", "diff --git a/t b/t\n@@ -1 +1 @@\n-a\n+b\n");
        request.ts = now_secs().saturating_sub(FALLBACK_TTL_SECS + 5);
        assert!(write_fallback(&temp.0, &request).is_err());
        assert!(!temp.0.join("rex-diff").exists());
    }

    #[test]
    fn live_socket_probe_ignores_stale_socket_file() {
        let temp = TempDir::new();
        let runtime = temp.0.clone();
        let ttt_dir = runtime.join(format!("ttt-{}", unsafe { libc::getuid() }));
        fs::create_dir_all(&ttt_dir).unwrap();
        let uid = unsafe { libc::getuid() };
        assert!(!live_ttt_socket(&runtime, uid));
        let socket_path = ttt_dir.join("1.sock");
        assert_socket_path_fits(&socket_path);
        let listener = UnixListener::bind(&socket_path).unwrap();
        assert!(live_ttt_socket(&runtime, uid));
        drop(listener);
        fs::remove_file(&socket_path).unwrap();
        assert!(!live_ttt_socket(&runtime, uid));
        fs::write(&socket_path, "stale").unwrap();
        assert!(!live_ttt_socket(&runtime, uid));
    }
}
