//! Local RPC server that lets the ttt `rex-diff` plugin open native diff tabs.
//!
//! One rex-anix-blocks process owns the socket under
//! `$HOME/.cache/anix/ttt/rex-diff/rpc.sock`; other processes fail the sibling
//! lock and keep using the fallback request files.

use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::handoff::{self, FALLBACK_TTL_SECS, HandoffRequest};
use crate::log;

const REX_DIFF_DIR: &str = "rex-diff";
const RPC_SOCKET: &str = "rpc.sock";
const LOCK_FILE: &str = "lock";
const MAX_FRAME_BYTES: usize = 32 << 20;
const MAX_HEADER_BYTES: usize = 8 << 10;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(5);

static ROUTES: LazyLock<Mutex<HashMap<PathBuf, RouteEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(0);
static CLEANUP_STARTED: AtomicBool = AtomicBool::new(false);

struct RouteEntry {
    connection: u64,
    sender: Sender<WriterMsg>,
}

enum WriterMsg {
    Handoff(HandoffRequest),
    Frame(Value),
    Ack {
        rpc_id: u64,
        result: Option<Value>,
        error: Option<Value>,
    },
    Close,
}

pub(crate) enum HandoffEnqueue {
    Queued,
    NoRoute(HandoffRequest),
    QueueFailed(HandoffRequest, String),
}

struct PendingAck {
    app_id: String,
    deadline: Instant,
}

struct SocketGuard {
    path: PathBuf,
    dev: u64,
    ino: u64,
    _lock: File,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Ok(meta) = fs::symlink_metadata(&self.path)
            && meta.dev() == self.dev
            && meta.ino() == self.ino
            && meta.file_type().is_socket()
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RuntimeDirError {
    NotFound,
    Invalid(String),
}

impl std::fmt::Display for RuntimeDirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("runtime directory does not exist"),
            Self::Invalid(reason) => f.write_str(reason),
        }
    }
}

/// Starts the cleanup thread and, when this process owns the lock, the RPC
/// listener. Never panics and never blocks the plugin's serve loop.
pub fn start() {
    spawn_cleanup_thread();
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    match env::var_os("HOME").filter(|home| !home.is_empty()) {
        Some(home) => {
            if let Err(error) = start_server_in(Path::new(&home)) {
                log::line(&format!("rex-diff rpc: {error}"));
            }
        }
        None => log::line("rex-diff rpc: HOME is not set; rpc disabled"),
    }
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn routes() -> MutexGuard<'static, HashMap<PathBuf, RouteEntry>> {
    lock_mutex(&ROUTES)
}

pub(crate) fn has_route(runtime_dir: &Path) -> bool {
    routes().contains_key(runtime_dir)
}

pub(crate) fn enqueue_handoff(runtime_dir: &Path, request: HandoffRequest) -> HandoffEnqueue {
    let sender = routes().get(runtime_dir).map(|entry| entry.sender.clone());
    let Some(sender) = sender else {
        return HandoffEnqueue::NoRoute(request);
    };
    match sender.send(WriterMsg::Handoff(request)) {
        Ok(()) => HandoffEnqueue::Queued,
        Err(error) => match error.0 {
            WriterMsg::Handoff(request) => {
                HandoffEnqueue::QueueFailed(request, "rpc writer closed".into())
            }
            _ => HandoffEnqueue::QueueFailed(
                HandoffRequest::new("", "", ""),
                "rpc writer rejected an unexpected message".into(),
            ),
        },
    }
}

fn register_route(runtime_dir: PathBuf, connection: u64, sender: Sender<WriterMsg>) {
    routes().insert(runtime_dir, RouteEntry { connection, sender });
}

fn unregister_route(runtime_dir: &Path, connection: u64) {
    let mut routes = routes();
    if routes
        .get(runtime_dir)
        .is_some_and(|entry| entry.connection == connection)
    {
        routes.remove(runtime_dir);
    }
}

fn start_server_in(home: &Path) -> Result<(), String> {
    let uid = unsafe { libc::getuid() };
    let base = home.join(".cache").join("anix").join("ttt");
    let dir = base.join(REX_DIFF_DIR);
    ensure_owner_dirs(&base, &dir, uid)?;

    let lock_path = dir.join(LOCK_FILE);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&lock_path)
        .map_err(|error| format!("open lock {}: {error}", lock_path.display()))?;
    {
        let meta = lock
            .metadata()
            .map_err(|error| format!("stat lock {}: {error}", lock_path.display()))?;
        if !meta.is_file() || meta.uid() != uid {
            return Err(format!(
                "lock {} is not a regular file owned by uid {uid}",
                lock_path.display()
            ));
        }
    }
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("chmod lock {}: {error}", lock_path.display()))?;

    let locked = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if locked != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            log::line(&format!(
                "rex-diff rpc: {} is owned by another process; using fallback",
                lock_path.display()
            ));
            return Ok(());
        }
        return Err(format!("flock {}: {error}", lock_path.display()));
    }

    let socket_path = dir.join(RPC_SOCKET);
    match fs::symlink_metadata(&socket_path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(format!(
                    "refusing to remove non-socket {}",
                    socket_path.display()
                ));
            }
            if meta.uid() != uid {
                return Err(format!(
                    "stale socket {} is owned by uid {}, expected {uid}",
                    socket_path.display(),
                    meta.uid()
                ));
            }
            fs::remove_file(&socket_path)
                .map_err(|error| format!("remove stale {}: {error}", socket_path.display()))?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("stat {}: {error}", socket_path.display())),
    }

    let listener = UnixListener::bind(&socket_path)
        .map_err(|error| format!("bind {}: {error}", socket_path.display()))?;
    if let Err(error) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(&socket_path);
        return Err(format!("chmod {}: {error}", socket_path.display()));
    }
    let meta = match fs::symlink_metadata(&socket_path) {
        Ok(meta) => meta,
        Err(error) => {
            let _ = fs::remove_file(&socket_path);
            return Err(format!("stat {}: {error}", socket_path.display()));
        }
    };
    if !meta.file_type().is_socket() || meta.uid() != uid {
        let _ = fs::remove_file(&socket_path);
        return Err(format!(
            "{} is not a socket owned by uid {uid}",
            socket_path.display()
        ));
    }
    let guard = SocketGuard {
        path: socket_path,
        dev: meta.dev(),
        ino: meta.ino(),
        _lock: lock,
    };
    let listener_home = home.to_path_buf();
    if let Err(error) = thread::Builder::new()
        .name("rex-diff-rpc-listener".into())
        .spawn(move || {
            let _guard = guard;
            accept_loop(listener, listener_home);
        })
    {
        return Err(format!("cannot start listener thread: {error}"));
    }
    Ok(())
}

