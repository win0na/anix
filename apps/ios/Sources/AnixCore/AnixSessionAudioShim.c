#include "AnixSessionAudioShim.h"

#include "Generated/anix_ios.h"

uint32_t anix_shim_abi_version(void) {
    return anix_ios_abi_version();
}

uint32_t anix_shim_expected_abi_version(void) {
    return (uint32_t)ANIX_IOS_ABI_VERSION;
}

void *anix_shim_session_create(const char *root, const char *elf_path,
                               int32_t *out_status) {
    if (out_status == NULL) {
        return NULL;
    }
    *out_status = (int32_t)AnixStatus_InvalidArgument;
    if (root == NULL || elf_path == NULL) {
        return NULL;
    }
    AnixSession *session = NULL;
    AnixStatus status = anix_session_create(root, elf_path, &session);
    *out_status = (int32_t)status;
    if (status != AnixStatus_Ok) {
        return NULL;
    }
    return (void *)session;
}

int32_t anix_shim_session_run(void *session, uint64_t budget,
                              int32_t *out_outcome) {
    if (out_outcome == NULL) {
        return (int32_t)AnixStatus_InvalidArgument;
    }
    AnixRunOutcome outcome = AnixRunOutcome_Running;
    AnixStatus status =
        anix_session_run((AnixSession *)session, budget, &outcome);
    if (status == AnixStatus_Ok) {
        *out_outcome = (int32_t)outcome;
    }
    return (int32_t)status;
}

int32_t anix_shim_session_destroy(void *session) {
    return (int32_t)anix_session_destroy((AnixSession *)session);
}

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

int32_t anix_shim_bootstrap_install(const char *root,
                                    const uint8_t *manifest_json,
                                    size_t manifest_json_len,
                                    const uint8_t *archive_gz,
                                    size_t archive_gz_len,
                                    uint64_t reserve_bytes) {
    return (int32_t)anix_bootstrap_install(root, manifest_json,
                                           manifest_json_len, archive_gz,
                                           archive_gz_len, reserve_bytes);
}

int32_t anix_shim_files_list(const char *root, const char *path,
                             uint8_t *out, size_t capacity,
                             size_t *out_len) {
    return (int32_t)anix_files_list(root, path, out, capacity, out_len);
}

int32_t anix_shim_files_read(const char *root, const char *path,
                             uint8_t *out, size_t capacity,
                             size_t *out_len) {
    return (int32_t)anix_files_read(root, path, out, capacity, out_len);
}

int32_t anix_shim_files_search(const char *root, const char *directory,
                               const char *query, uint8_t *out,
                               size_t capacity, size_t *out_len) {
    return (int32_t)anix_files_search(root, directory, query, out, capacity,
                                      out_len);
}
