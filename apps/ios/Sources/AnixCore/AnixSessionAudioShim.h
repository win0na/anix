#ifndef ANIX_SESSION_AUDIO_SHIM_H
#define ANIX_SESSION_AUDIO_SHIM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Thin C wrappers over the anix-ios session FFI. Swift cannot import the
// generated header directly, so these keep the zero-indexed enum values and raw
// status codes explicit at the module boundary.

uint32_t anix_shim_abi_version(void);
uint32_t anix_shim_expected_abi_version(void);

void *anix_shim_session_create(const char *root, const char *elf_path,
                               int32_t *out_status);
int32_t anix_shim_session_run(void *session, uint64_t budget,
                              int32_t *out_outcome);
int32_t anix_shim_session_destroy(void *session);

int32_t anix_shim_audio_read_playback(void *session, uint8_t *buffer,
                                      size_t capacity, size_t *out_read);

int32_t anix_shim_audio_push_capture(void *session, uint32_t sample_rate,
                                     uint8_t channels, int32_t sample_format,
                                     const uint8_t *data, size_t len);

int32_t anix_shim_audio_set_route(void *session, int32_t route,
                                  bool input_available);

int32_t anix_shim_audio_set_mic_permission(void *session, int32_t permission);

int32_t anix_shim_audio_set_session_state(void *session, int32_t state);

int32_t anix_shim_audio_clear(void *session);

int32_t anix_shim_bootstrap_install(const char *root,
                                    const uint8_t *manifest_json,
                                    size_t manifest_json_len,
                                    const uint8_t *archive_gz,
                                    size_t archive_gz_len,
                                    uint64_t reserve_bytes);

int32_t anix_shim_files_list(const char *root, const char *path,
                             uint8_t *out, size_t capacity, size_t *out_len);

int32_t anix_shim_files_read(const char *root, const char *path,
                             uint8_t *out, size_t capacity, size_t *out_len);

int32_t anix_shim_files_search(const char *root, const char *directory,
                               const char *query, uint8_t *out,
                               size_t capacity, size_t *out_len);

#endif // ANIX_SESSION_AUDIO_SHIM_H
