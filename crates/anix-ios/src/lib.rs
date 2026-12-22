//! iOS FFI over the anix user-mode runtime.
//!
//! This crate exposes a small C ABI to Swift. A caller creates an
//! [`AnixSession`] from a guest root directory and an ELF path inside it, then
//! drives it: run instruction slices, feed terminal input, drain captured
//! output, read the exit status, request an exit, and finally destroy the
//! session.
//!
//! The ABI constants live in [`abi`]. Every exported function validates its
//! pointers and is wrapped in `catch_unwind`, so a Rust panic becomes
//! [`abi::AnixStatus::Panic`] instead of unwinding into C. Note that the
//! workspace release profile sets `panic = "abort"`; under that profile a
//! panic aborts the process rather than being caught.
//!
//! [`anix_bootstrap_install`] verifies and installs a sealed bootstrap archive
//! under a root directory.

pub mod abi;
mod audio;
mod bootstrap;
pub mod capabilities;
mod ffi;
mod files;
mod host;
mod session;

#[cfg(test)]
mod test_image;

pub use abi::{
    AnixAudioMicPermission, AnixAudioOutputRoute, AnixAudioSampleFormat, AnixAudioSessionState,
    AnixAudioStats, AnixRunOutcome, AnixStatus,
};
pub use capabilities::{
    probe, CapabilityReason, CapabilityReport, CapabilityStatus, Distribution, Entitlement,
    EntitlementKeyError, Fallback, Feature, HardwareLimits, MemoryTier, Permission,
    PermissionState, ProvisioningProfile, RuntimeProbe,
};
pub use ffi::{
    anix_bootstrap_install, anix_files_list, anix_files_read, anix_files_search,
    anix_session_audio_capture,
    anix_session_audio_clear, anix_session_audio_host_format, anix_session_audio_push,
    anix_session_audio_read_capture, anix_session_audio_read_playback,
    anix_session_audio_set_mic_permission, anix_session_audio_set_route,
    anix_session_audio_set_state, anix_session_audio_stats, anix_session_create,
    anix_session_destroy, anix_session_exit_status, anix_session_read_output,
    anix_session_request_exit, anix_session_run, anix_session_write_input,
};
pub use session::AnixSession;

/// Returns the ABI version of the anix iOS core.
///
/// The value is [`abi::ABI_VERSION`]; see that constant for the version
/// history. A caller should compare it with the version it was built against
/// before using any other export.
#[no_mangle]
pub extern "C" fn anix_ios_abi_version() -> u32 {
    std::panic::catch_unwind(|| abi::ABI_VERSION).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::anix_ios_abi_version;

    #[test]
    fn abi_version_is_positive() {
        assert!(anix_ios_abi_version() > 0);
    }
}