fn ensure_owner_dirs(base: &Path, dir: &Path, uid: u32) -> Result<(), String> {
    match fs::symlink_metadata(base) {
        Ok(meta) => validate_private_dir(&meta, base, uid)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(base)
                .map_err(|error| format!("mkdir {}: {error}", base.display()))?;
            let meta = fs::symlink_metadata(base)
                .map_err(|error| format!("stat {}: {error}", base.display()))?;
            validate_private_dir(&meta, base, uid)?;
        }
        Err(error) => return Err(format!("stat {}: {error}", base.display())),
    }
    fs::set_permissions(base, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("chmod {}: {error}", base.display()))?;

    match fs::symlink_metadata(dir) {
        Ok(meta) => validate_private_dir(&meta, dir, uid)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("mkdir {}: {error}", dir.display())),
            }
            let meta = fs::symlink_metadata(dir)
                .map_err(|error| format!("stat {}: {error}", dir.display()))?;
            validate_private_dir(&meta, dir, uid)?;
        }
        Err(error) => return Err(format!("stat {}: {error}", dir.display())),
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("chmod {}: {error}", dir.display()))?;
    Ok(())
}

fn validate_private_dir(meta: &fs::Metadata, path: &Path, uid: u32) -> Result<(), String> {
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is not a real directory", path.display()));
    }
    if meta.uid() != uid {
        return Err(format!(
            "{} is owned by uid {}, expected {uid}",
            path.display(),
            meta.uid()
        ));
    }
    Ok(())
}

fn accept_loop(listener: UnixListener, home: PathBuf) {
    let uid = unsafe { libc::getuid() };
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => match peer_uid(&stream) {
                Ok(peer) if peer == uid => {
                    let home = home.clone();
                    if let Err(error) = thread::Builder::new()
                        .name("rex-diff-rpc-conn".into())
                        .spawn(move || handle_connection(stream, home))
                    {
                        log::line(&format!(
                            "rex-diff rpc: cannot start connection thread: {error}"
                        ));
                    }
                }
                Ok(peer) => log::line(&format!(
                    "rex-diff rpc: rejected peer uid {peer} (expected {uid})"
                )),
                Err(error) => log::line(&format!("rex-diff rpc: cannot verify peer uid: {error}")),
            },
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                log::line(&format!("rex-diff rpc: accept failed: {error}"));
                break;
            }
        }
    }
}

fn peer_uid(stream: &UnixStream) -> Result<u32, String> {
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                &mut cred as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        if rc != 0 {
            return Err(format!("SO_PEERCRED: {}", io::Error::last_os_error()));
        }
        if len as usize != std::mem::size_of::<libc::ucred>() {
            return Err("SO_PEERCRED returned an unexpected size".into());
        }
        Ok(cred.uid)
    }
    #[cfg(target_os = "macos")]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        let rc = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
        if rc != 0 {
            return Err(format!("getpeereid: {}", io::Error::last_os_error()));
        }
        Ok(uid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = fd;
        Err("peer credential checks are not supported on this platform".into())
    }
}

fn handle_connection(stream: UnixStream, home: PathBuf) {
    let _ = stream.set_read_timeout(None);
    let write_stream = match stream.try_clone() {
        Ok(stream) => stream,
        Err(error) => {
            log::line(&format!("rex-diff rpc: cannot clone connection: {error}"));
            return;
        }
    };
    let (tx, rx) = mpsc::channel::<WriterMsg>();
    let connection = NEXT_CONNECTION_ID
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    let route_slot: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let writer_slot = Arc::clone(&route_slot);
    if let Err(error) = thread::Builder::new()
        .name("rex-diff-rpc-writer".into())
        .spawn(move || writer_loop(write_stream, rx, writer_slot))
    {
        log::line(&format!(
            "rex-diff rpc: cannot start writer thread: {error}"
        ));
        return;
    }

    let mut frames = FrameReader::new(BufReader::new(stream));
    let mut registered: Option<PathBuf> = None;
    loop {
        match frames.read_value() {
            Ok(None) => break,
            Err(error) => {
                log::line(&format!("rex-diff rpc: frame error: {error}"));
                break;
            }
            Ok(Some(value)) => {
                handle_peer_message(&value, &home, connection, &route_slot, &mut registered, &tx)
            }
        }
    }
    if let Some(dir) = registered.take() {
        unregister_route(&dir, connection);
    }
    let _ = tx.send(WriterMsg::Close);
}

