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

use anix_emu::audio::{
    AudioError, AudioStats, MicPermission, OutputRoute, SampleFormat, SessionState,
};

/// Version of the C ABI implemented by this library.
///
/// History:
///
/// - `1`: placeholder interface with only the version query.
/// - `2`: session lifecycle, the run loop, terminal input and output, and
///   exit status.
/// - `3`: per-session guest audio bridge (`anix_session_audio_*`), audio
///   status variants, audio enums, and [`AnixAudioStats`].
/// - `4`: production bootstrap installer (`anix_bootstrap_install`) and
///   bootstrap status variants.
/// - `5`: read-only guest Files listing and search (`anix_files_list`,
///   `anix_files_search`) and filesystem status variants.
/// - `6`: bounded raw guest file reads (`anix_files_read`) and the
///   [`AnixStatus::IsDirectory`] and [`AnixStatus::TooLarge`] status variants.
pub const ABI_VERSION: u32 = 6;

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
    /// The PCM format is invalid or the data is not a whole number of frames.
    AudioInvalidFormat = 8,
    /// The playback or capture audio queue is at capacity.
    AudioFull = 9,
    /// The audio bridge was closed.
    AudioClosed = 10,
    /// Microphone permission has not been granted.
    AudioPermissionDenied = 11,
    /// No audio input is available on the current route.
    AudioInputUnavailable = 12,
    /// The requested audio session state transition is not allowed.
    AudioInvalidTransition = 13,
    /// The bootstrap manifest is not valid JSON or failed validation.
    BootstrapManifest = 14,
    /// The bootstrap archive is corrupt, exceeds its bound, or does not match
    /// the manifest.
    BootstrapArchive = 15,
    /// There is not enough free space for the bootstrap and its reserve.
    BootstrapNoSpace = 16,
    /// The bootstrap version is already installed with a different manifest.
    BootstrapConflict = 17,
    /// A filesystem operation during bootstrap install failed.
    BootstrapIo = 18,
    /// The requested guest path does not exist.
    NotFound = 19,
    /// The output buffer is too small; the required length is reported.
    BufferTooSmall = 20,
    /// The guest path leaves the root or is not permitted.
    AccessDenied = 21,
    /// The guest path is a file where a directory was required.
    NotDirectory = 22,
    /// The guest path is a directory where a file was required.
    IsDirectory = 23,
    /// The guest file exceeds the read size bound.
    TooLarge = 24,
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

impl From<AudioError> for AnixStatus {
    fn from(error: AudioError) -> Self {
        match error {
            AudioError::InvalidFormat => Self::AudioInvalidFormat,
            AudioError::Full => Self::AudioFull,
            AudioError::Closed => Self::AudioClosed,
            AudioError::PermissionDenied => Self::AudioPermissionDenied,
            AudioError::InputUnavailable => Self::AudioInputUnavailable,
            AudioError::InvalidTransition { .. } => Self::AudioInvalidTransition,
        }
    }
}

/// Sample encoding of one PCM channel value.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnixAudioSampleFormat {
    /// Unsigned 8-bit, silence at 128.
    U8 = 0,
    /// Signed 16-bit little-endian.
    S16Le = 1,
    /// Signed 32-bit little-endian.
    S32Le = 2,
    /// 32-bit IEEE float little-endian.
    F32Le = 3,
}

impl TryFrom<i32> for AnixAudioSampleFormat {
    type Error = ();

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::U8),
            1 => Ok(Self::S16Le),
            2 => Ok(Self::S32Le),
            3 => Ok(Self::F32Le),
            _ => Err(()),
        }
    }
}

impl From<SampleFormat> for AnixAudioSampleFormat {
    fn from(format: SampleFormat) -> Self {
        match format {
            SampleFormat::U8 => Self::U8,
            SampleFormat::S16Le => Self::S16Le,
            SampleFormat::S32Le => Self::S32Le,
            SampleFormat::F32Le => Self::F32Le,
        }
    }
}

impl From<AnixAudioSampleFormat> for SampleFormat {
    fn from(format: AnixAudioSampleFormat) -> Self {
        match format {
            AnixAudioSampleFormat::U8 => Self::U8,
            AnixAudioSampleFormat::S16Le => Self::S16Le,
            AnixAudioSampleFormat::S32Le => Self::S32Le,
            AnixAudioSampleFormat::F32Le => Self::F32Le,
        }
    }
}

/// Where playback is going, as reported by the host audio session.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnixAudioOutputRoute {
    /// Built-in speaker.
    Speaker = 0,
    /// Wired or USB headphones.
    Headphones = 1,
    /// Bluetooth output.
    Bluetooth = 2,
    /// AirPlay output.
    AirPlay = 3,
    /// The route is not known yet.
    Unknown = 4,
}

