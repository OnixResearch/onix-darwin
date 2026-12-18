/*
 * onix_direct_demo_app.c
 *
 * SPDX-License-Identifier: Apache-2.0
 *
 * Layer B.2 Milestone 3: Clean-Room Zero-SDK Interactive arm64 iOS Simulator
 * Demo App (`onix-direct-demo-app`).
 *
 * Compiles on pure Linux with ZERO Apple SDK headers using:
 *   clang --target=arm64-apple-ios17.0-simulator -std=c11 -Wall -Wextra -Werror \
 *         -O2 -nostdlibinc -fno-stack-protector -I<interpose> -c onix_direct_demo_app.c
 *   ld64.lld -arch arm64 -platform_version ios-simulator 17.0 17.0 -e _main \
 *         -o onix-direct-demo-app onix_direct_demo_app.o libonix_direct_surface.dylib libSystem.B.tbd
 *
 * Draws a crisp animated BGRA8888 UI card via `onix_shim_present_bgra` and
 * reacts in real time to incoming `INPUT_EVENT`s (`POINTER`, `TOUCH`, `KEY`,
 * `RESIZE`, `QUIT`) via `onix_shim_poll_input`.
 */

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include "onix_direct_surface_shim.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#if defined(__APPLE__) && !defined(ONIX_SHIM_ZERO_SDK)
#if defined(__has_include)
#if !__has_include(<stdlib.h>)
#define ONIX_SHIM_ZERO_SDK 1
#endif
#endif
#endif

#if defined(__APPLE__) && defined(ONIX_SHIM_ZERO_SDK)

typedef __PTRDIFF_TYPE__ ssize_t;

extern void *malloc(size_t size);
extern void free(void *ptr);
extern void *memset(void *b, int c, size_t len);
extern char *getenv(const char *name);
extern size_t strlen(const char *s);
extern int strcmp(const char *s1, const char *s2);
extern int snprintf(char *str, size_t size, const char *format, ...);
extern unsigned long strtoul(const char *str, char **endptr, int base);
extern ssize_t write(int fd, const void *buf, size_t count);
extern int usleep(uint32_t usec);

#else

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#endif

/* ---------- Bounded Configuration Limits ---------- */

#define DEMO_MIN_DIM         64u
#define DEMO_MAX_DIM         4096u
#define DEMO_DEFAULT_W       430u
#define DEMO_DEFAULT_H       932u
#define DEMO_DEFAULT_FPS     30u
#define DEMO_MAX_FPS         120u
#define DEMO_DEFAULT_FRAMES  180u
#define DEMO_MAX_RIPPLES     8u

typedef struct {
    bool     active;
    int32_t  cx;
    int32_t  cy;
    uint32_t age;
    uint32_t max_age;
    uint8_t  r;
    uint8_t  g;
    uint8_t  b;
} demo_ripple_t;

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t frame;
    uint32_t max_frames;
    uint32_t fps;
    uint64_t events_total;
    uint32_t palette_idx;
    uint32_t last_keycode;
    double   cursor_nx;
    double   cursor_ny;
    bool     cursor_seen;
    bool     pointer_down;
    bool     quit_requested;
    uint32_t flash_frames;
    demo_ripple_t ripples[DEMO_MAX_RIPPLES];
    uint32_t next_ripple;
} demo_state_t;

/* ---------- Minimal Clean-Room 5x7 Pixel Font (A-Z, 0-9, punctuation) ---------- */

typedef struct {
    char    ch;
    uint8_t rows[7];
} glyph_5x7_t;