fn handle_peer_message(
    value: &Value,
    home: &Path,
    connection: u64,
    route_slot: &Arc<Mutex<Option<PathBuf>>>,
    registered: &mut Option<PathBuf>,
    tx: &Sender<WriterMsg>,
) {
    let has_id = value.get("id").is_some_and(|id| !id.is_null());
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        if method == "hello" {
            let raw = value
                .get("params")
                .and_then(|params| params.get("tmpdir"))
                .and_then(Value::as_str);
            match raw.map(|raw| validate_runtime_dir_in(home, Path::new(raw))) {
                Some(Ok(dir)) => {
                    if let Some(old) = registered.replace(dir.clone())
                        && old != dir
                    {
                        unregister_route(&old, connection);
                    }
                    *lock_mutex(route_slot) = Some(dir.clone());
                    register_route(dir, connection, tx.clone());
                    if has_id {
                        let reply = json!({
                            "jsonrpc": "2.0",
                            "id": value.get("id").cloned().unwrap_or(Value::Null),
                            "result": {"ok": true},
                        });
                        let _ = tx.send(WriterMsg::Frame(reply));
                    }
                }
                Some(Err(error)) => {
                    log::line(&format!(
                        "rex-diff rpc: ignored hello with invalid tmpdir: {error}"
                    ));
                    if has_id {
                        let reply = json!({
                            "jsonrpc": "2.0",
                            "id": value.get("id").cloned().unwrap_or(Value::Null),
                            "error": {"code": -32602, "message": "invalid tmpdir"},
                        });
                        let _ = tx.send(WriterMsg::Frame(reply));
                    }
                }
                None => log::line("rex-diff rpc: ignored hello without tmpdir"),
            }
            return;
        }
        if has_id {
            let reply = json!({
                "jsonrpc": "2.0",
                "id": value.get("id").cloned().unwrap_or(Value::Null),
                "error": {"code": -32601, "message": "method not found"},
            });
            let _ = tx.send(WriterMsg::Frame(reply));
        }
        return;
    }
    if let Some(rpc_id) = value.get("id").and_then(Value::as_u64) {
        let _ = tx.send(WriterMsg::Ack {
            rpc_id,
            result: value.get("result").cloned(),
            error: value.get("error").cloned(),
        });
    }
}

fn writer_loop(
    mut stream: UnixStream,
    rx: Receiver<WriterMsg>,
    route_slot: Arc<Mutex<Option<PathBuf>>>,
) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut pending: HashMap<u64, PendingAck> = HashMap::new();
    let mut next_id: u64 = 1;
    let mut closed = false;
    loop {
        let wait = if pending.is_empty() {
            Duration::from_secs(60)
        } else {
            let now = Instant::now();
            pending
                .values()
                .map(|entry| entry.deadline.saturating_duration_since(now))
                .min()
                .unwrap_or(Duration::ZERO)
                .max(Duration::from_millis(10))
        };
        let message = match rx.recv_timeout(wait) {
            Ok(message) => Some(message),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if let Some(message) = message {
            match message {
                WriterMsg::Handoff(request) => {
                    if closed {
                        fallback_after_zero_bytes(
                            &route_slot,
                            &request,
                            "connection closed before write",
                        );
                        continue;
                    }
                    let rpc_id = next_id;
                    next_id = next_id.wrapping_add(1).max(1);
                    let value = json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "method": "open_diff",
                        "params": {
                            "id": request.id,
                            "title": request.title,
                            "path": request.path,
                            "patch": request.patch,
                        },
                    });
                    let frame = match encode_frame(&value) {
                        Ok(frame) => frame,
                        Err(error) => {
                            fallback_after_zero_bytes(
                                &route_slot,
                                &request,
                                &format!("encode failed: {error}"),
                            );
                            continue;
                        }
                    };
                    match write_all_counting(&mut stream, &frame) {
                        Ok(()) => {
                            pending.insert(
                                rpc_id,
                                PendingAck {
                                    app_id: request.id,
                                    deadline: Instant::now() + ACK_TIMEOUT,
                                },
                            );
                        }
                        Err((error, 0)) => {
                            log::line(&format!(
                                "rex-diff rpc: write {} failed before any bytes: {error}",
                                request.id
                            ));
                            closed = true;
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                            fallback_after_zero_bytes(
                                &route_slot,
                                &request,
                                &format!("write failed before any bytes: {error}"),
                            );
                        }
                        Err((error, written)) => {
                            log::line(&format!(
                                "rex-diff rpc: write {} failed after {written} bytes (no retry): {error}",
                                request.id
                            ));
                            closed = true;
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                        }
                    }
                }
                WriterMsg::Frame(value) => {
                    if closed {
                        continue;
                    }
                    match encode_frame(&value) {
                        Ok(frame) => {
                            if let Err((error, written)) = write_all_counting(&mut stream, &frame) {
                                log::line(&format!(
                                    "rex-diff rpc: reply write failed after {written} bytes: {error}"
                                ));
                                closed = true;
                                let _ = stream.shutdown(std::net::Shutdown::Both);
                            }
                        }
                        Err(error) => {
                            log::line(&format!("rex-diff rpc: reply encode failed: {error}"));
                        }
                    }
                }
                WriterMsg::Ack {
                    rpc_id,
                    result,
                    error,
                } => {
                    let Some(entry) = pending.remove(&rpc_id) else {
                        continue;
                    };
                    if let Some(error) = error {
                        log::line(&format!(
                            "rex-diff rpc: open_diff {} failed: {error}",
                            entry.app_id
                        ));
                    } else {
                        match result
                            .as_ref()
                            .and_then(|value| value.get("ok"))
                            .and_then(Value::as_bool)
                        {
                            Some(true) => {}
                            Some(false) => log::line(&format!(
                                "rex-diff rpc: open_diff {} returned ok=false (no fallback)",
                                entry.app_id
                            )),
                            None => log::line(&format!(
                                "rex-diff rpc: open_diff {} returned an unexpected result (no fallback)",
                                entry.app_id
                            )),
                        }
                    }
                }
                WriterMsg::Close => {
                    if !closed {
                        closed = true;
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        for (_, entry) in pending.drain() {
                            log::line(&format!(
                                "rex-diff rpc: connection closed before open_diff {} was acknowledged (no retry)",
                                entry.app_id
                            ));
                        }
                    }
                }
            }
        }
        if !pending.is_empty() {
            let now = Instant::now();
            let expired: Vec<u64> = pending
                .iter()
                .filter(|(_, entry)| entry.deadline <= now)
                .map(|(id, _)| *id)
                .collect();
            for id in expired {
                if let Some(entry) = pending.remove(&id) {
                    log::line(&format!(
                        "rex-diff rpc: open_diff {} timed out waiting for ack (no fallback)",
                        entry.app_id
                    ));
                }
            }
        }
    }
    for (_, entry) in pending.drain() {
        log::line(&format!(
            "rex-diff rpc: connection ended before open_diff {} was acknowledged (no retry)",
            entry.app_id
        ));
    }
}