impl TryFrom<i32> for AnixAudioOutputRoute {
    type Error = ();

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Speaker),
            1 => Ok(Self::Headphones),
            2 => Ok(Self::Bluetooth),
            3 => Ok(Self::AirPlay),
            4 => Ok(Self::Unknown),
            _ => Err(()),
        }
    }
}

impl From<OutputRoute> for AnixAudioOutputRoute {
    fn from(route: OutputRoute) -> Self {
        match route {
            OutputRoute::Speaker => Self::Speaker,
            OutputRoute::Headphones => Self::Headphones,
            OutputRoute::Bluetooth => Self::Bluetooth,
            OutputRoute::AirPlay => Self::AirPlay,
            OutputRoute::Unknown => Self::Unknown,
        }
    }
}

impl From<AnixAudioOutputRoute> for OutputRoute {
    fn from(route: AnixAudioOutputRoute) -> Self {
        match route {
            AnixAudioOutputRoute::Speaker => Self::Speaker,
            AnixAudioOutputRoute::Headphones => Self::Headphones,
            AnixAudioOutputRoute::Bluetooth => Self::Bluetooth,
            AnixAudioOutputRoute::AirPlay => Self::AirPlay,
            AnixAudioOutputRoute::Unknown => Self::Unknown,
        }
    }
}

/// Host microphone permission.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnixAudioMicPermission {
    /// The user has not been asked yet.
    Unknown = 0,
    /// Microphone access is allowed.
    Granted = 1,
    /// Microphone access was refused.
    Denied = 2,
}

impl TryFrom<i32> for AnixAudioMicPermission {
    type Error = ();

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Unknown),
            1 => Ok(Self::Granted),
            2 => Ok(Self::Denied),
            _ => Err(()),
        }
    }
}

impl From<MicPermission> for AnixAudioMicPermission {
    fn from(permission: MicPermission) -> Self {
        match permission {
            MicPermission::Unknown => Self::Unknown,
            MicPermission::Granted => Self::Granted,
            MicPermission::Denied => Self::Denied,
        }
    }
}

impl From<AnixAudioMicPermission> for MicPermission {
    fn from(permission: AnixAudioMicPermission) -> Self {
        match permission {
            AnixAudioMicPermission::Unknown => Self::Unknown,
            AnixAudioMicPermission::Granted => Self::Granted,
            AnixAudioMicPermission::Denied => Self::Denied,
        }
    }
}

/// State of the audio session.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnixAudioSessionState {
    /// Running; queued audio drains.
    Active = 0,
    /// Another app or a call took the session; the queue is paused.
    Interrupted = 1,
    /// The app is in the background; the queue is paused.
    Suspended = 2,
    /// The session was stopped; the queue is paused.
    Stopped = 3,
}

impl TryFrom<i32> for AnixAudioSessionState {
    type Error = ();

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Active),
            1 => Ok(Self::Interrupted),
            2 => Ok(Self::Suspended),
            3 => Ok(Self::Stopped),
            _ => Err(()),
        }
    }
}

impl From<SessionState> for AnixAudioSessionState {
    fn from(state: SessionState) -> Self {
        match state {
            SessionState::Active => Self::Active,
            SessionState::Interrupted => Self::Interrupted,
            SessionState::Suspended => Self::Suspended,
            SessionState::Stopped => Self::Stopped,
        }
    }
}

impl From<AnixAudioSessionState> for SessionState {
    fn from(state: AnixAudioSessionState) -> Self {
        match state {
            AnixAudioSessionState::Active => Self::Active,
            AnixAudioSessionState::Interrupted => Self::Interrupted,
            AnixAudioSessionState::Suspended => Self::Suspended,
            AnixAudioSessionState::Stopped => Self::Stopped,
        }
    }
}

/// Counters for one session audio bridge, covering both directions.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnixAudioStats {
    /// Buffers accepted into the playback or capture queue.
    pub pushed: u64,
    /// Buffers rejected by a push or capture call.
    pub dropped: u64,
    /// Frames produced by conversion in either direction.
    pub converted_frames: u64,
    /// Drains of an empty queue while the session was active.
    pub underruns: u64,
}

impl From<AudioStats> for AnixAudioStats {
    fn from(stats: AudioStats) -> Self {
        Self {
            pushed: stats.pushed,
            dropped: stats.dropped,
            converted_frames: stats.converted_frames,
            underruns: stats.underruns,
        }
    }
}
