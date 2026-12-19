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
use std::path::PathBuf;
use std::ptr;

use crate::abi::{AnixRunOutcome, AnixStatus};
use crate::session::{self, AnixSession};

/// Wraps a status-returning body so a panic becomes [`AnixStatus::Panic`].
fn guard(body: impl FnOnce() -> AnixStatus) -> AnixStatus {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(status) => status,
        Err(_) => AnixStatus::Panic,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::{echo_stdin, loop_forever, write_exit, TempDir};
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
}
