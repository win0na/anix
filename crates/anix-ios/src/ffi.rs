//! C ABI entry points for the guest runtime.
//!
//! Every function is `extern "C"`, null-checks its pointer arguments, and is
//! wrapped in [`catch_unwind`] so no Rust panic crosses into Swift. Session
//! handles are validated against a registry before they are dereferenced, so a
//! stale or foreign pointer is rejected instead of read.
//!
//! Ownership rules:
//!
//! - [`anix_session_create`] returns a handle the caller owns and must pass to
//!   [`anix_session_destroy`] exactly once.
//! - Buffers passed in are borrowed for the call only; the library never keeps
//!   a pointer past return.
//! - Out parameters are written only when their function documents it.

use std::ffi::{c_char, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::ptr;

use anix_emu::audio::AudioFormat;

use crate::abi::{
    AnixAudioMicPermission, AnixAudioOutputRoute, AnixAudioSampleFormat, AnixAudioSessionState,
    AnixAudioStats, AnixRunOutcome, AnixStatus,
};
use crate::session::{self, AnixSession};

/// Wraps a status-returning body so a panic becomes [`AnixStatus::Panic`].
fn guard(body: impl FnOnce() -> AnixStatus) -> AnixStatus {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(status) => status,
        Err(_) => AnixStatus::Panic,
    }
}

/// Reads a NUL-terminated UTF-8 C string, allowing an empty string.
///
/// # Safety
///
/// `ptr` must be null or point to a NUL-terminated byte string readable for
/// the duration of the returned borrow.
unsafe fn c_string_utf8<'a>(ptr: *const c_char) -> Result<&'a str, AnixStatus> {
    if ptr.is_null() {
        return Err(AnixStatus::InvalidArgument);
    }
    // SAFETY: ptr is non-null and NUL-terminated per the contract.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    std::str::from_utf8(bytes).map_err(|_| AnixStatus::InvalidArgument)
}

/// Publishes JSON output using the required-size buffer protocol.
///
/// # Safety
///
/// `out_len` must be writable. `out` must be null or point to `capacity`
/// writable bytes.
unsafe fn copy_json_output(
    out: *mut u8,
    capacity: usize,
    out_len: *mut usize,
    bytes: &[u8],
) -> AnixStatus {
    // SAFETY: out_len is writable per the contract.
    unsafe { *out_len = bytes.len() };
    if out.is_null() || bytes.len() > capacity {
        return AnixStatus::BufferTooSmall;
    }
    // SAFETY: out is writable for capacity bytes and capacity >= bytes.len().
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
    AnixStatus::Ok
}

/// Converts NUL-terminated bytes into a host path.
#[cfg(unix)]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    PathBuf::from(OsStr::from_bytes(bytes))
}

/// Converts NUL-terminated bytes into a host path.
#[cfg(not(unix))]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// Creates a session that runs `elf_path` inside the guest filesystem rooted at
/// `root`.
///
/// Both paths are NUL-terminated byte strings. `elf_path` is resolved by the
/// guest VFS, so an absolute path starts at `root` and `..` cannot leave it.
/// On success `*out_session` receives a handle the caller owns; on failure it
/// is set to null.
///
/// # Safety
///
/// - `root` and `elf_path` must be valid pointers to NUL-terminated byte
///   strings that stay readable for the duration of the call.
/// - `out_session` must be a valid, writable pointer to a `*mut AnixSession`.
/// - The returned handle must be destroyed exactly once with
///   [`anix_session_destroy`] and must not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn anix_session_create(
    root: *const c_char,
    elf_path: *const c_char,
    out_session: *mut *mut AnixSession,
) -> AnixStatus {
    guard(|| {
        if out_session.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: out_session is writable per the contract.
        unsafe { *out_session = ptr::null_mut() };
        if root.is_null() || elf_path.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: both pointers are NUL-terminated strings per the contract.
        let root = bytes_to_path(unsafe { CStr::from_ptr(root) }.to_bytes());
        let elf_path = bytes_to_path(unsafe { CStr::from_ptr(elf_path) }.to_bytes());
        if root.as_os_str().is_empty() || elf_path.as_os_str().is_empty() {
            return AnixStatus::InvalidArgument;
        }
        match session::create(&root, &elf_path) {
            Ok(handle) => {
                // SAFETY: out_session is writable per the contract.
                unsafe { *out_session = handle };
                AnixStatus::Ok
            }
            Err(status) => status,
        }
    })
}

/// Runs at most `budget` guest instructions and reports what happened.
///
/// A budget of zero executes nothing and reports
/// [`AnixRunOutcome::BudgetExhausted`]. Calling run on an exited process
/// reports [`AnixRunOutcome::Exited`] again without executing anything.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `out_outcome` must be a valid, writable pointer to an [`AnixRunOutcome`].
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_run(
    session: *mut AnixSession,
    budget: u64,
    out_outcome: *mut AnixRunOutcome,
) -> AnixStatus {
    guard(|| {
        if out_outcome.is_null() {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                let state = &mut *session.state();
                match state.process.run_slice(budget, &mut state.kernel) {
                    anix_emu::process::RunOutcome::Running => AnixRunOutcome::Running,
                    anix_emu::process::RunOutcome::Exited(_) => AnixRunOutcome::Exited,
                    anix_emu::process::RunOutcome::BudgetExhausted => {
                        AnixRunOutcome::BudgetExhausted
                    }
                }
            })
        };
        match result {
            Ok(outcome) => {
                // SAFETY: out_outcome is writable per the contract.
                unsafe { *out_outcome = outcome };
                AnixStatus::Ok
            }
            Err(status) => status,
        }
    })
}

/// Queues `len` bytes from `data` as terminal input for the guest.
///
/// At most one mebibyte is buffered; when `out_written` is not null it receives
/// the number of bytes accepted. The caller can retry the rest after the guest
/// has read some input. A zero length is always accepted, even with a null
/// `data`.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `data` must point to `len` readable bytes when `len` is non-zero.
/// - `out_written`, when not null, must be a valid writable pointer.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_write_input(
    session: *mut AnixSession,
    data: *const u8,
    len: usize,
    out_written: *mut usize,
) -> AnixStatus {
    guard(|| {
        if len > 0 && data.is_null() {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                let bytes = if len == 0 {
                    &[][..]
                } else {
                    // SAFETY: data points to len readable bytes per the contract.
                    std::slice::from_raw_parts(data, len)
                };
                let accepted = session.state().kernel.host.push_input(bytes);
                if !out_written.is_null() {
                    // SAFETY: out_written is null or writable per the contract.
                    *out_written = accepted;
                }
            })
        };
        result.map_or_else(|status| status, |()| AnixStatus::Ok)
    })
}

/// Copies up to `capacity` bytes of captured terminal output into `buffer`.
///
/// Output that does not fit stays buffered for the next call. `out_read`
/// receives the number of bytes copied; it is required even when `capacity` is
/// zero. `buffer` may be null only when `capacity` is zero.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `buffer` must point to `capacity` writable bytes when `capacity` is
///   non-zero.
/// - `out_read` must be a valid, writable pointer to a `usize`.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_read_output(
    session: *mut AnixSession,
    buffer: *mut u8,
    capacity: usize,
    out_read: *mut usize,
) -> AnixStatus {
    guard(|| {
        if out_read.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: out_read is writable per the contract.
        unsafe { *out_read = 0 };
        if capacity > 0 && buffer.is_null() {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                if capacity == 0 {
                    return 0;
                }
                // SAFETY: buffer points to capacity writable bytes per the contract.
                let output = std::slice::from_raw_parts_mut(buffer, capacity);
                session.state().kernel.host.read_output(output)
            })
        };
        match result {
            Ok(read) => {
                // SAFETY: out_read is writable per the contract.
                unsafe { *out_read = read };
                AnixStatus::Ok
            }
            Err(status) => status,
        }
    })
}

/// Writes the guest exit code to `out_code`.
///
/// Returns [`AnixStatus::NotExited`] while the guest is still running, in
/// which case `out_code` is left untouched.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `out_code` must be a valid, writable pointer to an `i32`.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_exit_status(
    session: *mut AnixSession,
    out_code: *mut i32,
) -> AnixStatus {
    guard(|| {
        if out_code.is_null() {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| session.state().process.exit_status())
        };
        match result {
            Ok(Some(code)) => {
                // SAFETY: out_code is writable per the contract.
                unsafe { *out_code = code };
                AnixStatus::Ok
            }
            Ok(None) => AnixStatus::NotExited,
            Err(status) => status,
        }
    })
}

/// Requests the guest exit with `code`, truncating it to the low eight bits.
///
/// The process stops at the next run; [`anix_session_run`] then reports
/// [`AnixRunOutcome::Exited`].
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_request_exit(
    session: *mut AnixSession,
    code: i32,
) -> AnixStatus {
    guard(|| {
        unsafe {
            session::with_session(session, |session| {
                session.state().process.request_exit(code);
            })
        }
        .map_or_else(|status| status, |()| AnixStatus::Ok)
    })
}

/// Destroys a session and frees its runtime state.
///
/// Returns [`AnixStatus::NullHandle`] for a null handle and
/// [`AnixStatus::InvalidHandle`] for a handle that was already destroyed or
/// never came from [`anix_session_create`]. After a successful call the handle
/// is dangling and must not be used again.
///
/// # Safety
///
/// `session` must be null or a live handle from [`anix_session_create`], and
/// no other thread may be using it.
#[no_mangle]
pub unsafe extern "C" fn anix_session_destroy(session: *mut AnixSession) -> AnixStatus {
    guard(|| unsafe { session::destroy(session) })
}