static const glyph_5x7_t k_font[] = {
    {' ', {0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00}},
    {'-', {0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00}},
    {'.', {0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C}},
    {':', {0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00}},
    {'/', {0x01, 0x02, 0x04, 0x04, 0x08, 0x10, 0x00}},
    {'0', {0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E}},
    {'1', {0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E}},
    {'2', {0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F}},
    {'3', {0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E}},
    {'4', {0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02}},
    {'5', {0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E}},
    {'6', {0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E}},
    {'7', {0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08}},
    {'8', {0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E}},
    {'9', {0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C}},
    {'A', {0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11}},
    {'B', {0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E}},
    {'C', {0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E}},
    {'D', {0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C}},
    {'E', {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F}},
    {'F', {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10}},
    {'G', {0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F}},
    {'H', {0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11}},
    {'I', {0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E}},
    {'J', {0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C}},
    {'K', {0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11}},
    {'L', {0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F}},
    {'M', {0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11}},
    {'N', {0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11}},
    {'O', {0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E}},
    {'P', {0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10}},
    {'Q', {0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D}},
    {'R', {0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11}},
    {'S', {0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E}},
    {'T', {0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04}},
    {'U', {0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E}},
    {'V', {0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04}},
    {'W', {0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11}},
    {'X', {0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11}},
    {'Y', {0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04}},
    {'Z', {0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F}},
};

static const uint8_t *lookup_glyph(char c) {
    if (c >= 'a' && c <= 'z') {
        c = (char)(c - 'a' + 'A');
    }
    size_t n = sizeof(k_font) / sizeof(k_font[0]);
    for (size_t i = 0; i < n; i++) {
        if (k_font[i].ch == c) {
            return k_font[i].rows;
        }
    }
    return k_font[0].rows;
}

/* ---------- Pixel Drawing Helpers (BGRA8888) ---------- */

static inline uint8_t clamp_u8(int32_t v) {
    if (v < 0) return 0u;
    if (v > 255) return 255u;
    return (uint8_t)v;
}

static inline void blend_pixel(
    uint8_t *fb,
    uint32_t w,
    uint32_t h,
    int32_t x,
    int32_t y,
    uint8_t r,
    uint8_t g,
    uint8_t b,
    uint8_t alpha
) {
    if (x < 0 || y < 0 || (uint32_t)x >= w || (uint32_t)y >= h) {
        return;
    }
    uint8_t *p = fb + ((size_t)y * (size_t)w + (size_t)x) * 4u;
    if (alpha == 255u) {
        p[0] = b;
        p[1] = g;
        p[2] = r;
        p[3] = 255u;
        return;
    }
    uint32_t inv = 255u - (uint32_t)alpha;
    p[0] = (uint8_t)(((uint32_t)b * alpha + (uint32_t)p[0] * inv) / 255u);
    p[1] = (uint8_t)(((uint32_t)g * alpha + (uint32_t)p[1] * inv) / 255u);
    p[2] = (uint8_t)(((uint32_t)r * alpha + (uint32_t)p[2] * inv) / 255u);
    p[3] = 255u;
}

static void fill_rect(
    uint8_t *fb,
    uint32_t w,
    uint32_t h,
    int32_t x0,
    int32_t y0,
    int32_t rw,
    int32_t rh,
    uint8_t r,
    uint8_t g,
    uint8_t b,
    uint8_t alpha
) {
    if (rw <= 0 || rh <= 0) return;
    int32_t x1 = x0 + rw;
    int32_t y1 = y0 + rh;
    if (x0 < 0) x0 = 0;
    if (y0 < 0) y0 = 0;
    if (x1 > (int32_t)w) x1 = (int32_t)w;
    if (y1 > (int32_t)h) y1 = (int32_t)h;
    for (int32_t y = y0; y < y1; y++) {
        for (int32_t x = x0; x < x1; x++) {
            blend_pixel(fb, w, h, x, y, r, g, b, alpha);
        }
    }
}

static void fill_circle(
    uint8_t *fb,
    uint32_t w,
    uint32_t h,
    int32_t cx,
    int32_t cy,
    int32_t radius,
    uint8_t r,
    uint8_t g,
    uint8_t b,
    uint8_t alpha
) {
    if (radius <= 0) return;
    int32_t r2 = radius * radius;
    for (int32_t dy = -radius; dy <= radius; dy++) {
        for (int32_t dx = -radius; dx <= radius; dx++) {
            if (dx * dx + dy * dy <= r2) {
                blend_pixel(fb, w, h, cx + dx, cy + dy, r, g, b, alpha);
            }
        }
    }
}

