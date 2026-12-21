//! The opaque session handle and the registry of live handles.
//!
//! [`AnixSession`] owns one guest [`Process`] and the [`Kernel`] it runs
//! against. Interior mutability comes from a [`Mutex`], so the C caller may
//! use one handle from several threads as long as it never destroys the handle
//! while another thread is inside a call.
//!
//! Raw pointers cannot be validated by dereferencing them, so every handle is
//! first looked up in [`LIVE_SESSIONS`]: a pointer that was never returned by
//! [`create`], or one that [`destroy`] already removed, is rejected without
//! being read. Callers must still not use a handle after destroying it; the
//! registry only turns the common stale-pointer mistake into an error.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anix_emu::loader::{self, DEFAULT_STACK_SIZE, DEFAULT_STACK_TOP};
use anix_emu::memory::AddressSpace;
use anix_emu::process::Process;
use anix_emu::syscall::Kernel;
use anix_emu::vfs::Vfs;

use crate::abi::AnixStatus;
use crate::audio::SessionAudio;
use crate::host::CaptureHost;

/// Load bias applied to position-independent guest images.
///
/// A bias keeps the image away from address zero, so a guest null pointer is
/// never a valid mapping.
const DEFAULT_LOAD_BIAS: u64 = 0x0040_0000;
/// Process id the guest sees from `getpid`.
const GUEST_PID: u32 = 1;

/// An opaque guest session.
///
/// The type is deliberately opaque to C: it has no public fields and is only
/// ever handled behind a pointer. Create it with
/// [`crate::anix_session_create`] and release it with
/// [`crate::anix_session_destroy`].
pub struct AnixSession {
    state: Mutex<SessionState>,
}

/// The runtime state guarded by a session's mutex.
pub(crate) struct SessionState {
    /// The guest process.
    pub(crate) process: Process,
    /// The kernel the guest runs against.
    pub(crate) kernel: Kernel<CaptureHost>,
    /// The per-session guest audio bridge and pending byte queues.
    pub(crate) audio: SessionAudio,
}

impl AnixSession {
    /// Locks the runtime state, recovering from a panic in an earlier call.
    ///
    /// A panic leaves the state possibly inconsistent, but the FFI boundary
    /// reports it as [`AnixStatus::Panic`]; recovering the lock lets the caller
    /// inspect or destroy the session instead of deadlocking.
    pub(crate) fn state(&self) -> MutexGuard<'_, SessionState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Addresses of sessions that have been created and not yet destroyed.
static LIVE_SESSIONS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn registry() -> MutexGuard<'static, Vec<usize>> {
    LIVE_SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Loads `elf_path` from the guest filesystem rooted at `root` and registers a
/// new session, returning its handle.
///
/// `elf_path` is resolved with the guest VFS, so an absolute path starts at
/// `root` and `..` cannot climb out of it. The image runs on the runtime's
/// default stack with the standard auxiliary vector.
pub(crate) fn create(root: &Path, elf_path: &Path) -> Result<*mut AnixSession, AnixStatus> {
    let vfs = Vfs::new(root).map_err(|_| AnixStatus::Io)?;
    let resolved = vfs
        .resolve(Path::new("/"), elf_path)
        .map_err(|_| AnixStatus::Io)?;
    let image = std::fs::read(&resolved.host).map_err(|_| AnixStatus::Io)?;

    let mut memory = AddressSpace::new();
    let loaded =
        loader::load(&image, &mut memory, DEFAULT_LOAD_BIAS).map_err(|_| AnixStatus::Load)?;

    let elf_display = elf_path.to_string_lossy().into_owned();
    let argv = [elf_display.as_str()];
    let envp: [&str; 0] = [];
    let sp = loader::build_initial_stack(
        &mut memory,
        DEFAULT_STACK_TOP,
        DEFAULT_STACK_SIZE,
        &argv,
        &envp,
        &loaded.auxv(),
    )
    .map_err(|_| AnixStatus::Load)?;

    let process = Process::new(GUEST_PID, memory, loaded.entry, sp);
    let kernel = Kernel::new(vfs, CaptureHost::new());
    let audio = SessionAudio::new();
    let raw = Box::into_raw(Box::new(AnixSession {
        state: Mutex::new(SessionState {
            process,
            kernel,
            audio,
        }),
    }));
    registry().push(raw as usize);
    Ok(raw)
}

/// Runs `body` with the session behind `handle`.
///
/// # Safety
///
/// `handle` must be null or a handle returned by [`create`] that has not been
/// destroyed yet. The caller must ensure no other thread destroys it during
/// the call.
pub(crate) unsafe fn with_session<R>(
    handle: *mut AnixSession,
    body: impl FnOnce(&AnixSession) -> R,
) -> Result<R, AnixStatus> {
    if handle.is_null() {
        return Err(AnixStatus::NullHandle);
    }
    if !registry().contains(&(handle as usize)) {
        return Err(AnixStatus::InvalidHandle);
    }
    // SAFETY: the registry holds this address for a live allocation that the
    // caller promised not to destroy concurrently.
    let session = unsafe { &*handle };
    Ok(body(session))
}

/// Unregisters and frees the session behind `handle`.
///
/// Returns [`AnixStatus::NullHandle`] for a null handle and
/// [`AnixStatus::InvalidHandle`] when the handle is not live, so a double free
/// is reported instead of being undefined behavior.
///
/// # Safety
///
/// `handle` must be null or a handle returned by [`create`] that has not been
/// destroyed yet, and no other thread may be using it.
pub(crate) unsafe fn destroy(handle: *mut AnixSession) -> AnixStatus {
    if handle.is_null() {
        return AnixStatus::NullHandle;
    }
    let removed = {
        let mut live = registry();
        match live.iter().position(|entry| *entry == handle as usize) {
            Some(index) => {
                live.swap_remove(index);
                true
            }
            None => false,
        }
    };
    if !removed {
        return AnixStatus::InvalidHandle;
    }
    // SAFETY: removing the address from the registry above gives this call
    // exclusive ownership of the allocation.
    drop(unsafe { Box::from_raw(handle) });
    AnixStatus::Ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn null_and_unknown_handles_are_rejected() {
        let mut outcome = 0;
        assert_eq!(
            unsafe { with_session(ptr::null_mut(), |_| outcome += 1) },
            Err(AnixStatus::NullHandle)
        );
        assert_eq!(outcome, 0);

        let bogus = 0x1 as *mut AnixSession;
        assert_eq!(
            unsafe { with_session(bogus, |_| outcome += 1) },
            Err(AnixStatus::InvalidHandle)
        );
        assert_eq!(outcome, 0);

        assert_eq!(unsafe { destroy(ptr::null_mut()) }, AnixStatus::NullHandle);
        assert_eq!(unsafe { destroy(bogus) }, AnixStatus::InvalidHandle);
    }
}