/// Queues `len` bytes of guest playback PCM in the given format.
///
/// `sample_format` is the raw `AnixAudioSampleFormat` discriminant; unknown
/// values return [`AnixStatus::InvalidArgument`]. The format is validated,
/// `len` must be a whole number of frames within the buffer and pending byte
/// limits, and the payload is copied only after those checks pass. The bridge
/// converts queued buffers to the fixed host format when they drain. A zero
/// length is accepted even with a null `data`.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `data` must point to `len` readable bytes when `len` is non-zero.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_push(
    session: *mut AnixSession,
    sample_rate: u32,
    channels: u8,
    sample_format: i32,
    data: *const u8,
    len: usize,
) -> AnixStatus {
    guard(|| {
        let sample_format = match AnixAudioSampleFormat::try_from(sample_format) {
            Ok(format) => format,
            Err(()) => return AnixStatus::InvalidArgument,
        };
        if len > 0 && data.is_null() {
            return AnixStatus::InvalidArgument;
        }
        if len > isize::MAX as usize {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                let format = AudioFormat::new(sample_rate, channels, sample_format.into());
                let mut state = session.state();
                let audio = state.kernel.host.audio_mut();
                audio.prepare_push(format, len)?;
                let bytes = if len == 0 {
                    &[][..]
                } else {
                    // SAFETY: data points to len readable bytes per the contract,
                    // and prepare_push accepted the bounded frame-aligned length.
                    std::slice::from_raw_parts(data, len)
                };
                audio.push(format, bytes)
            })
        };
        match result {
            Ok(Ok(())) => AnixStatus::Ok,
            Ok(Err(error)) => AnixStatus::from(error),
            Err(status) => status,
        }
    })
}

/// Queues `len` bytes of host microphone PCM converted to the given guest
/// format.
///
/// The input bytes use the fixed host format: 48 kHz stereo `f32`
/// little-endian. The format arguments describe the guest format to convert
/// to, and `sample_format` is the raw `AnixAudioSampleFormat` discriminant;
/// unknown values return [`AnixStatus::InvalidArgument`]. Permission, input
/// availability, guest format, queue capacity, and byte bounds are checked
/// before the payload is copied. A zero length is accepted even with a null
/// `data`. Captures meant for `/dev/anix-audio` use its fixed 48 kHz stereo
/// S16LE guest format.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `data` must point to `len` readable bytes when `len` is non-zero.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_capture(
    session: *mut AnixSession,
    sample_rate: u32,
    channels: u8,
    sample_format: i32,
    data: *const u8,
    len: usize,
) -> AnixStatus {
    guard(|| {
        let sample_format = match AnixAudioSampleFormat::try_from(sample_format) {
            Ok(format) => format,
            Err(()) => return AnixStatus::InvalidArgument,
        };
        if len > 0 && data.is_null() {
            return AnixStatus::InvalidArgument;
        }
        if len > isize::MAX as usize {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                let guest_format = AudioFormat::new(sample_rate, channels, sample_format.into());
                let mut state = session.state();
                let audio = state.kernel.host.audio_mut();
                audio.prepare_capture(guest_format, len)?;
                let bytes = if len == 0 {
                    &[][..]
                } else {
                    // SAFETY: data points to len readable bytes per the contract,
                    // and prepare_capture accepted the bounded frame-aligned length.
                    std::slice::from_raw_parts(data, len)
                };
                audio.capture(guest_format, bytes)
            })
        };
        match result {
            Ok(Ok(())) => AnixStatus::Ok,
            Ok(Err(error)) => AnixStatus::from(error),
            Err(status) => status,
        }
    })
}

/// Copies up to `capacity` bytes of host-format playback audio into `buffer`.
///
/// Converted audio that does not fit stays buffered for the next call.
/// `out_read` receives the number of bytes copied and is set to zero on error.
/// It is required even when `capacity` is zero. `buffer` may be null only when
/// `capacity` is zero. Nothing is returned while the audio session is paused.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `buffer` must point to `capacity` writable bytes when `capacity` is
///   non-zero.
/// - `out_read` must be a valid, writable pointer to a `usize`.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_read_playback(
    session: *mut AnixSession,
    buffer: *mut u8,
    capacity: usize,
    out_read: *mut usize,
) -> AnixStatus {
    guard(|| {
        if out_read.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: out_read is writable per the contract.
        unsafe { *out_read = 0 };
        if capacity > 0 && buffer.is_null() {
            return AnixStatus::InvalidArgument;
        }
        if capacity > isize::MAX as usize {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                if capacity == 0 {
                    return 0;
                }
                // SAFETY: buffer points to capacity writable bytes per the contract.
                let output = std::slice::from_raw_parts_mut(buffer, capacity);
                let mut state = session.state();
                state.kernel.host.audio_mut().read_playback(output)
            })
        };
        match result {
            Ok(read) => {
                // SAFETY: out_read is writable per the contract.
                unsafe { *out_read = read };
                AnixStatus::Ok
            }
            Err(status) => status,
        }
    })
}

/// Copies up to `capacity` bytes of guest-format capture audio into `buffer`.
///
/// Follows the same buffering, zero-capacity, and error rules as
/// [`anix_session_audio_read_playback`].
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `buffer` must point to `capacity` writable bytes when `capacity` is
///   non-zero.
/// - `out_read` must be a valid, writable pointer to a `usize`.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_read_capture(
    session: *mut AnixSession,
    buffer: *mut u8,
    capacity: usize,
    out_read: *mut usize,
) -> AnixStatus {
    guard(|| {
        if out_read.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: out_read is writable per the contract.
        unsafe { *out_read = 0 };
        if capacity > 0 && buffer.is_null() {
            return AnixStatus::InvalidArgument;
        }
        if capacity > isize::MAX as usize {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                if capacity == 0 {
                    return 0;
                }
                // SAFETY: buffer points to capacity writable bytes per the contract.
                let output = std::slice::from_raw_parts_mut(buffer, capacity);
                let mut state = session.state();
                state.kernel.host.audio_mut().read_capture(output)
            })
        };
        match result {
            Ok(read) => {
                // SAFETY: out_read is writable per the contract.
                unsafe { *out_read = read };
                AnixStatus::Ok
            }
            Err(status) => status,
        }
    })
}

/// Records the host output route and whether audio input is available.
///
/// Changing the route does not change the audio session state or discard
/// queued audio.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_set_route(
    session: *mut AnixSession,
    route: i32,
    input_available: bool,
) -> AnixStatus {
    guard(|| {
        let route = match AnixAudioOutputRoute::try_from(route) {
            Ok(route) => route,
            Err(()) => return AnixStatus::InvalidArgument,
        };
        unsafe {
            session::with_session(session, |session| {
                let mut state = session.state();
                state
                    .kernel
                    .host
                    .audio_mut()
                    .set_route(route.into(), input_available);
            })
        }
        .map_or_else(|status| status, |()| AnixStatus::Ok)
    })
}

/// Records the host microphone permission.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_set_mic_permission(
    session: *mut AnixSession,
    permission: i32,
) -> AnixStatus {
    guard(|| {
        let permission = match AnixAudioMicPermission::try_from(permission) {
            Ok(permission) => permission,
            Err(()) => return AnixStatus::InvalidArgument,
        };
        unsafe {
            session::with_session(session, |session| {
                let mut state = session.state();
                state
                    .kernel
                    .host
                    .audio_mut()
                    .set_mic_permission(permission.into());
            })
        }
        .map_or_else(|status| status, |()| AnixStatus::Ok)
    })
}

/// Requests a transition of the audio session state.
///
/// Returns [`AnixStatus::AudioInvalidTransition`] and leaves the current state
/// unchanged when the transition is not allowed.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_set_state(
    session: *mut AnixSession,
    state: i32,
) -> AnixStatus {
    guard(|| {
        let state = match AnixAudioSessionState::try_from(state) {
            Ok(state) => state,
            Err(()) => return AnixStatus::InvalidArgument,
        };
        let result = unsafe {
            session::with_session(session, |session| {
                let mut guard = session.state();
                guard.kernel.host.audio_mut().set_state(state.into())
            })
        };
        match result {
            Ok(Ok(())) => AnixStatus::Ok,
            Ok(Err(error)) => AnixStatus::from(error),
            Err(status) => status,
        }
    })
}

/// Discards queued playback, capture, and pending audio bytes.
///
/// Statistics stay cumulative for the session's lifetime.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_clear(session: *mut AnixSession) -> AnixStatus {
    guard(|| unsafe {
        session::with_session(session, |session| {
            let mut state = session.state();
            state.kernel.host.audio_mut().clear();
        })
    }
    .map_or_else(|status| status, |()| AnixStatus::Ok))
}

/// Writes a snapshot of the session audio counters to `out_stats`.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `out_stats` must be a valid, writable pointer to an [`AnixAudioStats`].
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_stats(
    session: *mut AnixSession,
    out_stats: *mut AnixAudioStats,
) -> AnixStatus {
    guard(|| {
        if out_stats.is_null() {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                let state = session.state();
                AnixAudioStats::from(state.kernel.host.audio().stats())
            })
        };
        match result {
            Ok(stats) => {
                // SAFETY: out_stats is writable per the contract.
                unsafe { *out_stats = stats };
                AnixStatus::Ok
            }
            Err(status) => status,
        }
    })
}

/// Writes the fixed host audio format to the three out parameters.
///
/// # Safety
///
/// - `session` must be a live handle from [`anix_session_create`].
/// - `out_sample_rate`, `out_channels`, and `out_sample_format` must be valid,
///   writable pointers.
/// - No other thread may destroy `session` during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_session_audio_host_format(
    session: *mut AnixSession,
    out_sample_rate: *mut u32,
    out_channels: *mut u8,
    out_sample_format: *mut AnixAudioSampleFormat,
) -> AnixStatus {
    guard(|| {
        if out_sample_rate.is_null() || out_channels.is_null() || out_sample_format.is_null() {
            return AnixStatus::InvalidArgument;
        }
        let result = unsafe {
            session::with_session(session, |session| {
                let state = session.state();
                state.kernel.host.audio().host_format()
            })
        };
        match result {
            Ok(format) => {
                // SAFETY: all three out pointers are writable per the contract.
                unsafe {
                    *out_sample_rate = format.sample_rate;
                    *out_channels = format.channels;
                    *out_sample_format = format.sample_format.into();
                }
                AnixStatus::Ok
            }
            Err(status) => status,
        }
    })
}

