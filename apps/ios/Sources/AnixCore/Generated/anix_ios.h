// C interface for the anix-ios guest runtime.
//
// This header is committed and must match the `extern "C"` exports in
// crates/anix-ios. scripts/check-ffi.sh compares the symbol list and the ABI
// version, so change the Rust and this header together.
#ifndef ANIX_IOS_H
#define ANIX_IOS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Version of the C ABI implemented by the library. It must equal
// abi::ABI_VERSION in crates/anix-ios/src/abi.rs.
#define ANIX_IOS_ABI_VERSION 6

// Status returned by every fallible call. The values match the AnixStatus
// discriminants in crates/anix-ios/src/abi.rs.
typedef enum AnixStatus {
  AnixStatus_Ok = 0,
  AnixStatus_NullHandle = 1,
  AnixStatus_InvalidHandle = 2,
  AnixStatus_InvalidArgument = 3,
  AnixStatus_NotExited = 4,
  AnixStatus_Io = 5,
  AnixStatus_Load = 6,
  AnixStatus_Panic = 7,
  AnixStatus_AudioInvalidFormat = 8,
  AnixStatus_AudioFull = 9,
  AnixStatus_AudioClosed = 10,
  AnixStatus_AudioPermissionDenied = 11,
  AnixStatus_AudioInputUnavailable = 12,
  AnixStatus_AudioInvalidTransition = 13,
  AnixStatus_BootstrapManifest = 14,
  AnixStatus_BootstrapArchive = 15,
  AnixStatus_BootstrapNoSpace = 16,
  AnixStatus_BootstrapConflict = 17,
  AnixStatus_BootstrapIo = 18,
  // The requested guest path does not exist.
  AnixStatus_NotFound = 19,
  // The output buffer is too small; out_len receives the required size.
  AnixStatus_BufferTooSmall = 20,
  // The guest path leaves the root or is not permitted.
  AnixStatus_AccessDenied = 21,
  // The guest path is a file where a directory was required.
  AnixStatus_NotDirectory = 22,
  // The guest path is a directory where a file was required.
  AnixStatus_IsDirectory = 23,
  // The guest file exceeds the read size bound.
  AnixStatus_TooLarge = 24,
} AnixStatus;

// Result of one anix_session_run slice. The values match the AnixRunOutcome
// discriminants in crates/anix-ios/src/abi.rs.
typedef enum AnixRunOutcome {
  AnixRunOutcome_Running = 0,
  AnixRunOutcome_Exited = 1,
  AnixRunOutcome_BudgetExhausted = 2,
} AnixRunOutcome;

// Sample encoding of one PCM channel value. The values match the
// AnixAudioSampleFormat discriminants in crates/anix-ios/src/abi.rs.
typedef enum AnixAudioSampleFormat {
  AnixAudioSampleFormat_U8 = 0,
  AnixAudioSampleFormat_S16Le = 1,
  AnixAudioSampleFormat_S32Le = 2,
  AnixAudioSampleFormat_F32Le = 3,
} AnixAudioSampleFormat;

// Where playback is going, as reported by the host audio session. The values
// match the AnixAudioOutputRoute discriminants in crates/anix-ios/src/abi.rs.
typedef enum AnixAudioOutputRoute {
  AnixAudioOutputRoute_Speaker = 0,
  AnixAudioOutputRoute_Headphones = 1,
  AnixAudioOutputRoute_Bluetooth = 2,
  AnixAudioOutputRoute_AirPlay = 3,
  AnixAudioOutputRoute_Unknown = 4,
} AnixAudioOutputRoute;

// Host microphone permission. The values match the AnixAudioMicPermission
// discriminants in crates/anix-ios/src/abi.rs.
typedef enum AnixAudioMicPermission {
  AnixAudioMicPermission_Unknown = 0,
  AnixAudioMicPermission_Granted = 1,
  AnixAudioMicPermission_Denied = 2,
} AnixAudioMicPermission;

// State of the audio session. The values match the AnixAudioSessionState
// discriminants in crates/anix-ios/src/abi.rs.
typedef enum AnixAudioSessionState {
  AnixAudioSessionState_Active = 0,
  AnixAudioSessionState_Interrupted = 1,
  AnixAudioSessionState_Suspended = 2,
  AnixAudioSessionState_Stopped = 3,
} AnixAudioSessionState;

// Counters for one session audio bridge, covering both directions. The fields
// match AnixAudioStats in crates/anix-ios/src/abi.rs.
typedef struct AnixAudioStats {
  uint64_t pushed;
  uint64_t dropped;
  uint64_t converted_frames;
  uint64_t underruns;
} AnixAudioStats;

// An opaque guest session. Create it with anix_session_create and destroy it
// exactly once with anix_session_destroy.
typedef struct AnixSession AnixSession;

// Returns the ABI version. Compare it with ANIX_IOS_ABI_VERSION before calling
// any other export.
uint32_t anix_ios_abi_version(void);

// Creates a session that runs elf_path inside the guest root. On success
// *out_session owns a handle; on failure it is null.
AnixStatus anix_session_create(const char *root, const char *elf_path,
                               AnixSession **out_session);

