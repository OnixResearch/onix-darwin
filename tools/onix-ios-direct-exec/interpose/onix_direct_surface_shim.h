/*
 * onix_direct_surface_shim.h
 *
 * SPDX-License-Identifier: Apache-2.0
 *
 * Layer B.2 Milestone 3: Zero-SpringBoard GUI Interpose Shim
 * (`libonix_direct_surface.dylib` / `libonix_direct_surface_hosttest.so`).
 *
 * Clean-room C11 public ABI & `onix-direct-surface-v1` protocol constants.
 * Strictly Apache-2.0, ZERO Apple SDK headers, ZERO Nix store references to
 * x86sim or qemu-vphone, ZERO proprietary Apple binaries.
 */

#ifndef ONIX_DIRECT_SURFACE_SHIM_H
#define ONIX_DIRECT_SURFACE_SHIM_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(__GNUC__) || defined(__clang__)
#define ONIX_SHIM_API __attribute__((visibility("default")))
#else
#define ONIX_SHIM_API
#endif

/* ---------- ABI & Protocol Constants ---------- */

#define ONIX_SHIM_ABI_VERSION           1u
#define ONIX_DIRECT_SURFACE_PROTOCOL    "onix-direct-surface-v1"

#define ONIX_SHIM_ENV_SOCK              "ONIX_DIRECT_SURFACE_SOCK"
#define ONIX_SHIM_ENV_WIDTH             "ONIX_DIRECT_SURFACE_W"
#define ONIX_SHIM_ENV_HEIGHT            "ONIX_DIRECT_SURFACE_H"
#define ONIX_SHIM_ENV_NO_AUTO_INIT      "ONIX_DIRECT_SURFACE_NO_AUTO_INIT"
#define ONIX_SHIM_ENV_VERBOSE           "ONIX_DIRECT_SURFACE_VERBOSE"

#define ONIX_SHIM_DEFAULT_WIDTH         430u
#define ONIX_SHIM_DEFAULT_HEIGHT        932u
#define ONIX_SHIM_MAX_DIMENSION         16384u
#define ONIX_SHIM_MAX_SURFACE_BYTES     (128u * 1024u * 1024u)
#define ONIX_SHIM_INPUT_QUEUE_CAP       256u

/* ---------- Error Codes ---------- */

#define ONIX_SHIM_OK                    0
#define ONIX_SHIM_ERR_INVALID          -1
#define ONIX_SHIM_ERR_NOT_INIT         -2
#define ONIX_SHIM_ERR_CONNECT          -3
#define ONIX_SHIM_ERR_PROTOCOL         -4
#define ONIX_SHIM_ERR_MMAP             -5
#define ONIX_SHIM_ERR_IO               -6

/* ---------- Input Event Ring Queue Types (UIEvent Injection) ---------- */

typedef enum {
    ONIX_INPUT_NONE    = 0,
    ONIX_INPUT_POINTER = 1,
    ONIX_INPUT_KEY     = 2,
    ONIX_INPUT_TOUCH   = 3,
    ONIX_INPUT_RESIZE  = 4,
    ONIX_INPUT_QUIT    = 5,
    ONIX_INPUT_UNKNOWN = 6
} onix_input_kind_t;

typedef enum {
    ONIX_INPUT_PHASE_NONE   = 0,
    ONIX_INPUT_PHASE_DOWN   = 1,
    ONIX_INPUT_PHASE_MOVE   = 2,
    ONIX_INPUT_PHASE_UP     = 3,
    ONIX_INPUT_PHASE_CANCEL = 4,
    ONIX_INPUT_PHASE_SCROLL = 5
} onix_input_phase_t;

typedef struct {
    onix_input_kind_t  kind;
    onix_input_phase_t phase;
    double             x;
    double             y;
    uint32_t           buttons;
    uint32_t           keycode;
    uint32_t           modifiers;
    uint32_t           width;
    uint32_t           height;
    uint32_t           touch_id;
    uint64_t           timestamp_ns;
    char               raw_type[32];
    char               text[32];
    char               raw_json[512];
} onix_input_event_t;

typedef struct {
    uint32_t abi_version;
    uint32_t surface_id;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint64_t frames_committed;
    uint64_t resizes_completed;
    uint64_t input_events_received;
    uint64_t input_events_dropped;
    uint32_t connected;
    uint32_t apple_interpose_active;
} onix_shim_stats_t;

/* ---------- Public C11 Shim API ---------- */

/*
 * Connect to `onix-ios-direct-surface` at `sock_path` (or ONIX_DIRECT_SURFACE_SOCK
 * when NULL) and allocate a shared BGRA8888 memfd backing store via CREATE_SURFACE
 * + SCM_RIGHTS. Width/height fall back to ONIX_DIRECT_SURFACE_W/H (or 430x932)
 * when passed as 0.
 *
 * Returns ONIX_SHIM_OK (0) on success or a negative ONIX_SHIM_ERR_* code.
 */
ONIX_SHIM_API int onix_shim_init(const char *sock_path, uint32_t width, uint32_t height);

/*
 * Copy BGRA8888 pixel data into the active memfd surface and emit COMMIT_SURFACE.
 * If width/height differ from the current surface dimensions, automatically performs
 * RESIZE_SURFACE first. `src_stride` may be 0 to indicate tightly packed `width * 4`.
 *
 * Returns ONIX_SHIM_OK (0) on success or a negative ONIX_SHIM_ERR_* code.
 */
ONIX_SHIM_API int onix_shim_present_bgra(
    const uint8_t *bgra_pixels,
    uint32_t width,
    uint32_t height,
    uint32_t src_stride
);

/*
 * Reallocate the shared memfd backing store to `new_width x new_height` via
 * RESIZE_SURFACE + SCM_RIGHTS and atomically swap the local mapping.
 *
 * Returns ONIX_SHIM_OK (0) on success or a negative ONIX_SHIM_ERR_* code.
 */
ONIX_SHIM_API int onix_shim_resize(uint32_t new_width, uint32_t new_height);

/*
 * Pop the next relayed input event (POINTER / KEY / TOUCH / RESIZE / QUIT) from
 * the thread-safe ring queue, optionally polling the surface socket for up to
 * `timeout_ms` milliseconds when the queue is empty.
 *
 * Returns:
 *   1  : an event was written into `*out_event`
 *   0  : no event available within `timeout_ms`
 *  <0  : error (invalid output pointer or shim not initialized)
 */
ONIX_SHIM_API int onix_shim_poll_input(onix_input_event_t *out_event, int timeout_ms);

/*
 * Destroy the active surface (DESTROY_SURFACE), unmap the memfd, close the socket,
 * and reset shim state cleanly. Safe to call multiple times.
 */
ONIX_SHIM_API int onix_shim_shutdown(void);

/*
 * Query current shim connection, geometry, and frame/input counters.
 */
ONIX_SHIM_API int onix_shim_get_stats(onix_shim_stats_t *out_stats);

#ifdef __cplusplus
}
#endif

#endif /* ONIX_DIRECT_SURFACE_SHIM_H */