/// Verifies a bootstrap manifest and gzip-compressed sealed tar archive, then
/// extracts and activates the version under `root`.
///
/// `manifest_json` and `archive_gz` are borrowed byte buffers and need not be
/// NUL-terminated; both lengths must be non-zero and at most `isize::MAX`.
/// `root` is a NUL-terminated path. On success the version named by the
/// manifest is active at `<root>/bootstrap/current` and at least
/// `reserve_bytes` remain free on the filesystem.
///
/// # Safety
///
/// - `root` must be a valid pointer to a NUL-terminated byte string that stays
///   readable for the duration of the call.
/// - `manifest_json` must point to `manifest_json_len` readable bytes and
///   `archive_gz` must point to `archive_gz_len` readable bytes; neither
///   pointer may be null and neither length may be zero.
/// - Both lengths must be at most `isize::MAX`.
#[no_mangle]
pub unsafe extern "C" fn anix_bootstrap_install(
    root: *const c_char,
    manifest_json: *const u8,
    manifest_json_len: usize,
    archive_gz: *const u8,
    archive_gz_len: usize,
    reserve_bytes: u64,
) -> AnixStatus {
    guard(|| {
        if root.is_null() || manifest_json.is_null() || archive_gz.is_null() {
            return AnixStatus::InvalidArgument;
        }
        if manifest_json_len == 0
            || archive_gz_len == 0
            || manifest_json_len > isize::MAX as usize
            || archive_gz_len > isize::MAX as usize
        {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: root is a NUL-terminated string per the contract.
        let root = bytes_to_path(unsafe { CStr::from_ptr(root) }.to_bytes());
        if root.as_os_str().is_empty() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: manifest_json points to manifest_json_len readable bytes per
        // the contract, and the length was checked against isize::MAX.
        let manifest_json = unsafe { std::slice::from_raw_parts(manifest_json, manifest_json_len) };
        // SAFETY: archive_gz points to archive_gz_len readable bytes per the
        // contract, and the length was checked against isize::MAX.
        let archive_gz = unsafe { std::slice::from_raw_parts(archive_gz, archive_gz_len) };
        match crate::bootstrap::install_archive(&root, manifest_json, archive_gz, reserve_bytes) {
            Ok(()) => AnixStatus::Ok,
            Err(status) => status,
        }
    })
}

/// Lists the immediate children of absolute guest directory `path` under
/// `root` as a JSON array.
///
/// `root` must already exist as a directory and is never created. `path` is an
/// absolute guest path; symlinks are confined to the guest root and inspected
/// without following the final component. Entries are sorted by `path` and
/// bounded in count and encoded size. Each JSON object has the keys `path`,
/// `name`, `is_directory`, `size`, `modified_seconds`, and `modified_nanos`.
///
/// `*out_len` is set to zero at entry. If the JSON does not fit in `capacity`,
/// or `out` is null, nothing is written: `*out_len` receives the required
/// length and [`AnixStatus::BufferTooSmall`] is returned. The caller retries
/// with a buffer of that size.
///
/// # Safety
///
/// - `root` and `path` must be valid pointers to NUL-terminated UTF-8 byte
///   strings readable for the duration of the call.
/// - `out_len` must be a valid, writable pointer to a `usize`.
/// - `out` may be null only when `capacity` is zero; otherwise it must point
///   to `capacity` writable bytes.
/// - No other thread may mutate `*out_len` or the `out` buffer during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_files_list(
    root: *const c_char,
    path: *const c_char,
    out: *mut u8,
    capacity: usize,
    out_len: *mut usize,
) -> AnixStatus {
    guard(|| {
        if out_len.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: out_len is writable per the contract.
        unsafe { *out_len = 0 };
        if out.is_null() && capacity != 0 {
            return AnixStatus::InvalidArgument;
        }
        if root.is_null() || path.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: root is non-null and NUL-terminated per the contract.
        let root = match unsafe { c_string_utf8(root) } {
            Ok(root) if !root.is_empty() => root,
            _ => return AnixStatus::InvalidArgument,
        };
        // SAFETY: path is non-null and NUL-terminated per the contract.
        let path = match unsafe { c_string_utf8(path) } {
            Ok(path) if !path.is_empty() && Path::new(path).is_absolute() => path,
            _ => return AnixStatus::InvalidArgument,
        };
        let bytes = match crate::files::list(Path::new(root), path) {
            Ok(bytes) => bytes,
            Err(status) => return status,
        };
        // SAFETY: out/out_len were validated and out is writable when non-null.
        unsafe { copy_json_output(out, capacity, out_len, &bytes) }
    })
}

/// Searches absolute guest directory `directory` under `root` recursively for
/// entries whose name contains `query`, ignoring case, and writes a JSON array.
///
/// `root` must already exist as a directory and is never created. The output
/// objects use the same keys and fields as [`anix_files_list`]. Search is
/// depth-first over sorted names, never follows symlinks, skips synthetic
/// `/proc` and `/dev` subtrees, and bounds depth, visited entries, result
/// count, and encoded size. An empty `query` returns an empty JSON array after
/// `directory` is validated.
///
/// `*out_len` and `BufferTooSmall` follow the same required-size protocol as
/// [`anix_files_list`].
///
/// # Safety
///
/// - `root`, `directory`, and `query` must be valid pointers to
///   NUL-terminated UTF-8 byte strings readable for the duration of the call.
/// - `out_len` must be a valid, writable pointer to a `usize`.
/// - `out` may be null only when `capacity` is zero; otherwise it must point
///   to `capacity` writable bytes.
/// - No other thread may mutate `*out_len` or the `out` buffer during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_files_search(
    root: *const c_char,
    directory: *const c_char,
    query: *const c_char,
    out: *mut u8,
    capacity: usize,
    out_len: *mut usize,
) -> AnixStatus {
    guard(|| {
        if out_len.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: out_len is writable per the contract.
        unsafe { *out_len = 0 };
        if out.is_null() && capacity != 0 {
            return AnixStatus::InvalidArgument;
        }
        if root.is_null() || directory.is_null() || query.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: root is non-null and NUL-terminated per the contract.
        let root = match unsafe { c_string_utf8(root) } {
            Ok(root) if !root.is_empty() => root,
            _ => return AnixStatus::InvalidArgument,
        };
        // SAFETY: directory is non-null and NUL-terminated per the contract.
        let directory = match unsafe { c_string_utf8(directory) } {
            Ok(directory) if !directory.is_empty() && Path::new(directory).is_absolute() => {
                directory
            }
            _ => return AnixStatus::InvalidArgument,
        };
        // SAFETY: query is non-null and NUL-terminated per the contract.
        let query = match unsafe { c_string_utf8(query) } {
            Ok(query) => query,
            _ => return AnixStatus::InvalidArgument,
        };
        let bytes = match crate::files::search(Path::new(root), directory, query) {
            Ok(bytes) => bytes,
            Err(status) => return status,
        };
        // SAFETY: out/out_len were validated and out is writable when non-null.
        unsafe { copy_json_output(out, capacity, out_len, &bytes) }
    })
}