fn fallback_after_zero_bytes(
    route_slot: &Arc<Mutex<Option<PathBuf>>>,
    request: &HandoffRequest,
    reason: &str,
) {
    let runtime_dir = lock_mutex(route_slot).clone();
    let Some(runtime_dir) = runtime_dir else {
        log::line(&format!(
            "rex-diff rpc: {reason}; no runtime route for fallback"
        ));
        return;
    };
    match handoff::fallback_if_live(&runtime_dir, request) {
        Ok(true) => log::line(&format!(
            "rex-diff rpc: {reason}; wrote fallback request {}",
            request.id
        )),
        Ok(false) => log::line(&format!(
            "rex-diff rpc: {reason}; no live ttt socket for fallback"
        )),
        Err(error) => log::line(&format!("rex-diff rpc: {reason}; fallback failed: {error}")),
    }
}

fn write_all_counting(stream: &mut UnixStream, bytes: &[u8]) -> Result<(), (io::Error, usize)> {
    let mut written = 0;
    while written < bytes.len() {
        match stream.write(&bytes[written..]) {
            Ok(0) => {
                return Err((
                    io::Error::new(io::ErrorKind::WriteZero, "write zero bytes"),
                    written,
                ));
            }
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err((error, written)),
        }
    }
    Ok(())
}

fn encode_frame(value: &Value) -> Result<Vec<u8>, String> {
    let body = serde_json::to_vec(value).map_err(|error| format!("encode json: {error}"))?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(format!(
            "frame body {} exceeds {MAX_FRAME_BYTES} bytes",
            body.len()
        ));
    }
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut frame = Vec::with_capacity(header.len() + body.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

struct FrameReader<R: BufRead> {
    reader: R,
    max_body: usize,
    max_header: usize,
}

impl<R: BufRead> FrameReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            max_body: MAX_FRAME_BYTES,
            max_header: MAX_HEADER_BYTES,
        }
    }

    #[cfg(test)]
    fn with_limits(reader: R, max_body: usize, max_header: usize) -> Self {
        Self {
            reader,
            max_body,
            max_header,
        }
    }

    fn read_value(&mut self) -> Result<Option<Value>, String> {
        let mut remaining = self.max_header;
        let mut content_length: Option<usize> = None;
        let mut saw_header = false;
        loop {
            match read_header_line(&mut self.reader, &mut remaining, self.max_header)? {
                None => {
                    if saw_header {
                        return Err("unexpected EOF in headers".into());
                    }
                    return Ok(None);
                }
                Some(line) => {
                    saw_header = true;
                    let text = String::from_utf8_lossy(&line);
                    let trimmed = text.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = trimmed.split_once(':')
                        && name.trim().eq_ignore_ascii_case("Content-Length")
                    {
                        let parsed = value
                            .trim()
                            .parse::<usize>()
                            .map_err(|_| format!("bad Content-Length: {}", value.trim()))?;
                        content_length = Some(parsed);
                    }
                }
            }
        }
        let length = content_length.ok_or_else(|| "missing Content-Length header".to_owned())?;
        if length > self.max_body {
            return Err(format!(
                "frame body {length} exceeds {} bytes",
                self.max_body
            ));
        }
        let mut body = vec![0u8; length];
        self.reader
            .read_exact(&mut body)
            .map_err(|error| format!("read body: {error}"))?;
        let value =
            serde_json::from_slice(&body).map_err(|error| format!("invalid json: {error}"))?;
        Ok(Some(value))
    }
}

fn read_header_line<R: BufRead>(
    reader: &mut R,
    remaining: &mut usize,
    max_header: usize,
) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    loop {
        let buf = reader
            .fill_buf()
            .map_err(|error| format!("read headers: {error}"))?;
        if buf.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err("unexpected EOF in headers".into());
        }
        let (take, done) = match buf.iter().position(|&byte| byte == b'\n') {
            Some(index) => (index + 1, true),
            None => (buf.len(), false),
        };
        if take > *remaining {
            return Err(format!("headers exceed {max_header} bytes"));
        }
        line.extend_from_slice(&buf[..take]);
        reader.consume(take);
        *remaining -= take;
        if done {
            return Ok(Some(line));
        }
    }
}