static void draw_ring(
    uint8_t *fb,
    uint32_t w,
    uint32_t h,
    int32_t cx,
    int32_t cy,
    int32_t radius,
    int32_t thickness,
    uint8_t r,
    uint8_t g,
    uint8_t b,
    uint8_t alpha
) {
    if (radius <= 0 || thickness <= 0) return;
    int32_t outer = radius + thickness;
    int32_t inner = (radius > thickness) ? (radius - thickness) : 0;
    int32_t outer2 = outer * outer;
    int32_t inner2 = inner * inner;
    for (int32_t dy = -outer; dy <= outer; dy++) {
        for (int32_t dx = -outer; dx <= outer; dx++) {
            int32_t d2 = dx * dx + dy * dy;
            if (d2 >= inner2 && d2 <= outer2) {
                blend_pixel(fb, w, h, cx + dx, cy + dy, r, g, b, alpha);
            }
        }
    }
}

static void draw_text(
    uint8_t *fb,
    uint32_t w,
    uint32_t h,
    int32_t x,
    int32_t y,
    int32_t scale,
    const char *text,
    uint8_t r,
    uint8_t g,
    uint8_t b
) {
    if (!text || scale <= 0) return;
    int32_t pen_x = x;
    for (size_t i = 0; text[i] != '\0'; i++) {
        const uint8_t *rows = lookup_glyph(text[i]);
        for (int32_t ry = 0; ry < 7; ry++) {
            uint8_t bits = rows[ry];
            for (int32_t rx = 0; rx < 5; rx++) {
                if ((bits & (1u << (4 - rx))) != 0u) {
                    fill_rect(
                        fb, w, h,
                        pen_x + rx * scale,
                        y + ry * scale,
                        scale, scale,
                        r, g, b, 255u
                    );
                }
            }
        }
        pen_x += 6 * scale;
    }
}

static void get_accent_rgb(uint32_t palette_idx, uint32_t frame, uint8_t *out_r, uint8_t *out_g, uint8_t *out_b) {
    static const uint8_t k_palettes[4][3] = {
        { 94u, 200u, 255u }, /* Onix Cyan */
        { 110u, 231u, 183u }, /* Emerald */
        { 192u, 132u, 252u }, /* Violet */
        { 251u, 191u, 36u }, /* Amber */
    };
    uint32_t idx = palette_idx & 3u;
    int32_t pulse = (int32_t)((frame * 5u) % 48u);
    if (pulse > 24) pulse = 48 - pulse;
    int32_t delta = pulse - 12;
    *out_r = clamp_u8((int32_t)k_palettes[idx][0] + delta);
    *out_g = clamp_u8((int32_t)k_palettes[idx][1] + delta);
    *out_b = clamp_u8((int32_t)k_palettes[idx][2] + delta);
}