/// Reads the raw bytes of absolute guest file `path` under `root`.
///
/// `root` must already exist as a directory and is never created. `path` is an
/// absolute guest path; symlinks are confined to the guest root. Synthetic
/// `/proc` and `/dev` paths report [`AnixStatus::NotFound`], directories report
/// [`AnixStatus::IsDirectory`], non-regular files report
/// [`AnixStatus::AccessDenied`], and files larger than 16 MiB report
/// [`AnixStatus::TooLarge`].
///
/// `*out_len` is set to zero at entry. If the bytes do not fit in `capacity`,
/// or `out` is null, nothing is written: `*out_len` receives the required
/// length and [`AnixStatus::BufferTooSmall`] is returned. The caller retries
/// with a buffer of that size. An empty file returns [`AnixStatus::Ok`] with
/// `*out_len` zero even when `out` is null and `capacity` is zero.
///
/// # Safety
///
/// - `root` and `path` must be valid pointers to NUL-terminated UTF-8 byte
///   strings readable for the duration of the call.
/// - `out_len` must be a valid, writable pointer to a `usize`.
/// - `out` may be null only when `capacity` is zero; otherwise it must point
///   to `capacity` writable bytes.
/// - No other thread may mutate `*out_len` or the `out` buffer during the call.
#[no_mangle]
pub unsafe extern "C" fn anix_files_read(
    root: *const c_char,
    path: *const c_char,
    out: *mut u8,
    capacity: usize,
    out_len: *mut usize,
) -> AnixStatus {
    guard(|| {
        if out_len.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: out_len is writable per the contract.
        unsafe { *out_len = 0 };
        if out.is_null() && capacity != 0 {
            return AnixStatus::InvalidArgument;
        }
        if root.is_null() || path.is_null() {
            return AnixStatus::InvalidArgument;
        }
        // SAFETY: root is non-null and NUL-terminated per the contract.
        let root = match unsafe { c_string_utf8(root) } {
            Ok(root) if !root.is_empty() => root,
            _ => return AnixStatus::InvalidArgument,
        };
        // SAFETY: path is non-null and NUL-terminated per the contract.
        let path = match unsafe { c_string_utf8(path) } {
            Ok(path) if !path.is_empty() && Path::new(path).is_absolute() => path,
            _ => return AnixStatus::InvalidArgument,
        };
        let bytes = match crate::files::read(Path::new(root), path) {
            Ok(bytes) => bytes,
            Err(status) => return status,
        };
        if bytes.is_empty() {
            return AnixStatus::Ok;
        }
        // SAFETY: out/out_len were validated and out is writable when non-null.
        unsafe { copy_json_output(out, capacity, out_len, &bytes) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::{
        audio_read, audio_write, echo_stdin, loop_forever, write_exit, TempDir,
    };
    use std::ffi::CString;
    use std::fs;

    /// A guest root containing `guest.elf`, plus a live session for it.
    fn session(image: &[u8]) -> (*mut AnixSession, TempDir) {
        let temp = TempDir::new("ffi");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("guest.elf"), image).unwrap();

        let root_c = CString::new(root.as_os_str().to_str().unwrap()).unwrap();
        let elf_c = CString::new("/guest.elf").unwrap();
        let mut handle = ptr::null_mut();
        let status = unsafe { anix_session_create(root_c.as_ptr(), elf_c.as_ptr(), &mut handle) };
        assert_eq!(status, AnixStatus::Ok);
        assert!(!handle.is_null());
        (handle, temp)
    }

    /// Runs until exit or until the budget is exhausted, returning the last
    /// outcome.
    fn run_to_end(session: *mut AnixSession, budget: u64) -> AnixRunOutcome {
        let mut outcome = AnixRunOutcome::Running;
        for _ in 0..64 {
            let status = unsafe { anix_session_run(session, budget, &mut outcome) };
            assert_eq!(status, AnixStatus::Ok);
            if outcome != AnixRunOutcome::Running {
                return outcome;
            }
        }
        panic!("guest did not finish");
    }

    fn read_output(session: *mut AnixSession) -> Vec<u8> {
        let mut collected = Vec::new();
        loop {
            let mut buffer = [0u8; 16];
            let mut read = 0;
            let status = unsafe {
                anix_session_read_output(session, buffer.as_mut_ptr(), buffer.len(), &mut read)
            };
            assert_eq!(status, AnixStatus::Ok);
            if read == 0 {
                return collected;
            }
            collected.extend_from_slice(&buffer[..read]);
        }
    }

    fn packed_bootstrap() -> (Vec<u8>, Vec<u8>) {
        use anix_host::bootstrap::pack::pack;
        use anix_host::bootstrap::SCHEMA_VERSION;
        use std::io::Write;

        let temp = TempDir::new("ffi-bootstrap-source");
        let source = temp.path().join("source");
        fs::create_dir_all(source.join("bin")).unwrap();
        fs::write(source.join("bin/tool"), b"test").unwrap();
        let packed = pack(&source, "1.0.0", SCHEMA_VERSION).unwrap();
        let manifest = packed.manifest.to_json().unwrap().into_bytes();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&packed.archive).unwrap();
        (manifest, encoder.finish().unwrap())
    }

    #[test]
    fn bootstrap_install_installs_and_validates_arguments() {
        let (manifest, archive) = packed_bootstrap();
        let temp = TempDir::new("ffi-bootstrap");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let root_c = CString::new(root.as_os_str().to_str().unwrap()).unwrap();

        let status = unsafe {
            anix_bootstrap_install(
                root_c.as_ptr(),
                manifest.as_ptr(),
                manifest.len(),
                archive.as_ptr(),
                archive.len(),
                0,
            )
        };
        assert_eq!(status, AnixStatus::Ok);
        assert_eq!(
            fs::read(root.join("bootstrap/current/bin/tool")).unwrap(),
            b"test"
        );

        let empty = CString::new("").unwrap();
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    ptr::null(),
                    manifest.as_ptr(),
                    manifest.len(),
                    archive.as_ptr(),
                    archive.len(),
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    empty.as_ptr(),
                    manifest.as_ptr(),
                    manifest.len(),
                    archive.as_ptr(),
                    archive.len(),
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    root_c.as_ptr(),
                    ptr::null(),
                    manifest.len(),
                    archive.as_ptr(),
                    archive.len(),
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    root_c.as_ptr(),
                    manifest.as_ptr(),
                    0,
                    archive.as_ptr(),
                    archive.len(),
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    root_c.as_ptr(),
                    manifest.as_ptr(),
                    manifest.len(),
                    ptr::null(),
                    archive.len(),
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    root_c.as_ptr(),
                    manifest.as_ptr(),
                    manifest.len(),
                    archive.as_ptr(),
                    0,
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    root_c.as_ptr(),
                    manifest.as_ptr(),
                    isize::MAX as usize + 1,
                    archive.as_ptr(),
                    archive.len(),
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_bootstrap_install(
                    root_c.as_ptr(),
                    manifest.as_ptr(),
                    manifest.len(),
                    archive.as_ptr(),
                    isize::MAX as usize + 1,
                    0,
                )
            },
            AnixStatus::InvalidArgument
        );

        let mut tampered = archive.clone();
        tampered[0] ^= 0xff;
        let status = unsafe {
            anix_bootstrap_install(
                root_c.as_ptr(),
                manifest.as_ptr(),
                manifest.len(),
                tampered.as_ptr(),
                tampered.len(),
                0,
            )
        };
        assert_eq!(status, AnixStatus::BootstrapArchive);
    }

    #[test]
    fn abi_version_matches_the_constant() {
        assert_eq!(crate::anix_ios_abi_version(), crate::abi::ABI_VERSION);
        assert!(crate::anix_ios_abi_version() >= 2);
    }

    #[test]
    fn null_handles_are_rejected() {
        let null = ptr::null_mut::<AnixSession>();
        let mut outcome = AnixRunOutcome::Running;
        assert_eq!(
            unsafe { anix_session_run(null, 1, &mut outcome) },
            AnixStatus::NullHandle
        );

        assert_eq!(
            unsafe { anix_session_write_input(null, b"x".as_ptr(), 1, ptr::null_mut()) },
            AnixStatus::NullHandle
        );

        let mut buffer = [0u8; 4];
        let mut read = 0;
        assert_eq!(
            unsafe { anix_session_read_output(null, buffer.as_mut_ptr(), 4, &mut read) },
            AnixStatus::NullHandle
        );

        let mut code = 0;
        assert_eq!(
            unsafe { anix_session_exit_status(null, &mut code) },
            AnixStatus::NullHandle
        );
        assert_eq!(
            unsafe { anix_session_request_exit(null, 0) },
            AnixStatus::NullHandle
        );
        assert_eq!(unsafe { anix_session_destroy(null) }, AnixStatus::NullHandle);
    }

    #[test]
    fn unknown_handles_are_rejected() {
        let bogus = 0x1 as *mut AnixSession;
        let mut outcome = AnixRunOutcome::Running;
        assert_eq!(
            unsafe { anix_session_run(bogus, 1, &mut outcome) },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe { anix_session_write_input(bogus, b"x".as_ptr(), 1, ptr::null_mut()) },
            AnixStatus::InvalidHandle
        );
        let mut buffer = [0u8; 1];
        let mut read = 0;
        assert_eq!(
            unsafe { anix_session_read_output(bogus, buffer.as_mut_ptr(), 1, &mut read) },
            AnixStatus::InvalidHandle
        );
        let mut code = 0;
        assert_eq!(
            unsafe { anix_session_exit_status(bogus, &mut code) },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe { anix_session_request_exit(bogus, 0) },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe { anix_session_destroy(bogus) },
            AnixStatus::InvalidHandle
        );

        // A real allocation that is not a session is rejected too.
        let unrelated = Box::into_raw(Box::new(0u64)) as *mut AnixSession;
        assert_eq!(
            unsafe { anix_session_request_exit(unrelated, 0) },
            AnixStatus::InvalidHandle
        );
        drop(unsafe { Box::from_raw(unrelated as *mut u64) });
    }

    #[test]
    fn create_rejects_bad_arguments() {
        let mut handle = 0x1 as *mut AnixSession;
        assert_eq!(
            unsafe { anix_session_create(ptr::null(), ptr::null(), &mut handle) },
            AnixStatus::InvalidArgument
        );
        assert!(handle.is_null());

        let root = CString::new("/tmp").unwrap();
        assert_eq!(
            unsafe { anix_session_create(root.as_ptr(), ptr::null(), &mut handle) },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe { anix_session_create(root.as_ptr(), root.as_ptr(), ptr::null_mut()) },
            AnixStatus::InvalidArgument
        );
    }

    #[test]
    fn create_reports_missing_and_bad_images() {
        let temp = TempDir::new("ffi-create");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let root_c = CString::new(root.as_os_str().to_str().unwrap()).unwrap();
        let missing = CString::new("/missing.elf").unwrap();
        let mut handle = ptr::null_mut();
        assert_eq!(
            unsafe { anix_session_create(root_c.as_ptr(), missing.as_ptr(), &mut handle) },
            AnixStatus::Io
        );
        assert!(handle.is_null());

        fs::write(root.join("bad.elf"), b"not an ELF image").unwrap();
        let bad = CString::new("/bad.elf").unwrap();
        assert_eq!(
            unsafe { anix_session_create(root_c.as_ptr(), bad.as_ptr(), &mut handle) },
            AnixStatus::Load
        );
        assert!(handle.is_null());
    }

    #[test]
    fn runs_a_guest_and_captures_output_and_status() {
        let (session, _temp) = session(&write_exit());
        assert_eq!(run_to_end(session, 1000), AnixRunOutcome::Exited);

        let mut code = -1;
        assert_eq!(
            unsafe { anix_session_exit_status(session, &mut code) },
            AnixStatus::Ok
        );
        assert_eq!(code, 3);
        assert_eq!(read_output(session), b"ok\n");
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn output_drains_in_order() {
        let (session, _temp) = session(&write_exit());
        assert_eq!(run_to_end(session, 1000), AnixRunOutcome::Exited);

        let mut first = 0u8;
        let mut read = 0;
        assert_eq!(
            unsafe { anix_session_read_output(session, &mut first, 1, &mut read) },
            AnixStatus::Ok
        );
        assert_eq!((read, first), (1, b'o'));

        let mut rest = [0u8; 8];
        assert_eq!(
            unsafe { anix_session_read_output(session, rest.as_mut_ptr(), rest.len(), &mut read) },
            AnixStatus::Ok
        );
        assert_eq!(&rest[..read], b"k\n");

        // Capacity zero with a null buffer is allowed and reads nothing.
        assert_eq!(
            unsafe { anix_session_read_output(session, ptr::null_mut(), 0, &mut read) },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn budget_exhaustion_then_request_exit() {
        let (session, _temp) = session(&loop_forever());
        let mut outcome = AnixRunOutcome::Running;
        assert_eq!(
            unsafe { anix_session_run(session, 10, &mut outcome) },
            AnixStatus::Ok
        );
        assert_eq!(outcome, AnixRunOutcome::BudgetExhausted);

        let mut code = 0;
        assert_eq!(
            unsafe { anix_session_exit_status(session, &mut code) },
            AnixStatus::NotExited
        );
        assert_eq!(
            unsafe { anix_session_request_exit(session, 7) },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe { anix_session_run(session, 10, &mut outcome) },
            AnixStatus::Ok
        );
        assert_eq!(outcome, AnixRunOutcome::Exited);
        assert_eq!(
            unsafe { anix_session_exit_status(session, &mut code) },
            AnixStatus::Ok
        );
        assert_eq!(code, 7);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn input_reaches_the_guest() {
        let (session, _temp) = session(&echo_stdin());
        let mut written = 0;
        assert_eq!(
            unsafe { anix_session_write_input(session, b"hello".as_ptr(), 5, &mut written) },
            AnixStatus::Ok
        );
        assert_eq!(written, 5);

        assert_eq!(run_to_end(session, 1000), AnixRunOutcome::Exited);
        let mut code = -1;
        assert_eq!(
            unsafe { anix_session_exit_status(session, &mut code) },
            AnixStatus::Ok
        );
        assert_eq!(code, 0);
        assert_eq!(read_output(session), b"hello");
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn invalid_arguments_are_rejected() {
        let (session, _temp) = session(&write_exit());
        let mut outcome = AnixRunOutcome::Running;
        assert_eq!(
            unsafe { anix_session_run(session, 1, ptr::null_mut()) },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe { anix_session_write_input(session, ptr::null(), 1, ptr::null_mut()) },
            AnixStatus::InvalidArgument
        );
        let mut buffer = [0u8; 1];
        assert_eq!(
            unsafe { anix_session_read_output(session, buffer.as_mut_ptr(), 1, ptr::null_mut()) },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe { anix_session_read_output(session, ptr::null_mut(), 1, &mut 0) },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe { anix_session_exit_status(session, ptr::null_mut()) },
            AnixStatus::InvalidArgument
        );
        // Zero-length input is accepted even with a null data pointer.
        assert_eq!(
            unsafe { anix_session_write_input(session, ptr::null(), 0, &mut 0) },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe { anix_session_run(session, 1, &mut outcome) },
            AnixStatus::Ok
        );
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn destroy_invalidates_the_handle() {
        let (session, _temp) = session(&write_exit());
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
        let mut outcome = AnixRunOutcome::Running;
        assert_eq!(
            unsafe { anix_session_run(session, 1, &mut outcome) },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe { anix_session_destroy(session) },
            AnixStatus::InvalidHandle
        );
    }

    fn audio_stats(session: *mut AnixSession) -> AnixAudioStats {
        let mut stats = AnixAudioStats::default();
        assert_eq!(
            unsafe { anix_session_audio_stats(session, &mut stats) },
            AnixStatus::Ok
        );
        stats
    }

    #[test]
    fn audio_host_format_is_fixed() {
        let (session, _temp) = session(&write_exit());
        let mut sample_rate = 0;
        let mut channels = 0;
        let mut sample_format = AnixAudioSampleFormat::U8;
        assert_eq!(
            unsafe {
                anix_session_audio_host_format(
                    session,
                    &mut sample_rate,
                    &mut channels,
                    &mut sample_format,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(sample_rate, 48_000);
        assert_eq!(channels, 2);
        assert_eq!(sample_format, AnixAudioSampleFormat::F32Le);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_playback_converts_s16_stereo_to_host_f32() {
        let (session, _temp) = session(&write_exit());
        let mut pcm = Vec::new();
        for sample in [0i16, 16384, -16384, -32768] {
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::Ok
        );

        let mut expected = Vec::new();
        for sample in [0.0f32, 0.5, -0.5, -1.0] {
            expected.extend_from_slice(&sample.to_le_bytes());
        }
        let mut collected = Vec::new();
        for capacity in [5usize, 7, 4] {
            let mut buffer = vec![0u8; capacity];
            let mut read = 0;
            assert_eq!(
                unsafe {
                    anix_session_audio_read_playback(
                        session,
                        buffer.as_mut_ptr(),
                        capacity,
                        &mut read,
                    )
                },
                AnixStatus::Ok
            );
            assert_eq!(read, capacity);
            collected.extend_from_slice(&buffer[..read]);
        }
        assert_eq!(collected, expected);
        let stats = audio_stats(session);
        assert_eq!(stats.pushed, 1);
        assert_eq!(stats.converted_frames, 2);
        assert_eq!(stats.underruns, 0);

        let mut buffer = [0u8; 8];
        let mut read = 99;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(session, buffer.as_mut_ptr(), 8, &mut read)
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        assert_eq!(audio_stats(session).underruns, 1);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_pauses_while_interrupted_and_stopped() {
        let (session, _temp) = session(&write_exit());
        let mut pcm = Vec::new();
        for sample in [0i16, 16384] {
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::Ok
        );

        for state in [
            AnixAudioSessionState::Interrupted as i32,
            AnixAudioSessionState::Stopped as i32,
        ] {
            assert_eq!(
                unsafe { anix_session_audio_set_state(session, state) },
                AnixStatus::Ok
            );
            let mut buffer = [0u8; 8];
            let mut read = 99;
            assert_eq!(
                unsafe {
                    anix_session_audio_read_playback(
                        session,
                        buffer.as_mut_ptr(),
                        buffer.len(),
                        &mut read,
                    )
                },
                AnixStatus::Ok
            );
            assert_eq!(read, 0);
            assert_eq!(audio_stats(session).underruns, 0);
        }

        assert_eq!(
            unsafe { anix_session_audio_set_state(session, AnixAudioSessionState::Active as i32) },
            AnixStatus::Ok
        );
        let mut buffer = [0u8; 8];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 8);
        let mut expected = Vec::new();
        for sample in [0.0f32, 0.5] {
            expected.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(&buffer[..read], expected.as_slice());
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_capture_is_gated_by_permission_and_input() {
        let (session, _temp) = session(&write_exit());
        let mut host = Vec::new();
        for sample in [0.5f32, -0.25] {
            host.extend_from_slice(&sample.to_le_bytes());
        }
        let capture = |session| unsafe {
            anix_session_audio_capture(
                session,
                48_000,
                2,
                AnixAudioSampleFormat::S16Le as i32,
                host.as_ptr(),
                host.len(),
            )
        };

        assert_eq!(capture(session), AnixStatus::AudioPermissionDenied);
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(session, AnixAudioMicPermission::Granted as i32)
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_set_route(session, AnixAudioOutputRoute::Speaker as i32, false)
            },
            AnixStatus::Ok
        );
        assert_eq!(capture(session), AnixStatus::AudioInputUnavailable);
        assert_eq!(
            unsafe { anix_session_audio_set_route(session, AnixAudioOutputRoute::Speaker as i32, true) },
            AnixStatus::Ok
        );
        assert_eq!(capture(session), AnixStatus::Ok);

        let expected: Vec<u8> = [16384i16, -8192]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let mut buffer = vec![0u8; expected.len()];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_capture(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, expected.len());
        assert_eq!(buffer, expected);
        let stats = audio_stats(session);
        assert_eq!(stats.pushed, 1);
        assert_eq!(stats.dropped, 2);
        assert_eq!(stats.converted_frames, 1);
        assert_eq!(stats.underruns, 0);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_rejects_invalid_formats_and_frame_lengths() {
        let (session, _temp) = session(&write_exit());
        let mut pcm = Vec::new();
        for sample in [0i16, 1] {
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    3,
                )
            },
            AnixStatus::AudioInvalidFormat
        );
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    0,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::AudioInvalidFormat
        );
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    0,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::AudioInvalidFormat
        );
        let one_byte = [7u8];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    1,
                    AnixAudioSampleFormat::U8 as i32,
                    one_byte.as_ptr(),
                    one_byte.len(),
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    ptr::null(),
                    0,
                )
            },
            AnixStatus::Ok
        );

        let mut host = Vec::new();
        for sample in [0.0f32, 0.0] {
            host.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(session, AnixAudioMicPermission::Granted as i32)
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    host.as_ptr(),
                    3,
                )
            },
            AnixStatus::AudioInvalidFormat
        );
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    0,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    host.as_ptr(),
                    host.len(),
                )
            },
            AnixStatus::AudioInvalidFormat
        );
        assert_eq!(audio_stats(session).pushed, 2);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_state_transitions_are_validated() {
        let (session, _temp) = session(&write_exit());
        assert_eq!(
            unsafe { anix_session_audio_set_state(session, AnixAudioSessionState::Active as i32) },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe { anix_session_audio_set_state(session, AnixAudioSessionState::Interrupted as i32) },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe { anix_session_audio_set_state(session, AnixAudioSessionState::Stopped as i32) },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe { anix_session_audio_set_state(session, AnixAudioSessionState::Interrupted as i32) },
            AnixStatus::AudioInvalidTransition
        );

        let pcm = [0u8; 4];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::Ok
        );
        let mut buffer = [0u8; 8];
        let mut read = 99;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(session, buffer.as_mut_ptr(), 8, &mut read)
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        assert_eq!(
            unsafe { anix_session_audio_set_state(session, AnixAudioSessionState::Active as i32) },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(session, buffer.as_mut_ptr(), 8, &mut read)
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 8);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_clear_discards_bridge_and_pending_bytes() {
        let (session, _temp) = session(&write_exit());
        let pcm = [0u8; 8];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(session, AnixAudioMicPermission::Granted as i32)
            },
            AnixStatus::Ok
        );
        let mut host = Vec::new();
        for sample in [0.25f32, 0.25] {
            host.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    host.as_ptr(),
                    host.len(),
                )
            },
            AnixStatus::Ok
        );

        let mut first = [0u8; 3];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(session, first.as_mut_ptr(), 3, &mut read)
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 3);
        assert_eq!(unsafe { anix_session_audio_clear(session) }, AnixStatus::Ok);

        let mut buffer = [0u8; 16];
        let mut read = 99;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        assert_eq!(
            unsafe {
                anix_session_audio_read_capture(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        let stats = audio_stats(session);
        assert_eq!(stats.pushed, 2);
        assert_eq!(stats.converted_frames, 3);
        assert_eq!(stats.underruns, 2);

        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 16);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_stats_track_full_queue_and_underruns() {
        let (session, _temp) = session(&write_exit());
        let capacity = crate::audio::QUEUE_CAPACITY;
        assert_eq!(capacity, 64);
        let pcm = [0u8; 4];
        for _ in 0..capacity {
            assert_eq!(
                unsafe {
                    anix_session_audio_push(
                        session,
                        48_000,
                        2,
                        AnixAudioSampleFormat::S16Le as i32,
                        pcm.as_ptr(),
                        pcm.len(),
                    )
                },
                AnixStatus::Ok
            );
        }
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::AudioFull
        );
        let mut buffer = vec![0u8; capacity * 8];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, buffer.len());
        let stats = audio_stats(session);
        assert_eq!(stats.pushed, capacity as u64);
        assert_eq!(stats.dropped, 1);
        assert_eq!(stats.converted_frames, capacity as u64);
        assert_eq!(stats.underruns, 0);

        let mut read = 99;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(session, buffer.as_mut_ptr(), 8, &mut read)
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        assert_eq!(audio_stats(session).underruns, 1);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_rejects_null_and_invalid_arguments() {
        let (session, _temp) = session(&write_exit());
        let null = ptr::null_mut::<AnixSession>();
        let pcm = [0u8; 4];
        let mut host = Vec::new();
        for sample in [0.0f32, 0.0] {
            host.extend_from_slice(&sample.to_le_bytes());
        }
        let mut buffer = [0u8; 8];
        let mut read = 123;

        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    null,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::NullHandle
        );
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    null,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    host.as_ptr(),
                    host.len(),
                )
            },
            AnixStatus::NullHandle
        );
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    null,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::NullHandle
        );
        assert_eq!(read, 0);
        read = 123;
        assert_eq!(
            unsafe {
                anix_session_audio_read_capture(
                    null,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::NullHandle
        );
        assert_eq!(read, 0);
        assert_eq!(
            unsafe {
                anix_session_audio_set_route(null, AnixAudioOutputRoute::Speaker as i32, true)
            },
            AnixStatus::NullHandle
        );
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(null, AnixAudioMicPermission::Granted as i32)
            },
            AnixStatus::NullHandle
        );
        assert_eq!(
            unsafe { anix_session_audio_set_state(null, AnixAudioSessionState::Active as i32) },
            AnixStatus::NullHandle
        );
        assert_eq!(
            unsafe { anix_session_audio_clear(null) },
            AnixStatus::NullHandle
        );
        let mut stats_out = AnixAudioStats::default();
        assert_eq!(
            unsafe { anix_session_audio_stats(null, &mut stats_out) },
            AnixStatus::NullHandle
        );
        let mut sample_rate = 0;
        let mut channels = 0;
        let mut sample_format = AnixAudioSampleFormat::U8;
        assert_eq!(
            unsafe {
                anix_session_audio_host_format(
                    null,
                    &mut sample_rate,
                    &mut channels,
                    &mut sample_format,
                )
            },
            AnixStatus::NullHandle
        );

        let bogus = 0x1 as *mut AnixSession;
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    bogus,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    pcm.as_ptr(),
                    pcm.len(),
                )
            },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    bogus,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    host.as_ptr(),
                    host.len(),
                )
            },
            AnixStatus::InvalidHandle
        );
        read = 123;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    bogus,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::InvalidHandle
        );
        assert_eq!(read, 0);
        assert_eq!(
            unsafe {
                anix_session_audio_set_route(bogus, AnixAudioOutputRoute::Speaker as i32, true)
            },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(bogus, AnixAudioMicPermission::Granted as i32)
            },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe { anix_session_audio_set_state(bogus, AnixAudioSessionState::Active as i32) },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe { anix_session_audio_clear(bogus) },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe { anix_session_audio_stats(bogus, &mut stats_out) },
            AnixStatus::InvalidHandle
        );
        assert_eq!(
            unsafe {
                anix_session_audio_host_format(
                    bogus,
                    &mut sample_rate,
                    &mut channels,
                    &mut sample_format,
                )
            },
            AnixStatus::InvalidHandle
        );

        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    ptr::null(),
                    pcm.len(),
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    ptr::null(),
                    host.len(),
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_session_audio_read_capture(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        read = 123;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    ptr::null_mut(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(read, 0);
        read = 123;
        assert_eq!(
            unsafe {
                anix_session_audio_read_capture(
                    session,
                    ptr::null_mut(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(read, 0);
        read = 123;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(session, ptr::null_mut(), 0, &mut read)
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        read = 123;
        assert_eq!(
            unsafe { anix_session_audio_read_capture(session, ptr::null_mut(), 0, &mut read) },
            AnixStatus::Ok
        );
        assert_eq!(read, 0);
        assert_eq!(
            unsafe { anix_session_audio_stats(session, ptr::null_mut()) },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_session_audio_host_format(
                    session,
                    ptr::null_mut(),
                    &mut channels,
                    &mut sample_format,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_session_audio_host_format(
                    session,
                    &mut sample_rate,
                    ptr::null_mut(),
                    &mut sample_format,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_session_audio_host_format(
                    session,
                    &mut sample_rate,
                    &mut channels,
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    ptr::null(),
                    0,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(session, AnixAudioMicPermission::Granted as i32)
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    ptr::null(),
                    0,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(audio_stats(session).pushed, 2);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_rejects_out_of_range_enum_discriminants() {
        let (session, _temp) = session(&write_exit());
        let pcm = [0u8; 4];
        let mut host = Vec::new();
        for sample in [0.0f32, 0.0] {
            host.extend_from_slice(&sample.to_le_bytes());
        }
        for bad in [99i32, -1] {
            assert_eq!(
                unsafe {
                    anix_session_audio_push(
                        session,
                        48_000,
                        2,
                        bad,
                        pcm.as_ptr(),
                        pcm.len(),
                    )
                },
                AnixStatus::InvalidArgument
            );
            assert_eq!(
                unsafe {
                    anix_session_audio_capture(
                        session,
                        48_000,
                        2,
                        bad,
                        host.as_ptr(),
                        host.len(),
                    )
                },
                AnixStatus::InvalidArgument
            );
            assert_eq!(
                unsafe { anix_session_audio_set_route(session, bad, true) },
                AnixStatus::InvalidArgument
            );
            assert_eq!(
                unsafe { anix_session_audio_set_mic_permission(session, bad) },
                AnixStatus::InvalidArgument
            );
            assert_eq!(
                unsafe { anix_session_audio_set_state(session, bad) },
                AnixStatus::InvalidArgument
            );
        }
        let stats = audio_stats(session);
        assert_eq!((stats.pushed, stats.dropped), (0, 0));
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_enforces_buffer_and_pending_bounds() {
        let (session, _temp) = session(&write_exit());
        let max_buffer = crate::audio::MAX_AUDIO_BUFFER_BYTES;
        let max_pending = crate::audio::MAX_PENDING_AUDIO_BYTES;
        assert_eq!(max_buffer, 1 << 20);
        assert_eq!(max_pending, 4 << 20);

        let oversized = vec![0u8; max_buffer + 8];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    oversized.as_ptr(),
                    oversized.len(),
                )
            },
            AnixStatus::AudioInvalidFormat
        );

        let just_fit = vec![0u8; max_buffer];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    just_fit.as_ptr(),
                    just_fit.len(),
                )
            },
            AnixStatus::Ok
        );
        let mut byte = [0u8; 1];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    byte.as_mut_ptr(),
                    byte.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 1);

        for _ in 0..3 {
            assert_eq!(
                unsafe {
                    anix_session_audio_push(
                        session,
                        48_000,
                        2,
                        AnixAudioSampleFormat::F32Le as i32,
                        just_fit.as_ptr(),
                        just_fit.len(),
                    )
                },
                AnixStatus::Ok
            );
        }
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    just_fit.as_ptr(),
                    just_fit.len(),
                )
            },
            AnixStatus::AudioFull
        );

        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(
                    session,
                    AnixAudioMicPermission::Granted as i32,
                )
            },
            AnixStatus::Ok
        );
        let tiny_host = [0u8; 8];
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    tiny_host.as_ptr(),
                    tiny_host.len(),
                )
            },
            AnixStatus::AudioFull
        );

        assert_eq!(unsafe { anix_session_audio_clear(session) }, AnixStatus::Ok);
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    just_fit.as_ptr(),
                    just_fit.len(),
                )
            },
            AnixStatus::Ok
        );
        let stats = audio_stats(session);
        assert_eq!(stats.pushed, 5);
        assert_eq!(stats.dropped, 3);
        assert_eq!(stats.underruns, 0);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_bounds_converted_expansion() {
        let (session, _temp) = session(&write_exit());
        let max_buffer = crate::audio::MAX_AUDIO_BUFFER_BYTES;
        let max_pending = crate::audio::MAX_PENDING_AUDIO_BYTES;

        // Mono U8 expands eightfold to host stereo f32.
        let oversized_expansion = vec![0u8; max_buffer];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    1,
                    AnixAudioSampleFormat::U8 as i32,
                    oversized_expansion.as_ptr(),
                    oversized_expansion.len(),
                )
            },
            AnixStatus::AudioFull
        );

        let exact_len = max_pending / 8;
        let exact = vec![0u8; exact_len];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    1,
                    AnixAudioSampleFormat::U8 as i32,
                    exact.as_ptr(),
                    exact.len(),
                )
            },
            AnixStatus::Ok
        );
        let one = [0u8; 1];
        assert_eq!(
            unsafe {
                anix_session_audio_push(
                    session,
                    48_000,
                    1,
                    AnixAudioSampleFormat::U8 as i32,
                    one.as_ptr(),
                    one.len(),
                )
            },
            AnixStatus::AudioFull
        );

        let mut buffer = vec![0u8; max_pending];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, max_pending);
        let stats = audio_stats(session);
        assert_eq!(stats.converted_frames, exact_len as u64);
        assert_eq!(stats.pushed, 1);
        assert_eq!(stats.dropped, 2);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn audio_capture_enforces_buffer_bounds_and_gating() {
        let (session, _temp) = session(&write_exit());
        let max_buffer = crate::audio::MAX_AUDIO_BUFFER_BYTES;
        let oversized = vec![0u8; max_buffer + 8];

        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    oversized.as_ptr(),
                    oversized.len(),
                )
            },
            AnixStatus::AudioPermissionDenied
        );
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(
                    session,
                    AnixAudioMicPermission::Granted as i32,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    oversized.as_ptr(),
                    oversized.len(),
                )
            },
            AnixStatus::AudioInvalidFormat
        );

        let at_limit = vec![0u8; max_buffer];
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    at_limit.as_ptr(),
                    at_limit.len(),
                )
            },
            AnixStatus::Ok
        );
        let mut buffer = [0u8; 8];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_capture(
                    session,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, 8);
        assert_eq!(unsafe { anix_session_audio_clear(session) }, AnixStatus::Ok);

        // A high-rate guest format expands the 1 MiB host buffer beyond the
        // 4 MiB pending bound before its bytes are copied.
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    384_000,
                    2,
                    AnixAudioSampleFormat::F32Le as i32,
                    at_limit.as_ptr(),
                    at_limit.len(),
                )
            },
            AnixStatus::AudioFull
        );
        let stats = audio_stats(session);
        assert_eq!(stats.pushed, 1);
        assert_eq!(stats.dropped, 3);
        assert_eq!(stats.underruns, 0);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn guest_audio_device_write_reaches_playback_queue() {
        let (session, _temp) = session(&audio_write());
        assert_eq!(run_to_end(session, 1000), AnixRunOutcome::Exited);

        let mut playback = [0u8; 16];
        let mut read = 0;
        assert_eq!(
            unsafe {
                anix_session_audio_read_playback(
                    session,
                    playback.as_mut_ptr(),
                    playback.len(),
                    &mut read,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(read, playback.len());
        let expected: Vec<u8> = [0.0f32, 0.5, -0.5, -1.0]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(&playback[..], &expected[..]);

        let stats = audio_stats(session);
        assert_eq!(stats.pushed, 1);
        assert_eq!(stats.dropped, 0);
        assert_eq!(stats.converted_frames, 2);
        assert_eq!(stats.underruns, 0);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn guest_audio_device_read_receives_capture_queue() {
        let (session, _temp) = session(&audio_read());
        assert_eq!(
            unsafe {
                anix_session_audio_set_state(session, AnixAudioSessionState::Active as i32)
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe {
                anix_session_audio_set_mic_permission(
                    session,
                    AnixAudioMicPermission::Granted as i32,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(
            unsafe { anix_session_audio_set_route(session, AnixAudioOutputRoute::Speaker as i32, true) },
            AnixStatus::Ok
        );

        let host: Vec<u8> = [0.5f32, -0.25, 0.0, 0.25]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(
            unsafe {
                anix_session_audio_capture(
                    session,
                    48_000,
                    2,
                    AnixAudioSampleFormat::S16Le as i32,
                    host.as_ptr(),
                    host.len(),
                )
            },
            AnixStatus::Ok
        );

        assert_eq!(run_to_end(session, 1000), AnixRunOutcome::Exited);
        let expected: Vec<u8> = [16384i16, -8192, 0, 8192]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(read_output(session), expected);

        let stats = audio_stats(session);
        assert_eq!(stats.pushed, 1);
        assert_eq!(stats.dropped, 0);
        assert_eq!(stats.converted_frames, 2);
        assert_eq!(stats.underruns, 0);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    #[test]
    fn guest_audio_device_write_waits_when_playback_queue_is_full() {
        let (session, _temp) = session(&audio_write());
        let pcm = [0u8; 4];
        for _ in 0..crate::audio::QUEUE_CAPACITY {
            assert_eq!(
                unsafe {
                    anix_session_audio_push(
                        session,
                        48_000,
                        2,
                        AnixAudioSampleFormat::S16Le as i32,
                        pcm.as_ptr(),
                        pcm.len(),
                    )
                },
                AnixStatus::Ok
            );
        }

        // The guest's non-blocking write is rejected with EAGAIN and the guest
        // continues to exit.
        assert_eq!(run_to_end(session, 1000), AnixRunOutcome::Exited);
        let stats = audio_stats(session);
        assert_eq!(stats.pushed, crate::audio::QUEUE_CAPACITY as u64);
        assert_eq!(stats.dropped, 1);
        assert_eq!(stats.converted_frames, 0);
        assert_eq!(stats.underruns, 0);
        assert_eq!(unsafe { anix_session_destroy(session) }, AnixStatus::Ok);
    }

    fn files_root(tag: &str) -> (TempDir, CString) {
        let temp = TempDir::new(tag);
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let root_c = CString::new(root.to_str().unwrap()).unwrap();
        (temp, root_c)
    }

    #[test]
    fn files_list_ffi_uses_required_size_protocol() {
        let (temp, root_c) = files_root("ffi-files-list");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("hello.txt"), b"hello").unwrap();
        let path = CString::new("/").unwrap();

        let mut required = 0usize;
        let status = unsafe {
            crate::anix_files_list(
                root_c.as_ptr(),
                path.as_ptr(),
                ptr::null_mut(),
                0,
                &mut required,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert!(required > 2);

        let mut buffer = vec![0u8; required];
        let mut written = 0usize;
        let status = unsafe {
            crate::anix_files_list(
                root_c.as_ptr(),
                path.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut written,
            )
        };
        assert_eq!(status, AnixStatus::Ok);
        assert_eq!(written, required);
        let parsed: serde_json::Value = serde_json::from_slice(&buffer[..written]).unwrap();
        let entries = parsed.as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["path"], "/hello.txt");
        assert_eq!(entries[1]["path"], "/sub");

        // A too-small non-null buffer reports the required size and writes nothing.
        let mut short = vec![0xAAu8; required - 1];
        let mut short_len = 0usize;
        let status = unsafe {
            crate::anix_files_list(
                root_c.as_ptr(),
                path.as_ptr(),
                short.as_mut_ptr(),
                short.len(),
                &mut short_len,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert_eq!(short_len, required);
        assert!(short.iter().all(|&byte| byte == 0xAA));

        // Zero capacity with a non-null buffer also reports the required size.
        let mut empty: [u8; 0] = [];
        let mut empty_len = 0usize;
        let status = unsafe {
            crate::anix_files_list(
                root_c.as_ptr(),
                path.as_ptr(),
                empty.as_mut_ptr(),
                0,
                &mut empty_len,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert_eq!(empty_len, required);
    }

    #[test]
    fn files_list_ffi_rejects_bad_arguments_and_paths() {
        let (temp, root_c) = files_root("ffi-files-list-args");
        let root = temp.path().join("root");
        fs::write(root.join("file.txt"), b"x").unwrap();
        let path = CString::new("/").unwrap();
        let relative = CString::new("sub").unwrap();
        let empty = CString::new("").unwrap();
        let invalid_utf8 = CString::new(vec![0xff]).unwrap();
        let missing_path = CString::new("/missing").unwrap();
        let file_path = CString::new("/file.txt").unwrap();
        let escape = CString::new("/../escape").unwrap();

        let mut out_len = 99usize;
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    path.as_ptr(),
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        // out_len resets to zero at entry for every subsequent error.
        assert_eq!(
            unsafe {
                crate::anix_files_list(ptr::null(), path.as_ptr(), ptr::null_mut(), 0, &mut out_len)
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(out_len, 0);
        out_len = 99;
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(out_len, 0);
        // Null out with non-zero capacity is invalid.
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    path.as_ptr(),
                    ptr::null_mut(),
                    8,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        let mut buffer = [0u8; 8];
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    path.as_ptr(),
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        for bad_path in [&empty, &relative, &invalid_utf8] {
            assert_eq!(
                unsafe {
                    crate::anix_files_list(
                        root_c.as_ptr(),
                        bad_path.as_ptr(),
                        ptr::null_mut(),
                        0,
                        &mut out_len,
                    )
                },
                AnixStatus::InvalidArgument
            );
        }
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    empty.as_ptr(),
                    path.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    invalid_utf8.as_ptr(),
                    path.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );

        // A missing host root reports NotFound and is never created.
        let missing_root = temp.path().join("missing-root");
        let missing_root_c = CString::new(missing_root.to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    missing_root_c.as_ptr(),
                    path.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotFound
        );
        assert!(!missing_root.exists());
        assert_eq!(out_len, 0);

        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    missing_path.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotFound
        );
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    file_path.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotDirectory
        );
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    escape.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::AccessDenied
        );
    }

    #[test]
    fn files_search_ffi_uses_required_size_protocol() {
        let (temp, root_c) = files_root("ffi-files-search");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("Alpha")).unwrap();
        fs::write(root.join("Alpha/Beta.txt"), b"hello").unwrap();
        let directory = CString::new("/").unwrap();
        let query = CString::new("bEtA").unwrap();

        let mut required = 0usize;
        let status = unsafe {
            crate::anix_files_search(
                root_c.as_ptr(),
                directory.as_ptr(),
                query.as_ptr(),
                ptr::null_mut(),
                0,
                &mut required,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert!(required > 2);

        let mut buffer = vec![0u8; required];
        let mut written = 0usize;
        let status = unsafe {
            crate::anix_files_search(
                root_c.as_ptr(),
                directory.as_ptr(),
                query.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut written,
            )
        };
        assert_eq!(status, AnixStatus::Ok);
        assert_eq!(written, required);
        let parsed: serde_json::Value = serde_json::from_slice(&buffer[..written]).unwrap();
        let found = parsed.as_array().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["path"], "/Alpha/Beta.txt");

        let mut short = vec![0xAAu8; required - 1];
        let mut short_len = 0usize;
        let status = unsafe {
            crate::anix_files_search(
                root_c.as_ptr(),
                directory.as_ptr(),
                query.as_ptr(),
                short.as_mut_ptr(),
                short.len(),
                &mut short_len,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert_eq!(short_len, required);
        assert!(short.iter().all(|&byte| byte == 0xAA));
    }

    #[test]
    fn files_search_ffi_rejects_bad_arguments_and_paths() {
        let (temp, root_c) = files_root("ffi-files-search-args");
        let root = temp.path().join("root");
        fs::write(root.join("file.txt"), b"x").unwrap();
        let directory = CString::new("/").unwrap();
        let query = CString::new("fi").unwrap();
        let empty = CString::new("").unwrap();
        let empty_query = CString::new("").unwrap();
        let relative = CString::new("sub").unwrap();
        let invalid_utf8 = CString::new(vec![0xff]).unwrap();
        let missing = CString::new("/missing").unwrap();
        let file = CString::new("/file.txt").unwrap();
        let escape = CString::new("/../escape").unwrap();

        let mut out_len = 99usize;
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    directory.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        for pointer_case in 0..3 {
            out_len = 99;
            let status = unsafe {
                match pointer_case {
                    0 => crate::anix_files_search(
                        ptr::null(),
                        directory.as_ptr(),
                        query.as_ptr(),
                        ptr::null_mut(),
                        0,
                        &mut out_len,
                    ),
                    1 => crate::anix_files_search(
                        root_c.as_ptr(),
                        ptr::null(),
                        query.as_ptr(),
                        ptr::null_mut(),
                        0,
                        &mut out_len,
                    ),
                    _ => crate::anix_files_search(
                        root_c.as_ptr(),
                        directory.as_ptr(),
                        ptr::null(),
                        ptr::null_mut(),
                        0,
                        &mut out_len,
                    ),
                }
            };
            assert_eq!(status, AnixStatus::InvalidArgument);
            assert_eq!(out_len, 0);
        }
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    directory.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    4,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        let mut buffer = [0u8; 8];
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    directory.as_ptr(),
                    query.as_ptr(),
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        for bad_directory in [&empty, &relative, &invalid_utf8] {
            assert_eq!(
                unsafe {
                    crate::anix_files_search(
                        root_c.as_ptr(),
                        bad_directory.as_ptr(),
                        query.as_ptr(),
                        ptr::null_mut(),
                        0,
                        &mut out_len,
                    )
                },
                AnixStatus::InvalidArgument
            );
        }
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    directory.as_ptr(),
                    invalid_utf8.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    empty.as_ptr(),
                    directory.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );

        // Empty query is valid and produces an empty JSON array.
        let mut empty_required = 0usize;
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    directory.as_ptr(),
                    empty_query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut empty_required,
                )
            },
            AnixStatus::BufferTooSmall
        );
        assert_eq!(empty_required, 2);
        let mut empty_buffer = [0u8; 2];
        let mut empty_written = 0usize;
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    directory.as_ptr(),
                    empty_query.as_ptr(),
                    empty_buffer.as_mut_ptr(),
                    empty_buffer.len(),
                    &mut empty_written,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(&empty_buffer[..empty_written], b"[]");

        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    missing.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotFound
        );
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    file.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotDirectory
        );
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    escape.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::AccessDenied
        );

        let missing_root = temp.path().join("missing-root");
        let missing_root_c = CString::new(missing_root.to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    missing_root_c.as_ptr(),
                    directory.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotFound
        );
        assert!(!missing_root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn files_ffi_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let (temp, root_c) = files_root("ffi-files-symlink");
        let root = temp.path().join("root");
        symlink("../outside", root.join("escape")).unwrap();
        let escape = CString::new("/escape").unwrap();
        let root_path = CString::new("/").unwrap();
        let query = CString::new("secret").unwrap();
        let mut out_len = 0usize;

        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    escape.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::AccessDenied
        );
        assert_eq!(
            unsafe {
                crate::anix_files_search(
                    root_c.as_ptr(),
                    escape.as_ptr(),
                    query.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::AccessDenied
        );

        // Listing the parent still succeeds and reports the link as a non-directory.
        let mut required = 0usize;
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    root_path.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut required,
                )
            },
            AnixStatus::BufferTooSmall
        );
        let mut buffer = vec![0u8; required];
        let mut written = 0usize;
        assert_eq!(
            unsafe {
                crate::anix_files_list(
                    root_c.as_ptr(),
                    root_path.as_ptr(),
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut written,
                )
            },
            AnixStatus::Ok
        );
        let parsed: serde_json::Value = serde_json::from_slice(&buffer[..written]).unwrap();
        let entries = parsed.as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["path"], "/escape");
        assert_eq!(entries[0]["is_directory"], false);
    }

    #[test]
    fn files_read_ffi_uses_required_size_protocol() {
        let (temp, root_c) = files_root("ffi-files-read");
        let root = temp.path().join("root");
        let content = b"\x00hello\xff\n";
        fs::write(root.join("data.bin"), content).unwrap();
        fs::write(root.join("empty.txt"), b"").unwrap();
        let path = CString::new("/data.bin").unwrap();
        let empty_path = CString::new("/empty.txt").unwrap();

        // A full buffer reads the raw bytes in one call.
        let mut direct = vec![0u8; content.len()];
        let mut direct_written = 0usize;
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                path.as_ptr(),
                direct.as_mut_ptr(),
                direct.len(),
                &mut direct_written,
            )
        };
        assert_eq!(status, AnixStatus::Ok);
        assert_eq!(&direct[..direct_written], content);

        // The two-call protocol first queries the required size.
        let mut required = 0usize;
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                path.as_ptr(),
                ptr::null_mut(),
                0,
                &mut required,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert_eq!(required, content.len());

        let mut buffer = vec![0xAAu8; required];
        let mut written = 0usize;
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                path.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut written,
            )
        };
        assert_eq!(status, AnixStatus::Ok);
        assert_eq!(written, content.len());
        assert_eq!(buffer.as_slice(), content);

        // A too-small non-null buffer reports the required size and writes
        // nothing.
        let mut short = vec![0xAAu8; required - 1];
        let mut short_len = 0usize;
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                path.as_ptr(),
                short.as_mut_ptr(),
                short.len(),
                &mut short_len,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert_eq!(short_len, required);
        assert!(short.iter().all(|&byte| byte == 0xAA));

        // Zero capacity with a non-null buffer also reports the required size.
        let mut empty_out: [u8; 0] = [];
        let mut zero_len = 0usize;
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                path.as_ptr(),
                empty_out.as_mut_ptr(),
                0,
                &mut zero_len,
            )
        };
        assert_eq!(status, AnixStatus::BufferTooSmall);
        assert_eq!(zero_len, required);

        // An empty file succeeds with a null output and zero capacity.
        let mut empty_file_len = 99usize;
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                empty_path.as_ptr(),
                ptr::null_mut(),
                0,
                &mut empty_file_len,
            )
        };
        assert_eq!(status, AnixStatus::Ok);
        assert_eq!(empty_file_len, 0);

        // An empty file also succeeds with a non-null buffer.
        let mut output = [0xAAu8; 4];
        let mut empty_file_written = 99usize;
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                empty_path.as_ptr(),
                output.as_mut_ptr(),
                output.len(),
                &mut empty_file_written,
            )
        };
        assert_eq!(status, AnixStatus::Ok);
        assert_eq!(empty_file_written, 0);
        assert_eq!(output, [0xAAu8; 4]);
    }

    #[test]
    fn files_read_ffi_rejects_bad_arguments_and_paths() {
        let (temp, root_c) = files_root("ffi-files-read-args");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("file.txt"), b"x").unwrap();
        let file = CString::new("/file.txt").unwrap();
        let directory = CString::new("/sub").unwrap();
        let empty = CString::new("").unwrap();
        let relative = CString::new("file.txt").unwrap();
        let invalid_utf8 = CString::new(vec![0xff]).unwrap();
        let missing = CString::new("/missing").unwrap();
        let escape = CString::new("/../escape").unwrap();
        let proc_path = CString::new("/proc").unwrap();
        let proc_file = CString::new("/proc/cpuinfo").unwrap();
        let dev_path = CString::new("/dev").unwrap();
        let dev_null = CString::new("/dev/null").unwrap();

        let mut out_len = 99usize;
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    file.as_ptr(),
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        // out_len resets to zero at entry for every subsequent error.
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    ptr::null(),
                    file.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(out_len, 0);
        out_len = 99;
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(out_len, 0);
        // Null out with non-zero capacity is invalid.
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    file.as_ptr(),
                    ptr::null_mut(),
                    8,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        let mut buffer = [0u8; 8];
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    file.as_ptr(),
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    ptr::null_mut(),
                )
            },
            AnixStatus::InvalidArgument
        );
        for bad_path in [&empty, &relative, &invalid_utf8] {
            assert_eq!(
                unsafe {
                    crate::anix_files_read(
                        root_c.as_ptr(),
                        bad_path.as_ptr(),
                        ptr::null_mut(),
                        0,
                        &mut out_len,
                    )
                },
                AnixStatus::InvalidArgument
            );
        }
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    empty.as_ptr(),
                    file.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    invalid_utf8.as_ptr(),
                    file.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::InvalidArgument
        );

        // A missing host root reports NotFound and is never created.
        let missing_root = temp.path().join("missing-root");
        let missing_root_c = CString::new(missing_root.to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    missing_root_c.as_ptr(),
                    file.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotFound
        );
        assert!(!missing_root.exists());
        assert_eq!(out_len, 0);

        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    missing.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotFound
        );
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                directory.as_ptr(),
                ptr::null_mut(),
                0,
                &mut out_len,
            )
        };
        assert_eq!(status, AnixStatus::IsDirectory);
        assert_eq!(status as i32, 23);
        for synthetic in [&proc_path, &proc_file, &dev_path, &dev_null] {
            assert_eq!(
                unsafe {
                    crate::anix_files_read(
                        root_c.as_ptr(),
                        synthetic.as_ptr(),
                        ptr::null_mut(),
                        0,
                        &mut out_len,
                    )
                },
                AnixStatus::NotFound
            );
        }
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    escape.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::AccessDenied
        );

        fs::File::create(root.join("large.bin"))
            .unwrap()
            .set_len(crate::files::MAX_FILE_BYTES as u64 + 1)
            .unwrap();
        let large = CString::new("/large.bin").unwrap();
        let status = unsafe {
            crate::anix_files_read(
                root_c.as_ptr(),
                large.as_ptr(),
                ptr::null_mut(),
                0,
                &mut out_len,
            )
        };
        assert_eq!(status, AnixStatus::TooLarge);
        assert_eq!(status as i32, 24);
        assert_eq!(out_len, 0);
    }

    #[cfg(unix)]
    #[test]
    fn files_read_ffi_confines_symlinks() {
        use std::os::unix::fs::symlink;

        let (temp, root_c) = files_root("ffi-files-read-symlink");
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        symlink("../outside/secret.txt", root.join("escape")).unwrap();
        symlink(outside.join("secret.txt"), root.join("abs-escape")).unwrap();
        fs::write(root.join("target.txt"), b"inside").unwrap();
        symlink("target.txt", root.join("link")).unwrap();

        let escape = CString::new("/escape").unwrap();
        let abs_escape = CString::new("/abs-escape").unwrap();
        let link = CString::new("/link").unwrap();
        let mut out_len = 0usize;
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    escape.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::AccessDenied
        );
        assert_eq!(out_len, 0);
        // Absolute symlink targets resolve inside the guest root, where the
        // host outside path does not exist.
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    abs_escape.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut out_len,
                )
            },
            AnixStatus::NotFound
        );

        let mut required = 0usize;
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    link.as_ptr(),
                    ptr::null_mut(),
                    0,
                    &mut required,
                )
            },
            AnixStatus::BufferTooSmall
        );
        let mut buffer = vec![0u8; required];
        let mut written = 0usize;
        assert_eq!(
            unsafe {
                crate::anix_files_read(
                    root_c.as_ptr(),
                    link.as_ptr(),
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut written,
                )
            },
            AnixStatus::Ok
        );
        assert_eq!(&buffer[..written], b"inside");
    }
}
