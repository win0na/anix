#ifndef ANIX_SESSION_AUDIO_SHIM_H
#define ANIX_SESSION_AUDIO_SHIM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Thin C wrappers over the anix-ios session audio FFI. Swift cannot import the
// generated header directly, so these keep the zero-indexed enum values and raw
// status codes explicit at the module boundary.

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

#endif // ANIX_SESSION_AUDIO_SHIM_H
