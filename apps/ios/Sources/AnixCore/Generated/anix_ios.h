// C interface for the anix-ios guest runtime.
//
// This header is committed and must match the `extern "C"` exports in
// crates/anix-ios. scripts/check-ffi.sh compares the symbol list and the ABI
// version, so change the Rust and this header together.
#ifndef ANIX_IOS_H
#define ANIX_IOS_H

#include <stddef.h>
#include <stdint.h>

// Version of the C ABI implemented by the library. It must equal
// abi::ABI_VERSION in crates/anix-ios/src/abi.rs.
#define ANIX_IOS_ABI_VERSION 2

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
} AnixStatus;

// Result of one anix_session_run slice. The values match the AnixRunOutcome
// discriminants in crates/anix-ios/src/abi.rs.
typedef enum AnixRunOutcome {
  AnixRunOutcome_Running = 0,
  AnixRunOutcome_Exited = 1,
  AnixRunOutcome_BudgetExhausted = 2,
} AnixRunOutcome;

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

#endif // ANIX_IOS_H