static void render_demo_frame(uint8_t *fb, const demo_state_t *st) {
    uint32_t w = st->width;
    uint32_t h = st->height;
    uint8_t ar = 94u, ag = 200u, ab = 255u;
    get_accent_rgb(st->palette_idx, st->frame, &ar, &ag, &ab);

    /* 1. Animated slate-to-indigo backdrop gradient */
    uint32_t wave = (st->frame * 3u) % 64u;
    int32_t glow = (wave > 32u) ? (int32_t)(64u - wave) : (int32_t)wave;
    for (uint32_t y = 0; y < h; y++) {
        uint8_t *row = fb + (size_t)y * (size_t)w * 4u;
        int32_t gy = (int32_t)((y * 28u) / (h > 1u ? h : 1u));
        for (uint32_t x = 0; x < w; x++) {
            int32_t gx = (int32_t)((x * 18u) / (w > 1u ? w : 1u));
            int32_t shimmer = ((int32_t)((x + y + st->frame * 4u) & 63u) > 32) ? 3 : 0;
            uint8_t br = clamp_u8(16 + (gy / 2) + (glow / 5) + shimmer);
            uint8_t bg = clamp_u8(20 + gy + (gx / 3) + (glow / 4));
            uint8_t bb = clamp_u8(36 + gy + gx + (glow / 3));
            size_t off = (size_t)x * 4u;
            row[off + 0] = bb;
            row[off + 1] = bg;
            row[off + 2] = br;
            row[off + 3] = 255u;
        }
    }

    /* 2. Centered elevated UI card with drop shadow & crisp accent border */
    int32_t margin_x = (int32_t)(w / 14u);
    int32_t margin_y = (int32_t)(h / 10u);
    if (margin_x < 12) margin_x = 12;
    if (margin_y < 16) margin_y = 16;
    int32_t card_x = margin_x;
    int32_t card_y = margin_y;
    int32_t card_w = (int32_t)w - 2 * margin_x;
    int32_t card_h = (int32_t)h - 2 * margin_y;

    if (card_w > 32 && card_h > 48) {
        /* Soft drop shadow */
        fill_rect(fb, w, h, card_x + 6, card_y + 8, card_w, card_h, 4u, 6u, 14u, 150u);
        /* Card body */
        uint8_t card_r = st->flash_frames > 0 ? 38u : 26u;
        uint8_t card_g = st->flash_frames > 0 ? 46u : 32u;
        uint8_t card_b = st->flash_frames > 0 ? 72u : 52u;
        fill_rect(fb, w, h, card_x, card_y, card_w, card_h, card_r, card_g, card_b, 240u);

        /* Crisp 2px accent border */
        fill_rect(fb, w, h, card_x, card_y, card_w, 2, ar, ag, ab, 255u);
        fill_rect(fb, w, h, card_x, card_y + card_h - 2, card_w, 2, ar, ag, ab, 255u);
        fill_rect(fb, w, h, card_x, card_y, 2, card_h, ar, ag, ab, 255u);
        fill_rect(fb, w, h, card_x + card_w - 2, card_y, 2, card_h, ar, ag, ab, 255u);

        /* Header bar */
        int32_t hdr_h = (card_h >= 240) ? 44 : 28;
        fill_rect(fb, w, h, card_x + 2, card_y + 2, card_w - 4, hdr_h, 34u, 42u, 68u, 255u);
        fill_rect(fb, w, h, card_x + 2, card_y + 2 + hdr_h, card_w - 4, 1, ar, ag, ab, 140u);

        /* Status dots */
        int32_t dot_y = card_y + 2 + hdr_h / 2;
        int32_t dot_r = (hdr_h >= 40) ? 5 : 3;
        fill_circle(fb, w, h, card_x + 18, dot_y, dot_r, 248u, 113u, 113u, 255u);
        fill_circle(fb, w, h, card_x + 34, dot_y, dot_r, 251u, 191u, 36u, 255u);
        fill_circle(fb, w, h, card_x + 50, dot_y, dot_r, 74u, 222u, 128u, 255u);

        /* Live heartbeat dot on right side of header */
        uint8_t hb_alpha = ((st->frame / 8u) & 1u) ? 255u : 110u;
        fill_circle(fb, w, h, card_x + card_w - 20, dot_y, dot_r, ar, ag, ab, hb_alpha);

        /* Typography scaled cleanly to card width */
        int32_t scale = (card_w >= 340) ? 3 : ((card_w >= 210) ? 2 : 1);
        int32_t pad_x = card_x + 18;
        int32_t cur_y = card_y + hdr_h + 22;

        draw_text(fb, w, h, pad_x, cur_y, scale, "ONIX DIRECT", 242u, 246u, 255u);
        cur_y += 9 * scale + 6;
        draw_text(fb, w, h, pad_x, cur_y, scale, "ARM64 IOS SIM", ar, ag, ab);
        cur_y += 9 * scale + 12;

        int32_t sub_scale = (scale > 1) ? (scale - 1) : 1;
        draw_text(fb, w, h, pad_x, cur_y, sub_scale, "ZERO SPRINGBOARD", 180u, 194u, 224u);
        cur_y += 9 * sub_scale + 16;

        char line_buf[64];
        snprintf(line_buf, sizeof(line_buf), "FRAME: %u", st->frame);
        draw_text(fb, w, h, pad_x, cur_y, sub_scale, line_buf, 226u, 232u, 248u);
        cur_y += 9 * sub_scale + 8;

        snprintf(line_buf, sizeof(line_buf), "EVENTS: %llu", (unsigned long long)st->events_total);
        draw_text(fb, w, h, pad_x, cur_y, sub_scale, line_buf, 226u, 232u, 248u);
        cur_y += 9 * sub_scale + 8;

        snprintf(line_buf, sizeof(line_buf), "SIZE: %uX%u", w, h);
        draw_text(fb, w, h, pad_x, cur_y, sub_scale, line_buf, 165u, 180u, 210u);
        cur_y += 9 * sub_scale + 8;

        if (st->last_keycode != 0u) {
            snprintf(line_buf, sizeof(line_buf), "KEY: %u", st->last_keycode);
            draw_text(fb, w, h, pad_x, cur_y, sub_scale, line_buf, ar, ag, ab);
        }

        /* Animated progress sweep bar near bottom of card */
        int32_t bar_h = 10;
        int32_t bar_w = card_w - 36;
        int32_t bar_x = card_x + 18;
        int32_t bar_y = card_y + card_h - 26;
        if (bar_w > 16 && bar_y > cur_y + 12) {
            fill_rect(fb, w, h, bar_x, bar_y, bar_w, bar_h, 16u, 20u, 34u, 255u);
            int32_t fill_w = (int32_t)(((uint64_t)bar_w * (uint64_t)((st->frame * 7u) % 100u)) / 100u);
            if (fill_w < 8) fill_w = 8;
            fill_rect(fb, w, h, bar_x, bar_y, fill_w, bar_h, ar, ag, ab, 255u);
        }
    }

    /* 3. Interactive pointer / touch cursor reticle & expanding click ripples */
    if (st->cursor_seen) {
        int32_t cx = (int32_t)(st->cursor_nx * (double)w);
        int32_t cy = (int32_t)(st->cursor_ny * (double)h);
        uint8_t cr = st->pointer_down ? 255u : ar;
        uint8_t cg = st->pointer_down ? 255u : ag;
        uint8_t cb = st->pointer_down ? 255u : ab;
        fill_circle(fb, w, h, cx, cy, st->pointer_down ? 8 : 5, cr, cg, cb, 230u);
        draw_ring(fb, w, h, cx, cy, st->pointer_down ? 16 : 11, 2, ar, ag, ab, 180u);
    }

    for (uint32_t i = 0; i < DEMO_MAX_RIPPLES; i++) {
        const demo_ripple_t *rp = &st->ripples[i];
        if (!rp->active || rp->age >= rp->max_age) continue;
        int32_t rad = 8 + (int32_t)(rp->age * 3u);
        uint8_t alpha = (uint8_t)(((rp->max_age - rp->age) * 220u) / rp->max_age);
        draw_ring(fb, w, h, rp->cx, rp->cy, rad, 2, rp->r, rp->g, rp->b, alpha);
    }
}