pub(crate) fn validate_runtime_dir(dir: &Path) -> Result<PathBuf, RuntimeDirError> {
    let home = env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .ok_or_else(|| RuntimeDirError::Invalid("HOME is not set".into()))?;
    validate_runtime_dir_in(Path::new(&home), dir)
}

fn validate_runtime_dir_in(home: &Path, dir: &Path) -> Result<PathBuf, RuntimeDirError> {
    let uid = unsafe { libc::getuid() };
    validate_runtime_dir_for(home, dir, uid)
}

fn validate_runtime_dir_for(home: &Path, dir: &Path, uid: u32) -> Result<PathBuf, RuntimeDirError> {
    let root = home.join(".cache").join("anix").join("ttt");
    if !dir.is_absolute() {
        return Err(RuntimeDirError::Invalid(format!(
            "tmpdir {} is not absolute",
            dir.display()
        )));
    }
    if dir
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(RuntimeDirError::Invalid(format!(
            "tmpdir {} contains a relative component",
            dir.display()
        )));
    }
    if !dir.starts_with(&root) || dir == root {
        return Err(RuntimeDirError::Invalid(format!(
            "tmpdir {} is outside {}",
            dir.display(),
            root.display()
        )));
    }
    let dir_meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(RuntimeDirError::NotFound);
        }
        Err(error) => {
            return Err(RuntimeDirError::Invalid(format!(
                "stat {}: {error}",
                dir.display()
            )));
        }
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(RuntimeDirError::Invalid(format!(
            "runtime dir {} is not a real directory",
            dir.display()
        )));
    }
    if dir_meta.uid() != uid {
        return Err(RuntimeDirError::Invalid(format!(
            "runtime dir {} is owned by uid {}, expected {uid}",
            dir.display(),
            dir_meta.uid()
        )));
    }
    let root_meta = match fs::symlink_metadata(&root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(RuntimeDirError::NotFound);
        }
        Err(error) => {
            return Err(RuntimeDirError::Invalid(format!(
                "stat {}: {error}",
                root.display()
            )));
        }
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() || root_meta.uid() != uid {
        return Err(RuntimeDirError::Invalid(format!(
            "{} is not a private directory owned by uid {uid}",
            root.display()
        )));
    }
    let canonical_root = fs::canonicalize(&root).map_err(|error| {
        RuntimeDirError::Invalid(format!("canonicalize {}: {error}", root.display()))
    })?;
    let canonical_dir = fs::canonicalize(dir).map_err(|error| {
        RuntimeDirError::Invalid(format!("canonicalize {}: {error}", dir.display()))
    })?;
    if canonical_dir.parent() != Some(canonical_root.as_path()) {
        return Err(RuntimeDirError::Invalid(format!(
            "{} is not a runtime directory under {}",
            dir.display(),
            canonical_root.display()
        )));
    }
    let Some(name) = canonical_dir.file_name().and_then(|name| name.to_str()) else {
        return Err(RuntimeDirError::Invalid(format!(
            "{} has no runtime directory name",
            dir.display()
        )));
    };
    if name == REX_DIFF_DIR || !is_runtime_dir_name(name) {
        return Err(RuntimeDirError::Invalid(format!(
            "{name} is not a runtime directory name"
        )));
    }
    let canonical_meta = fs::symlink_metadata(&canonical_dir).map_err(|error| {
        RuntimeDirError::Invalid(format!("stat {}: {error}", canonical_dir.display()))
    })?;
    if canonical_meta.file_type().is_symlink()
        || !canonical_meta.is_dir()
        || canonical_meta.uid() != uid
    {
        return Err(RuntimeDirError::Invalid(format!(
            "runtime dir {} is not owned by uid {uid}",
            canonical_dir.display()
        )));
    }
    Ok(canonical_dir)
}

fn is_runtime_dir_name(name: &str) -> bool {
    let Some((session, window)) = name.split_once('-') else {
        return false;
    };
    !session.is_empty()
        && !window.is_empty()
        && !window.contains('-')
        && session.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && window.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

pub(crate) fn ensure_fallback_dir(runtime_dir: &Path) -> Result<PathBuf, String> {
    let uid = unsafe { libc::getuid() };
    let dir = runtime_dir.join(REX_DIFF_DIR);
    match fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
                return Err(format!(
                    "{} is not a private directory owned by uid {uid}",
                    dir.display()
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("mkdir {}: {error}", dir.display())),
            }
            let meta = fs::symlink_metadata(&dir)
                .map_err(|error| format!("stat {}: {error}", dir.display()))?;
            if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
                return Err(format!(
                    "{} is not a private directory owned by uid {uid}",
                    dir.display()
                ));
            }
        }
        Err(error) => return Err(format!("stat {}: {error}", dir.display())),
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("chmod {}: {error}", dir.display()))?;
    let meta =
        fs::symlink_metadata(&dir).map_err(|error| format!("stat {}: {error}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
        return Err(format!(
            "{} is not a private directory owned by uid {uid}",
            dir.display()
        ));
    }
    Ok(dir)
}

fn spawn_cleanup_thread() {
    if CLEANUP_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = thread::Builder::new()
        .name("rex-diff-cleanup".into())
        .spawn(|| {
            loop {
                if let Some(home) = env::var_os("HOME").filter(|home| !home.is_empty()) {
                    let root = Path::new(&home).join(".cache").join("anix").join("ttt");
                    cleanup_once_in(&root, handoff::now_secs());
                }
                thread::sleep(CLEANUP_INTERVAL);
            }
        });
    if spawned.is_err() {
        CLEANUP_STARTED.store(false, Ordering::SeqCst);
        log::line("rex-diff: cannot start fallback cleanup thread");
    }
}

