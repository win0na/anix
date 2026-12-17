//! C ABI types shared between Rust and Swift.
//!
//! The ABI is versioned: [`ABI_VERSION`] changes whenever an exported
//! function's signature, an enum discriminant, or a documented ownership rule
//! changes. Swift reads [`crate::anix_ios_abi_version`] once at startup and
//! refuses to call into a library that reports a different version.
//!
//! Every fallible function returns [`AnixStatus`]. Functions that produce a
//! value besides the status write it through an out parameter, except
//! [`crate::anix_session_create`], which writes the new handle through an out
//! parameter and returns the status.

/// Version of the C ABI implemented by this library.
///
/// History:
///
/// - `1`: placeholder interface with only the version query.
/// - `2`: session lifecycle, the run loop, terminal input and output, and
///   exit status.
pub const ABI_VERSION: u32 = 2;

/// Status returned by every fallible FFI call.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnixStatus {
    /// The call succeeded.
    Ok = 0,
    /// A required handle argument was null.
    NullHandle = 1,
    /// The handle does not refer to a live session.
    InvalidHandle = 2,
    /// A pointer, length, or path argument was invalid.
    InvalidArgument = 3,
    /// The session has not exited, so no exit status is available.
    NotExited = 4,
    /// The guest root or the ELF image could not be read.
    Io = 5,
    /// The ELF image could not be loaded.
    Load = 6,
    /// A panic was caught at the FFI boundary. The session state may be
    /// inconsistent and should be destroyed.
    Panic = 7,
}

impl AnixStatus {
    /// Returns true for [`AnixStatus::Ok`].
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Result of one [`crate::anix_session_run`] slice.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnixRunOutcome {
    /// The process is runnable but yielded before exiting or using its whole
    /// instruction budget.
    Running = 0,
    /// The process exited. Query [`crate::anix_session_exit_status`] for the
    /// exit code.
    Exited = 1,
    /// The instruction budget ran out. Call run again to continue.
    BudgetExhausted = 2,
}