static void spawn_ripple(demo_state_t *st, int32_t cx, int32_t cy) {
    uint8_t ar = 94u, ag = 200u, ab = 255u;
    get_accent_rgb(st->palette_idx, st->frame, &ar, &ag, &ab);
    demo_ripple_t *rp = &st->ripples[st->next_ripple % DEMO_MAX_RIPPLES];
    st->next_ripple++;
    rp->active = true;
    rp->cx = cx;
    rp->cy = cy;
    rp->age = 0;
    rp->max_age = 24u;
    rp->r = ar;
    rp->g = ag;
    rp->b = ab;
}

static uint32_t clamp_u32(uint32_t v, uint32_t lo, uint32_t hi) {
    if (v < lo) return lo;
    if (v > hi) return hi;
    return v;
}

static uint32_t parse_u32_or(const char *s, uint32_t fallback) {
    if (!s || !s[0]) return fallback;
    char *end = NULL;
    unsigned long v = strtoul(s, &end, 10);
    if (end == s) return fallback;
    return (uint32_t)v;
}

static void write_all(int fd, const char *buf, size_t len) {
    if (!buf || len == 0u) return;
    size_t sent = 0u;
    while (sent < len) {
        ssize_t n = write(fd, buf + sent, len - sent);
        if (n <= 0) {
            break;
        }
        sent += (size_t)n;
    }
}