pub(crate) fn cleanup_once_in(root: &Path, now: u64) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let uid = unsafe { libc::getuid() };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == REX_DIFF_DIR || !is_runtime_dir_name(name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
            continue;
        }
        cleanup_rex_diff_dir(&entry.path().join(REX_DIFF_DIR), now);
    }
}

fn cleanup_rex_diff_dir(dir: &Path, now: u64) {
    let uid = unsafe { libc::getuid() };
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_file()
            && let Some(name) = entry.file_name().to_str()
        {
            files.push((name.to_owned(), entry.path(), meta));
        }
    }
    let mut remove_early = Vec::new();
    let mut remove_acks = Vec::new();
    for (name, path, meta) in &files {
        if let Some(id) = name.strip_suffix(".req") {
            let ack_name = format!("{id}.ack");
            let acked = files.iter().any(|(other, _, other_meta)| {
                *other == ack_name && other_meta.file_type().is_file()
            });
            if acked || file_stale(meta, now) {
                remove_early.push(path.clone());
                if acked
                    && let Some((_, ack_path, _)) =
                        files.iter().find(|(other, _, _)| *other == ack_name)
                {
                    remove_acks.push(ack_path.clone());
                }
            }
        } else if let Some(id) = name.strip_suffix(".ack") {
            let req_name = format!("{id}.req");
            let has_req = files.iter().any(|(other, _, _)| *other == req_name);
            if !has_req && file_stale(meta, now) {
                remove_acks.push(path.clone());
            }
        } else if name.starts_with('.') && name.ends_with(".tmp") && file_stale(meta, now) {
            remove_early.push(path.clone());
        }
    }
    remove_early.sort();
    remove_early.dedup();
    remove_acks.sort();
    remove_acks.dedup();
    for path in remove_early {
        let _ = fs::remove_file(path);
    }
    for path in remove_acks {
        let _ = fs::remove_file(path);
    }
}