// Runs at most budget guest instructions and writes the outcome.
AnixStatus anix_session_run(AnixSession *session, uint64_t budget,
                            AnixRunOutcome *out_outcome);

// Queues len bytes of terminal input and writes how many bytes were accepted.
AnixStatus anix_session_write_input(AnixSession *session, const uint8_t *data,
                                    size_t len, size_t *out_written);

// Copies up to capacity bytes of terminal output and writes how many were read.
AnixStatus anix_session_read_output(AnixSession *session, uint8_t *buffer,
                                    size_t capacity, size_t *out_read);

// Writes the exit code, or returns NotExited while the guest is running.
AnixStatus anix_session_exit_status(AnixSession *session, int32_t *out_code);

// Requests the guest exit with code, truncated to the low eight bits.
AnixStatus anix_session_request_exit(AnixSession *session, int32_t code);

// Destroys a session. The handle is dangling afterwards.
AnixStatus anix_session_destroy(AnixSession *session);

// Queues len bytes of guest playback PCM in the given format. Zero length is
// accepted with a null data pointer.
AnixStatus anix_session_audio_push(AnixSession *session, uint32_t sample_rate,
                                   uint8_t channels,
                                   AnixAudioSampleFormat sample_format,
                                   const uint8_t *data, size_t len);

// Submits host microphone PCM (48 kHz stereo f32 little-endian) converted to
// the given guest format.
AnixStatus anix_session_audio_capture(AnixSession *session,
                                      uint32_t sample_rate, uint8_t channels,
                                      AnixAudioSampleFormat sample_format,
                                      const uint8_t *data, size_t len);

// Copies up to capacity bytes of host-format playback audio and writes how many
// bytes were read. out_read is set to zero on error.
AnixStatus anix_session_audio_read_playback(AnixSession *session,
                                            uint8_t *buffer, size_t capacity,
                                            size_t *out_read);

// Copies up to capacity bytes of guest-format capture audio and writes how many
// bytes were read. out_read is set to zero on error.
AnixStatus anix_session_audio_read_capture(AnixSession *session,
                                           uint8_t *buffer, size_t capacity,
                                           size_t *out_read);

// Records the host output route and whether audio input is available.
AnixStatus anix_session_audio_set_route(AnixSession *session,
                                        AnixAudioOutputRoute route,
                                        bool input_available);

// Records the host microphone permission.
AnixStatus anix_session_audio_set_mic_permission(
    AnixSession *session, AnixAudioMicPermission permission);

// Requests a transition of the audio session state.
AnixStatus anix_session_audio_set_state(AnixSession *session,
                                        AnixAudioSessionState state);

// Discards queued playback, capture, and pending audio bytes.
AnixStatus anix_session_audio_clear(AnixSession *session);

// Writes a snapshot of the session audio counters.
AnixStatus anix_session_audio_stats(AnixSession *session,
                                    AnixAudioStats *out_stats);

// Writes the fixed host audio format (48 kHz stereo f32 little-endian).
AnixStatus anix_session_audio_host_format(AnixSession *session,
                                          uint32_t *out_sample_rate,
                                          uint8_t *out_channels,
                                          AnixAudioSampleFormat *out_sample_format);

// Verifies the manifest and gzip-compressed sealed tar archive, then extracts
// and activates the version under root using the anix-host Bootstrap Installer.
AnixStatus anix_bootstrap_install(const char *root, const uint8_t *manifest_json,
                                  size_t manifest_json_len,
                                  const uint8_t *archive_gz,
                                  size_t archive_gz_len,
                                  uint64_t reserve_bytes);

// Lists the immediate children of absolute guest directory path as a JSON
// array sorted by path, bounded in entry count and encoded size. Each object
// has path, name, is_directory, size, modified_seconds, and modified_nanos.
// On failure out_len is zero; when out is null or capacity is too small,
// out_len receives the required size and BufferTooSmall is returned.
AnixStatus anix_files_list(const char *root, const char *path,
                           uint8_t *out, size_t capacity, size_t *out_len);

// Searches absolute guest directory recursively for entries whose name
// contains query case-insensitively and writes a JSON array with the same
// object fields as anix_files_list. Empty query returns an empty array.
// Output uses the same required-size and BufferTooSmall protocol as
// anix_files_list.
AnixStatus anix_files_search(const char *root, const char *directory,
                             const char *query, uint8_t *out,
                             size_t capacity, size_t *out_len);

// Reads the raw bytes of absolute guest file path under root. root must
// already exist as a directory and is never created. Symlinks stay inside the
// guest root, /proc and /dev paths are hidden, and non-regular files or files
// over 16 MiB are rejected. On failure out_len is zero; when out is null or
// capacity is too small, out_len receives the required size and
// BufferTooSmall is returned. An empty file succeeds with out_len zero even
// when out is null and capacity is zero.
AnixStatus anix_files_read(const char *root, const char *path, uint8_t *out,
                           size_t capacity, size_t *out_len);

#endif // ANIX_IOS_H