static void write_str(int fd, const char *s) {
    if (!s) return;
    write_all(fd, s, strlen(s));
}

int main(int argc, char **argv) {
    demo_state_t st;
    memset(&st, 0, sizeof(st));

    const char *sock_path = getenv(ONIX_SHIM_ENV_SOCK);
    st.width = clamp_u32(parse_u32_or(getenv(ONIX_SHIM_ENV_WIDTH), DEMO_DEFAULT_W), DEMO_MIN_DIM, DEMO_MAX_DIM);
    st.height = clamp_u32(parse_u32_or(getenv(ONIX_SHIM_ENV_HEIGHT), DEMO_DEFAULT_H), DEMO_MIN_DIM, DEMO_MAX_DIM);
    st.fps = clamp_u32(parse_u32_or(getenv("ONIX_DEMO_FPS"), DEMO_DEFAULT_FPS), 1u, DEMO_MAX_FPS);
    st.max_frames = parse_u32_or(getenv("ONIX_DEMO_FRAMES"), DEMO_DEFAULT_FRAMES);

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--sock") == 0 && i + 1 < argc) {
            sock_path = argv[++i];
        } else if (strcmp(argv[i], "--width") == 0 && i + 1 < argc) {
            st.width = clamp_u32(parse_u32_or(argv[++i], st.width), DEMO_MIN_DIM, DEMO_MAX_DIM);
        } else if (strcmp(argv[i], "--height") == 0 && i + 1 < argc) {
            st.height = clamp_u32(parse_u32_or(argv[++i], st.height), DEMO_MIN_DIM, DEMO_MAX_DIM);
        } else if (strcmp(argv[i], "--frames") == 0 && i + 1 < argc) {
            st.max_frames = parse_u32_or(argv[++i], st.max_frames);
        } else if (strcmp(argv[i], "--fps") == 0 && i + 1 < argc) {
            st.fps = clamp_u32(parse_u32_or(argv[++i], st.fps), 1u, DEMO_MAX_FPS);
        }
    }

    onix_shim_stats_t init_stats;
    memset(&init_stats, 0, sizeof(init_stats));
    if (onix_shim_get_stats(&init_stats) != ONIX_SHIM_OK || !init_stats.connected) {
        if (onix_shim_init(sock_path, st.width, st.height) != ONIX_SHIM_OK) {
            write_str(2, "onix-direct-demo-app: failed to initialize onix_direct_surface shim\n");
            return 2;
        }
    } else if (init_stats.width != st.width || init_stats.height != st.height) {
        if (onix_shim_resize(st.width, st.height) != ONIX_SHIM_OK) {
            st.width = clamp_u32(init_stats.width, DEMO_MIN_DIM, DEMO_MAX_DIM);
            st.height = clamp_u32(init_stats.height, DEMO_MIN_DIM, DEMO_MAX_DIM);
        }
    }

    size_t fb_bytes = (size_t)st.width * (size_t)st.height * 4u;
    uint8_t *fb = (uint8_t *)malloc(fb_bytes);
    if (!fb) {
        (void)onix_shim_shutdown();
        write_str(2, "onix-direct-demo-app: out of memory allocating BGRA framebuffer\n");
        return 3;
    }

    uint32_t frame_us = 1000000u / st.fps;
    while (!st.quit_requested && (st.max_frames == 0u || st.frame < st.max_frames)) {
        onix_input_event_t ev;
        while (onix_shim_poll_input(&ev, 0) == 1) {
            st.events_total++;
            if (ev.kind == ONIX_INPUT_QUIT) {
                st.quit_requested = true;
                break;
            } else if (ev.kind == ONIX_INPUT_POINTER || ev.kind == ONIX_INPUT_TOUCH) {
                st.cursor_seen = true;
                st.cursor_nx = (ev.x < 0.0) ? 0.0 : ((ev.x > 1.0) ? 1.0 : ev.x);
                st.cursor_ny = (ev.y < 0.0) ? 0.0 : ((ev.y > 1.0) ? 1.0 : ev.y);
                if (ev.phase == ONIX_INPUT_PHASE_DOWN) {
                    st.pointer_down = true;
                    st.flash_frames = 6u;
                    spawn_ripple(
                        &st,
                        (int32_t)(st.cursor_nx * (double)st.width),
                        (int32_t)(st.cursor_ny * (double)st.height)
                    );
                } else if (ev.phase == ONIX_INPUT_PHASE_UP || ev.phase == ONIX_INPUT_PHASE_CANCEL) {
                    st.pointer_down = false;
                }
            } else if (ev.kind == ONIX_INPUT_KEY) {
                if (ev.phase == ONIX_INPUT_PHASE_DOWN) {
                    st.last_keycode = ev.keycode;
                    st.palette_idx = (st.palette_idx + 1u) & 3u;
                    st.flash_frames = 8u;
                    spawn_ripple(&st, (int32_t)(st.width / 2u), (int32_t)(st.height / 2u));
                    if (ev.keycode == 1u) {
                        st.quit_requested = true;
                        break;
                    }
                }
            } else if (ev.kind == ONIX_INPUT_RESIZE && ev.width > 0u && ev.height > 0u) {
                uint32_t nw = clamp_u32(ev.width, DEMO_MIN_DIM, DEMO_MAX_DIM);
                uint32_t nh = clamp_u32(ev.height, DEMO_MIN_DIM, DEMO_MAX_DIM);
                if (nw != st.width || nh != st.height) {
                    size_t new_bytes = (size_t)nw * (size_t)nh * 4u;
                    uint8_t *new_fb = (uint8_t *)malloc(new_bytes);
                    if (new_fb && onix_shim_resize(nw, nh) == ONIX_SHIM_OK) {
                        free(fb);
                        fb = new_fb;
                        st.width = nw;
                        st.height = nh;
                    } else if (new_fb) {
                        free(new_fb);
                    }
                }
            }
        }

        if (st.quit_requested) {
            break;
        }

        render_demo_frame(fb, &st);
        if (onix_shim_present_bgra(fb, st.width, st.height, st.width * 4u) != ONIX_SHIM_OK) {
            break;
        }
        st.frame++;
        if (st.flash_frames > 0u) {
            st.flash_frames--;
        }
        for (uint32_t i = 0; i < DEMO_MAX_RIPPLES; i++) {
            if (st.ripples[i].active) {
                st.ripples[i].age++;
                if (st.ripples[i].age >= st.ripples[i].max_age) {
                    st.ripples[i].active = false;
                }
            }
        }

        if (st.max_frames == 0u || st.frame < st.max_frames) {
            (void)usleep(frame_us);
        }
    }

    (void)onix_shim_shutdown();
    free(fb);

    char summary[256];
    int sn = snprintf(
        summary, sizeof(summary),
        "{\"ok\":true,\"app\":\"onix-direct-demo-app\",\"frames\":%u,\"events\":%llu,\"width\":%u,\"height\":%u}\n",
        st.frame, (unsigned long long)st.events_total, st.width, st.height
    );
    if (sn > 0) {
        size_t slen = (size_t)sn < sizeof(summary) ? (size_t)sn : (sizeof(summary) - 1u);
        write_all(1, summary, slen);
    }
    return 0;
}
