/*
 * SPDX-License-Identifier: Apache-2.0
 *
 * simfb_ctrl.h -- Portable C11 control-socket protocol (`onix-simfb-ctrl-v1`)
 * and multi-display state machine for dynamic display resizing and external
 * virtual display management.
 *
 * Pure C11 + POSIX; zero Apple frameworks and zero copyleft dependencies.
 */
#ifndef ONIX_SIMFB_CTRL_H
#define ONIX_SIMFB_CTRL_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define SIMFB_CTRL_PROTOCOL     "onix-simfb-ctrl-v1"
#define SIMFB_CTRL_MAX_DISPLAYS 8u
#define SIMFB_CTRL_MIN_DIM      16u
#define SIMFB_CTRL_MAX_DIM      16384u
#define SIMFB_CTRL_MIN_SCALE    0.5
#define SIMFB_CTRL_MAX_SCALE    4.0
#define SIMFB_CTRL_PATH_MAX     512u
#define SIMFB_CTRL_NAME_MAX     64u

typedef enum {
    SIMFB_CMD_UNKNOWN = 0,
    SIMFB_CMD_DISPLAY_RESIZE,
    SIMFB_CMD_DISPLAY_ADD,
    SIMFB_CMD_DISPLAY_REMOVE,
    SIMFB_CMD_DISPLAY_LIST,
    SIMFB_CMD_STATUS,
    SIMFB_CMD_SHUTDOWN
} simfb_ctrl_cmd_t;

typedef struct {
    simfb_ctrl_cmd_t cmd;
    uint32_t display_id;
    bool has_display_id;
    uint32_t width;
    bool has_width;
    uint32_t height;
    bool has_height;
    double scale;
    bool has_scale;
    char ring_path[SIMFB_CTRL_PATH_MAX];
    bool has_ring_path;
} simfb_ctrl_request_t;

typedef struct {
    bool active;
    uint32_t display_id;    /* 0 = main built-in, 1..MAX-1 = external */
    uint32_t sfb_id;        /* CoreSimulator SFBDisplayGetID (display_id + 1) */
    uint32_t display_type;  /* 0 = internal/main, 1 = external */
    uint32_t width;
    uint32_t height;
    double scale;
    uint64_t generation;    /* incremented on every geometry mutation */
    char uid[SIMFB_CTRL_NAME_MAX];
    char name[SIMFB_CTRL_NAME_MAX];
    char ring_path[SIMFB_CTRL_PATH_MAX];
} simfb_display_state_t;

typedef struct {
    void *userdata;
    bool (*on_resize)(const simfb_display_state_t *disp, void *userdata);
    bool (*on_add)(const simfb_display_state_t *disp, void *userdata);
    bool (*on_remove)(const simfb_display_state_t *disp, void *userdata);
    void (*on_shutdown)(void *userdata);
} simfb_ctrl_callbacks_t;

typedef struct {
    simfb_display_state_t displays[SIMFB_CTRL_MAX_DISPLAYS];
    char base_ring_path[SIMFB_CTRL_PATH_MAX];
    uint64_t total_requests;
    uint64_t resize_count;
    uint64_t add_count;
    uint64_t remove_count;
    bool shutdown_requested;
} simfb_ctrl_table_t;

/* Initialize display table with main display 0. */
bool simfb_ctrl_table_init(
    simfb_ctrl_table_t *tbl,
    uint32_t main_width,
    uint32_t main_height,
    double main_scale,
    const char *main_ring_path
);

/* Derive per-display ring path matching x86sim simfb.c naming (<base>-<id>.ring). */
bool simfb_ctrl_derive_ring_path(
    const char *base_ring,
    uint32_t display_id,
    char *out,
    size_t out_cap
);

/* Compute optimal simhid orientation ("landscapeLeft", "portrait", or NULL if square). */
const char *simfb_ctrl_orientation_for_dims(uint32_t width, uint32_t height);

/* Parse one NDJSON request line into `req`. Returns false and populates `err_buf` on error. */
bool simfb_ctrl_parse_ndjson(
    const char *line,
    simfb_ctrl_request_t *req,
    char *err_buf,
    size_t err_cap
);

/* Dispatch a parsed request against `tbl`, invoking callbacks and formatting NDJSON into `resp_buf`. */
bool simfb_ctrl_dispatch(
    simfb_ctrl_table_t *tbl,
    const simfb_ctrl_request_t *req,
    const simfb_ctrl_callbacks_t *cbs,
    char *resp_buf,
    size_t resp_cap
);

/* Parse and dispatch one NDJSON line in one call. Always writes a valid JSON object to `resp_buf`. */
bool simfb_ctrl_handle_line(
    simfb_ctrl_table_t *tbl,
    const char *line,
    const simfb_ctrl_callbacks_t *cbs,
    char *resp_buf,
    size_t resp_cap
);

/* Lookup active display by logical display_id (0..MAX-1). Returns NULL if inactive/invalid. */
const simfb_display_state_t *simfb_ctrl_find_display(
    const simfb_ctrl_table_t *tbl,
    uint32_t display_id
);

/* Count active displays. */
uint32_t simfb_ctrl_active_count(const simfb_ctrl_table_t *tbl);

/* Bind an AF_UNIX SOCK_STREAM control socket at `sock_path` (unlinking stale path). Returns fd or -1. */
int simfb_ctrl_listen_unix(const char *sock_path);

/* Serve a single accepted client fd (one or more NDJSON lines) and close it. */
void simfb_ctrl_serve_client_fd(
    int client_fd,
    simfb_ctrl_table_t *tbl,
    const simfb_ctrl_callbacks_t *cbs
);

#ifdef __cplusplus
}
#endif

#endif /* ONIX_SIMFB_CTRL_H */
