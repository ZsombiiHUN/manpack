/* SPDX-License-Identifier: MPL-2.0 */
/* Uses every part of the plugin API and reports through the log. */
#include "manpack_plugin.h"
#include <stdio.h>
#include <string.h>

static const ManpackHost *h;
static volatile long mic_blocks, voice_blocks, mix_blocks;

#define SAY(...) do { char line_[512]; snprintf(line_, sizeof line_, __VA_ARGS__); h->log(h, MANPACK_LOG_INFO, line_); } while (0)

static int32_t MANPACK_CALL init(void) {
    char folder[400];
    SAY("sizes %zu %zu", sizeof(ManpackHost), sizeof(ManpackPlugin));
    SAY("folder %zu %s", h->get_data_folder(h, folder, sizeof folder) == strlen(folder) + 1 ? (size_t)1 : (size_t)0, folder);
    SAY("own data %d", h->set_own_data(h, "hello from probe"));
    return 1;
}
static void MANPACK_CALL on_shutdown(void) { SAY("shutdown"); }
static void MANPACK_CALL on_connected(ManpackClientId own) {
    char name[64], uid[80], server[64], channel[64], tiny[4];
    ManpackClientId ids[8];
    ManpackChannelId channels[8];
    size_t n = h->get_clients(h, 0, ids, 8), c = h->get_channels(h, channels, 8);
    h->get_client_string(h, own, MANPACK_CLIENT_NAME, name, sizeof name);
    h->get_client_string(h, own, MANPACK_CLIENT_UID, uid, sizeof uid);
    h->get_server_string(h, MANPACK_SERVER_NAME, server, sizeof server);
    h->get_channel_string(h, channels[0], MANPACK_CHANNEL_NAME, channel, sizeof channel);
    h->get_client_string(h, own, MANPACK_CLIENT_NAME, tiny, sizeof tiny);
    SAY("connected own=%d name=%s tiny=%s uid=%zu server=%s clients=%zu channels=%zu first=%s bitrate=%d in=%d missing=%d",
        own == h->get_own_client(h), name, tiny, strlen(uid), server, n, c, channel,
        h->get_channel_int(h, channels[0], MANPACK_CHANNEL_BITRATE),
        h->get_client_int(h, own, MANPACK_CLIENT_CHANNEL) == (int32_t)channels[0], h->get_client_int(h, 9999, MANPACK_CLIENT_TALKING));
}
static void MANPACK_CALL on_disconnected(void) { SAY("disconnected"); }
static void MANPACK_CALL on_joined(ManpackClientId c) { (void)c; SAY("joined"); }
static void MANPACK_CALL on_left(ManpackClientId c) { (void)c; SAY("left"); }
static void MANPACK_CALL on_moved(ManpackClientId c, ManpackChannelId from, ManpackChannelId to) {
    SAY("moved own=%d %u>%u", c == h->get_own_client(h), from, to);
}
static void MANPACK_CALL on_talking(ManpackClientId c, int32_t on) { SAY("talking own=%d %d", c == h->get_own_client(h), on); }
static void MANPACK_CALL on_data(ManpackClientId c) {
    char text[64];
    if (c == h->get_own_client(h)) return;
    h->get_client_data(h, c, text, sizeof text);
    SAY("data %s", text);
    h->send_message(h, NULL, 0, "ping", 4);
}
static void MANPACK_CALL on_message(ManpackClientId from, const void *data, size_t length) {
    SAY("message %.*s own=%d", (int)length, (const char *)data, from == h->get_own_client(h));
    if (length == 4 && !memcmp(data, "ping", 4)) h->send_message(h, &from, 1, "pong!", 5);
    if (length == 5) {
        /* Everything works: listen, then report what the audio thread saw */
        static const int16_t click[480] = {1000};
        SAY("sound %d", h->play_sound(h, click, 480, 1, 44100, 1.0f));
    }
}
static void MANPACK_CALL on_mic(int16_t *s, size_t n, int32_t *transmit) {
    (void)s;
    if (++mic_blocks == 100) SAY("mic %zu %d", n, *transmit);
}
static void MANPACK_CALL on_voice(ManpackClientId c, int16_t *s, size_t n, uint32_t channels) {
    size_t i;
    (void)c;
    if (++voice_blocks == 100) SAY("voice %zu %u", n, channels);
    for (i = 0; i < n; ++i) s[i * channels + 1] = 0; /* left ear only */
}
static void MANPACK_CALL on_mix(int16_t *s, size_t n, uint32_t channels, uint32_t mask) {
    (void)s;
    if (++mix_blocks == 100) SAY("mix %zu %u %u", n, channels, mask);
}

static const ManpackPlugin plugin = {
    sizeof(ManpackPlugin), MANPACK_API_VERSION, "probe", "Probe", "1.2", "tests", 2, init, on_shutdown, on_connected,
    on_disconnected, on_joined, on_left, on_moved, on_talking, on_data, on_message, on_mic, on_voice, on_mix};

MANPACK_EXPORT const ManpackPlugin *MANPACK_CALL manpack_plugin(const ManpackHost *host) {
    h = host;
    return &plugin;
}
