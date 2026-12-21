#include "AnixSessionAudioShim.h"

#include "Generated/anix_ios.h"

int32_t anix_shim_audio_read_playback(void *session, uint8_t *buffer,
                                      size_t capacity, size_t *out_read) {
    return (int32_t)anix_session_audio_read_playback(
        (AnixSession *)session, buffer, capacity, out_read);
}

int32_t anix_shim_audio_push_capture(void *session, uint32_t sample_rate,
                                     uint8_t channels, int32_t sample_format,
                                     const uint8_t *data, size_t len) {
    return (int32_t)anix_session_audio_capture(
        (AnixSession *)session, sample_rate, channels,
        (AnixAudioSampleFormat)sample_format, data, len);
}

int32_t anix_shim_audio_set_route(void *session, int32_t route,
                                  bool input_available) {
    return (int32_t)anix_session_audio_set_route(
        (AnixSession *)session, (AnixAudioOutputRoute)route, input_available);
}

int32_t anix_shim_audio_set_mic_permission(void *session, int32_t permission) {
    return (int32_t)anix_session_audio_set_mic_permission(
        (AnixSession *)session, (AnixAudioMicPermission)permission);
}

int32_t anix_shim_audio_set_session_state(void *session, int32_t state) {
    return (int32_t)anix_session_audio_set_state(
        (AnixSession *)session, (AnixAudioSessionState)state);
}

int32_t anix_shim_audio_clear(void *session) {
    return (int32_t)anix_session_audio_clear((AnixSession *)session);
}