fn file_stale(meta: &fs::Metadata, now: u64) -> bool {
    let mtime = meta.mtime().max(0) as u64;
    handoff::age_expired(mtime, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::handoff::{self, HandoffOutcome};

    struct TempHome {
        path: PathBuf,
    }

    impl TempHome {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = env::temp_dir().join(format!(
                "rex-anix-lane-c-{label}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn frame_for(body: &str) -> Vec<u8> {
        format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
    }

    #[test]
    fn frames_roundtrip_and_reject_bad_input() {
        let value = json!({"jsonrpc": "2.0", "method": "hello", "params": {"tmpdir": "/x"}});
        let frame = encode_frame(&value).unwrap();
        assert!(frame.starts_with(b"Content-Length: "));
        let split = frame
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        assert_eq!(&frame[split + 4..], serde_json::to_vec(&value).unwrap());
        let mut reader = FrameReader::new(BufReader::new(Cursor::new(frame)));
        assert_eq!(reader.read_value().unwrap(), Some(value));
        assert_eq!(reader.read_value().unwrap(), None);

        let body = b"{\"jsonrpc\":\"2.0\",\"method\":\"hello\"}";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"Content-Type: application/json\r\n");
        bytes.extend_from_slice(format!("Content-Length: {}\n\n", body.len()).as_bytes());
        bytes.extend_from_slice(body);
        let mut reader = FrameReader::new(BufReader::new(Cursor::new(bytes)));
        assert_eq!(reader.read_value().unwrap().unwrap()["method"], "hello");

        let mut reader = FrameReader::new(BufReader::new(Cursor::new(frame_for("{"))));
        assert!(reader.read_value().is_err());

        let mut reader =
            FrameReader::new(BufReader::new(Cursor::new(b"X-Test: 1\r\n\r\n".to_vec())));
        assert!(reader.read_value().unwrap_err().contains("Content-Length"));

        let mut reader = FrameReader::with_limits(
            BufReader::new(Cursor::new(b"Content-Length: 100\r\n\r\n{}".to_vec())),
            10,
            1024,
        );
        assert!(reader.read_value().unwrap_err().contains("exceeds 10"));

        let mut reader = FrameReader::with_limits(
            BufReader::new(Cursor::new(
                b"Content-Length: 2\r\nX: 1234567890\r\n\r\n{}".to_vec(),
            )),
            1024,
            16,
        );
        assert!(reader.read_value().unwrap_err().contains("headers exceed"));

        let mut reader = FrameReader::new(BufReader::new(Cursor::new(
            b"Content-Length: 10\r\n\r\n{}".to_vec(),
        )));
        assert!(reader.read_value().is_err());
    }

    #[test]
    fn validates_runtime_directories() {
        let temp = TempHome::new("validate");
        let root = temp.path.join(".cache").join("anix").join("ttt");
        let runtime = root.join("abc12345-def67890");
        fs::create_dir_all(&runtime).unwrap();
        fs::create_dir_all(root.join("rex-diff")).unwrap();
        fs::create_dir_all(root.join("a-b-c")).unwrap();
        let uid = unsafe { libc::getuid() };

        let canonical = fs::canonicalize(&runtime).unwrap();
        assert_eq!(
            validate_runtime_dir_for(&temp.path, &runtime, uid).unwrap(),
            canonical
        );
        assert_eq!(
            validate_runtime_dir_for(&temp.path, &runtime, uid.wrapping_add(1)),
            Err(RuntimeDirError::Invalid(format!(
                "runtime dir {} is owned by uid {}, expected {}",
                runtime.display(),
                uid,
                uid.wrapping_add(1)
            )))
        );
        assert_eq!(
            validate_runtime_dir_for(&temp.path, &root.join("missing-12345678"), uid),
            Err(RuntimeDirError::NotFound)
        );
        assert!(matches!(
            validate_runtime_dir_for(&temp.path, &root, uid),
            Err(RuntimeDirError::Invalid(_))
        ));
        assert!(matches!(
            validate_runtime_dir_for(&temp.path, &root.join("rex-diff"), uid),
            Err(RuntimeDirError::Invalid(_))
        ));
        assert!(matches!(
            validate_runtime_dir_for(&temp.path, &root.join("a-b-c"), uid),
            Err(RuntimeDirError::Invalid(_))
        ));
        assert!(matches!(
            validate_runtime_dir_for(&temp.path, &Path::new("/tmp/not-under-home"), uid),
            Err(RuntimeDirError::Invalid(_))
        ));
        assert!(matches!(
            validate_runtime_dir_for(
                &temp.path,
                &root
                    .join("abc12345-def67890")
                    .join("..")
                    .join("abc12345-def67890"),
                uid
            ),
            Err(RuntimeDirError::Invalid(_))
        ));

        let link = root.join("deadbeef-cafebabe");
        std::os::unix::fs::symlink(&runtime, &link).unwrap();
        assert!(matches!(
            validate_runtime_dir_for(&temp.path, &link, uid),
            Err(RuntimeDirError::Invalid(_))
        ));

        fs::write(root.join("11112222-33334444"), b"x").unwrap();
        assert!(matches!(
            validate_runtime_dir_for(&temp.path, &root.join("11112222-33334444"), uid),
            Err(RuntimeDirError::Invalid(_))
        ));
    }

    #[test]
    fn server_socket_is_private_and_single_owner() {
        let temp = TempHome::new("owner");
        let dir = temp
            .path
            .join(".cache")
            .join("anix")
            .join("ttt")
            .join(REX_DIFF_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let socket_path = dir.join(RPC_SOCKET);
        let stale = UnixListener::bind(&socket_path).unwrap();
        drop(stale);

        start_server_in(&temp.path).unwrap();
        let dir_meta = fs::symlink_metadata(&dir).unwrap();
        let socket_meta = fs::symlink_metadata(&socket_path).unwrap();
        let lock_meta = fs::symlink_metadata(dir.join(LOCK_FILE)).unwrap();
        assert_eq!(dir_meta.mode() & 0o777, 0o700);
        assert_eq!(socket_meta.mode() & 0o777, 0o600);
        assert_eq!(lock_meta.mode() & 0o777, 0o600);
        assert!(socket_meta.file_type().is_socket());
        let inode = socket_meta.ino();
        let first = UnixStream::connect(&socket_path).unwrap();
        drop(first);

        start_server_in(&temp.path).unwrap();
        let second = fs::symlink_metadata(&socket_path).unwrap();
        assert_eq!(second.ino(), inode);
        let still_works = UnixStream::connect(&socket_path).unwrap();
        drop(still_works);
    }

    #[test]
    fn cleanup_removes_acked_stale_and_orphan_files() {
        let temp = TempHome::new("cleanup");
        let root = temp.path.join(".cache").join("anix").join("ttt");
        let rexdir = root.join("abcd1234-ef567890").join(REX_DIFF_DIR);
        fs::create_dir_all(&rexdir).unwrap();
        fs::set_permissions(&rexdir, fs::Permissions::from_mode(0o700)).unwrap();
        let now = handoff::now_secs();

        fs::write(rexdir.join("acked.req"), b"{}").unwrap();
        fs::write(rexdir.join("acked.ack"), b"").unwrap();
        fs::write(rexdir.join("stale.req"), b"{}").unwrap();
        let stale_file = OpenOptions::new()
            .write(true)
            .open(rexdir.join("stale.req"))
            .unwrap();
        stale_file
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(now.saturating_sub(120)))
            .unwrap();
        drop(stale_file);
        fs::write(rexdir.join("fresh.req"), b"{}").unwrap();
        fs::write(rexdir.join("orphan.ack"), b"").unwrap();
        let orphan_file = OpenOptions::new()
            .write(true)
            .open(rexdir.join("orphan.ack"))
            .unwrap();
        orphan_file
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(now.saturating_sub(120)))
            .unwrap();
        drop(orphan_file);
        fs::write(rexdir.join(".stale.tmp"), b"{}").unwrap();
        let temp_file = OpenOptions::new()
            .write(true)
            .open(rexdir.join(".stale.tmp"))
            .unwrap();
        temp_file
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(now.saturating_sub(120)))
            .unwrap();
        drop(temp_file);

        cleanup_once_in(&root, now);
        assert!(!rexdir.join("acked.req").exists());
        assert!(!rexdir.join("acked.ack").exists());
        assert!(!rexdir.join("stale.req").exists());
        assert!(!rexdir.join("orphan.ack").exists());
        assert!(!rexdir.join(".stale.tmp").exists());
        assert!(rexdir.join("fresh.req").exists());

        cleanup_once_in(&root, now + FALLBACK_TTL_SECS + 1);
        assert!(!rexdir.join("fresh.req").exists());
    }

    #[test]
    fn peer_uid_matches_current_process() {
        let (left, right) = UnixStream::pair().unwrap();
        let uid = unsafe { libc::getuid() };
        assert_eq!(peer_uid(&left).unwrap(), uid);
        assert_eq!(peer_uid(&right).unwrap(), uid);
    }

    #[test]
    fn rpc_roundtrip_over_unix_socket_registers_route_and_acks() {
        let temp = TempHome::new("roundtrip");
        let root = temp.path.join(".cache").join("anix").join("ttt");
        let runtime = root.join("abc12345-def67890");
        fs::create_dir_all(&runtime).unwrap();
        start_server_in(&temp.path).unwrap();
        let socket_path = root.join(REX_DIFF_DIR).join(RPC_SOCKET);
        let canonical = fs::canonicalize(&runtime).unwrap();

        let stream = UnixStream::connect(&socket_path).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = FrameReader::new(BufReader::new(stream));
        let hello = json!({
            "jsonrpc": "2.0",
            "method": "hello",
            "params": {"tmpdir": runtime.to_string_lossy()},
        });
        writer.write_all(&encode_frame(&hello).unwrap()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while !has_route(&canonical) {
            assert!(Instant::now() < deadline, "hello was not registered");
            thread::sleep(Duration::from_millis(10));
        }

        let patch =
            "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-old\n+new\n";
        assert_eq!(
            handoff::deliver_to_runtime(&canonical, "f.txt (diff)", "/tmp/f.txt", patch),
            HandoffOutcome::Sent
        );
        let request = reader.read_value().unwrap().expect("open_diff frame");
        assert_eq!(request["jsonrpc"], "2.0");
        assert_eq!(request["method"], "open_diff");
        let rpc_id = request["id"].as_u64().unwrap();
        let params = &request["params"];
        assert_eq!(params["title"], "f.txt (diff)");
        assert_eq!(params["path"], "/tmp/f.txt");
        assert_eq!(params["patch"], patch);
        let app_id = params["id"].as_str().unwrap();
        assert!(handoff::is_safe_id(app_id));

        let reply = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {"ok": true},
        });
        writer.write_all(&encode_frame(&reply).unwrap()).unwrap();
        assert!(!runtime.join(REX_DIFF_DIR).exists());

        drop(writer);
        drop(reader);
        let deadline = Instant::now() + Duration::from_secs(2);
        while has_route(&canonical) {
            assert!(Instant::now() < deadline, "route was not unregistered");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn fallback_roundtrip_writes_atomic_request_and_cleans_after_ack() {
        let temp = TempHome::new("fallback");
        let root = temp.path.join(".cache").join("anix").join("ttt");
        let runtime = root.join("abc12345-def67890");
        fs::create_dir_all(&runtime).unwrap();
        let canonical = fs::canonicalize(&runtime).unwrap();

        assert_eq!(
            handoff::deliver_to_runtime(
                &canonical,
                "f (diff)",
                "/tmp/f",
                "diff --git a/f b/f\n@@ -1 +1 @@\n-a\n+b\n"
            ),
            HandoffOutcome::NoReceiver
        );

        let ttt_dir = runtime.join(format!("ttt-{}", unsafe { libc::getuid() }));
        fs::create_dir_all(&ttt_dir).unwrap();
        let ttt_socket = ttt_dir.join("1.sock");
        let listener = UnixListener::bind(&ttt_socket).unwrap();
        let patch = "diff --git a/f b/f\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(
            handoff::deliver_to_runtime(&canonical, "f (diff)", "/tmp/f", patch),
            HandoffOutcome::Sent
        );
        let rexdir = runtime.join(REX_DIFF_DIR);
        let entries: Vec<_> = fs::read_dir(&rexdir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].ends_with(".req"));
        assert!(!entries[0].starts_with('.'));
        let request_path = rexdir.join(&entries[0]);
        let value: Value = serde_json::from_slice(&fs::read(&request_path).unwrap()).unwrap();
        assert_eq!(value["title"], "f (diff)");
        assert_eq!(value["path"], "/tmp/f");
        assert_eq!(value["patch"], patch);
        assert!(value["ts"].as_u64().is_some());
        let id = value["id"].as_str().unwrap();
        assert!(handoff::is_safe_id(id));
        assert_eq!(fs::symlink_metadata(&rexdir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            fs::symlink_metadata(&request_path).unwrap().mode() & 0o777,
            0o600
        );

        fs::write(rexdir.join(format!("{id}.ack")), b"").unwrap();
        cleanup_once_in(&root, handoff::now_secs());
        assert!(!request_path.exists());
        assert!(!rexdir.join(format!("{id}.ack")).exists());
        drop(listener);
    }

    #[test]
    #[ignore]
    fn python_fake_ttt_client_roundtrip() {
        let Ok(script) = env::var("REX_LANE_C_PYTHON_CLIENT") else {
            return;
        };
        let temp = TempHome::new("python");
        let root = temp.path.join(".cache").join("anix").join("ttt");
        let runtime = root.join("abc12345-def67890");
        fs::create_dir_all(&runtime).unwrap();
        start_server_in(&temp.path).unwrap();
        let socket_path = root.join(REX_DIFF_DIR).join(RPC_SOCKET);
        let canonical = fs::canonicalize(&runtime).unwrap();

        let mut child = std::process::Command::new("python3")
            .arg(&script)
            .arg(&socket_path)
            .arg(&canonical)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !has_route(&canonical) {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("python client exited before hello: {status}");
            }
            assert!(Instant::now() < deadline, "python hello was not registered");
            thread::sleep(Duration::from_millis(20));
        }

        let patch = "diff --git a/demo.txt b/demo.txt\n--- a/demo.txt\n+++ b/demo.txt\n@@ -1 +1 @@\n-old\n+new\n";
        assert_eq!(
            handoff::deliver_to_runtime(&canonical, "demo.txt (diff)", "/tmp/demo.txt", patch),
            HandoffOutcome::Sent
        );
        let status_deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= status_deadline {
                let _ = child.kill();
                panic!("python client timed out");
            }
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "python client failed: {status}");
        thread::sleep(Duration::from_millis(150));
        assert!(!runtime.join(REX_DIFF_DIR).exists());
    }
}
