/* SPDX-License-Identifier: MIT
 *
 * Example Manpack plugin: a crude walkie-talkie effect on every voice, and a beep when somebody stops talking.
 * Build from a Visual Studio x64 prompt:
 *   cl /LD /I ..\..\crates\manpack-plugin-api\include tone_plugin.c
 */
#include "manpack_plugin.h"

static const ManpackHost *g_host;
static int16_t g_beep[4800];

static int32_t MANPACK_CALL on_init(void) {
    int i;
    for (i = 0; i < 4800; ++i) g_beep[i] = (int16_t)((i / 24) % 2 ? 2000 : -2000); /* 1 kHz square, 100 ms */
    g_host->set_own_data(g_host, "tone 1.0");
    g_host->log(g_host, MANPACK_LOG_INFO, "tone plugin ready");
    return 1;
}

static void MANPACK_CALL on_talking(ManpackClientId client, int32_t talking) {
    if (!talking && client != g_host->get_own_client(g_host)) {
        g_host->play_sound(g_host, g_beep, 4800, 1, MANPACK_SAMPLE_RATE, 0.5f);
    }
}

static void MANPACK_CALL on_voice(ManpackClientId client, int16_t *samples, size_t frames, uint32_t channels) {
    size_t i;
    (void)client;
    for (i = 0; i < frames * channels; ++i) {
        int v = samples[i] * 3;
        samples[i] = (int16_t)(v > 9000 ? 9000 : v < -9000 ? -9000 : v);
    }
}

static const ManpackPlugin g_plugin = {
    .size = sizeof(ManpackPlugin),
    .api_version = MANPACK_API_VERSION,
    .id = "tone",
    .name = "Tone example",
    .version = "1.0",
    .author = "Manpack",
    .voice_channels = 1,
    .init = on_init,
    .on_talking = on_talking,
    .on_voice_audio = on_voice,
};

MANPACK_EXPORT const ManpackPlugin *MANPACK_CALL manpack_plugin(const ManpackHost *host) {
    g_host = host;
    return &g_plugin;
}
