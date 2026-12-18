/*
 * SPDX-License-Identifier: Apache-2.0
 *
 * simfb_ctrl.c -- Portable C11 control-socket protocol (`onix-simfb-ctrl-v1`)
 * and multi-display state machine for dynamic display resizing and external
 * virtual display management.
 *
 * Build as library object:
 *   gcc -std=c11 -Wall -Wextra -Werror -c simfb_ctrl.c
 *
 * Build & run standalone self-tests:
 *   gcc -std=c11 -Wall -Wextra -Werror -DSIMFB_CTRL_SELFTEST simfb_ctrl.c -lpthread -o simfb_ctrl_test
 *   ./simfb_ctrl_test
 */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif

#include "simfb_ctrl.h"

#include <ctype.h>
#include <errno.h>
#include <math.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

/* ---------- Safe string formatting helpers ---------- */

typedef struct {
    char *buf;
    size_t cap;
    size_t len;
    bool overflow;
} strbuf_t;

static void sb_init(strbuf_t *sb, char *buf, size_t cap) {
    sb->buf = buf;
    sb->cap = cap;
    sb->len = 0;
    sb->overflow = false;
    if (cap > 0) {
        buf[0] = '\0';
    }
}

static void sb_append_ch(strbuf_t *sb, char c) {
    if (sb->cap == 0) {
        sb->overflow = true;
        return;
    }
    if (sb->len + 1 < sb->cap) {
        sb->buf[sb->len++] = c;
        sb->buf[sb->len] = '\0';
    } else {
        sb->overflow = true;
    }
}

static void sb_append_raw(strbuf_t *sb, const char *s) {
    if (!s) return;
    while (*s) {
        sb_append_ch(sb, *s++);
    }
}

static void sb_append_fmt(strbuf_t *sb, const char *fmt, ...) {
    if (sb->cap == 0 || sb->len + 1 >= sb->cap) {
        sb->overflow = true;
        return;
    }
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(sb->buf + sb->len, sb->cap - sb->len, fmt, ap);
    va_end(ap);
    if (n < 0) {
        sb->overflow = true;
        return;
    }
    if ((size_t)n >= sb->cap - sb->len) {
        sb->len = sb->cap - 1;
        sb->buf[sb->len] = '\0';
        sb->overflow = true;
    } else {
        sb->len += (size_t)n;
    }
}

static void sb_append_json_str(strbuf_t *sb, const char *s) {
    sb_append_ch(sb, '"');
    if (s) {
        for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
            unsigned char ch = *p;
            switch (ch) {
                case '"':  sb_append_raw(sb, "\\\""); break;
                case '\\': sb_append_raw(sb, "\\\\"); break;
                case '\b': sb_append_raw(sb, "\\b"); break;
                case '\f': sb_append_raw(sb, "\\f"); break;
                case '\n': sb_append_raw(sb, "\\n"); break;
                case '\r': sb_append_raw(sb, "\\r"); break;
                case '\t': sb_append_raw(sb, "\\t"); break;
                default:
                    if (ch < 0x20) {
                        sb_append_fmt(sb, "\\u%04x", (unsigned int)ch);
                    } else {
                        sb_append_ch(sb, (char)ch);
                    }
                    break;
            }
        }
    }
    sb_append_ch(sb, '"');
}

static void format_error_json(char *resp_buf, size_t resp_cap, const char *cmd_name, const char *msg) {
    strbuf_t sb;
    sb_init(&sb, resp_buf, resp_cap);
    sb_append_raw(&sb, "{\"ok\":false,\"protocol\":");
    sb_append_json_str(&sb, SIMFB_CTRL_PROTOCOL);
    if (cmd_name && *cmd_name) {
        sb_append_raw(&sb, ",\"cmd\":");
        sb_append_json_str(&sb, cmd_name);
    }
    sb_append_raw(&sb, ",\"error\":");
    sb_append_json_str(&sb, msg ? msg : "invalid request");
    sb_append_ch(&sb, '}');
}

static void append_display_json(strbuf_t *sb, const simfb_display_state_t *d) {
    const char *orient = simfb_ctrl_orientation_for_dims(d->width, d->height);
    sb_append_fmt(
        sb,
        "{\"display_id\":%u,\"sfb_id\":%u,\"type\":%u,\"width\":%u,\"height\":%u,\"scale\":%.3f,\"generation\":%llu,\"uid\":",
        d->display_id,
        d->sfb_id,
        d->display_type,
        d->width,
        d->height,
        d->scale,
        (unsigned long long)d->generation
    );
    sb_append_json_str(sb, d->uid);
    sb_append_raw(sb, ",\"name\":");
    sb_append_json_str(sb, d->name);
    sb_append_raw(sb, ",\"ring_path\":");
    sb_append_json_str(sb, d->ring_path);
    sb_append_raw(sb, ",\"orientation\":");
    if (orient) {
        sb_append_json_str(sb, orient);
    } else {
        sb_append_raw(sb, "null");
    }
    sb_append_ch(sb, '}');
}

/* ---------- Validation & Geometry helpers ---------- */

static bool valid_dim(uint32_t v) {
    return v >= SIMFB_CTRL_MIN_DIM && v <= SIMFB_CTRL_MAX_DIM;
}

static bool valid_scale(double s) {
    return isfinite(s) && s >= SIMFB_CTRL_MIN_SCALE && s <= SIMFB_CTRL_MAX_SCALE;
}

const char *simfb_ctrl_orientation_for_dims(uint32_t width, uint32_t height) {
    if (width > height) {
        return "landscapeLeft";
    }
    if (height > width) {
        return "portrait";
    }
    return NULL;
}

bool simfb_ctrl_derive_ring_path(
    const char *base_ring,
    uint32_t display_id,
    char *out,
    size_t out_cap
) {
    if (!base_ring || !*base_ring || !out || out_cap == 0) {
        return false;
    }
    if (display_id == 0) {
        int n = snprintf(out, out_cap, "%s", base_ring);
        return n > 0 && (size_t)n < out_cap;
    }
    size_t len = strlen(base_ring);
    int n;
    if (len > 5 && strcmp(base_ring + len - 5, ".ring") == 0) {
        n = snprintf(out, out_cap, "%.*s-%u.ring", (int)(len - 5), base_ring, display_id);
    } else {
        n = snprintf(out, out_cap, "%s-%u", base_ring, display_id);
    }
    return n > 0 && (size_t)n < out_cap;
}

bool simfb_ctrl_table_init(
    simfb_ctrl_table_t *tbl,
    uint32_t main_width,
    uint32_t main_height,
    double main_scale,
    const char *main_ring_path
) {
    if (!tbl || !valid_dim(main_width) || !valid_dim(main_height) || !valid_scale(main_scale)) {
        return false;
    }
    memset(tbl, 0, sizeof(*tbl));
    const char *ring = (main_ring_path && *main_ring_path)
        ? main_ring_path
        : "/dev/shm/x86sim-simfb.ring";
    if (strlen(ring) >= sizeof(tbl->base_ring_path)) {
        return false;
    }
    snprintf(tbl->base_ring_path, sizeof(tbl->base_ring_path), "%s", ring);

    simfb_display_state_t *d0 = &tbl->displays[0];
    d0->active = true;
    d0->display_id = 0;
    d0->sfb_id = 1;
    d0->display_type = 0;
    d0->width = main_width;
    d0->height = main_height;
    d0->scale = main_scale;
    d0->generation = 1;
    snprintf(d0->uid, sizeof(d0->uid), "x86Sim-main-display");
    snprintf(d0->name, sizeof(d0->name), "LCD");
    snprintf(d0->ring_path, sizeof(d0->ring_path), "%s", tbl->base_ring_path);
    return true;
}

const simfb_display_state_t *simfb_ctrl_find_display(
    const simfb_ctrl_table_t *tbl,
    uint32_t display_id
) {
    if (!tbl || display_id >= SIMFB_CTRL_MAX_DISPLAYS) {
        return NULL;
    }
    if (!tbl->displays[display_id].active) {
        return NULL;
    }
    return &tbl->displays[display_id];
}

uint32_t simfb_ctrl_active_count(const simfb_ctrl_table_t *tbl) {
    if (!tbl) return 0;
    uint32_t count = 0;
    for (uint32_t i = 0; i < SIMFB_CTRL_MAX_DISPLAYS; i++) {
        if (tbl->displays[i].active) {
            count++;
        }
    }
    return count;
}

/* ---------- Minimal strict JSON object parser ---------- */

typedef struct {
    const char *p;
    char *err_buf;
    size_t err_cap;
} json_cursor_t;

static void jc_err(json_cursor_t *c, const char *msg) {
    if (c->err_buf && c->err_cap > 0 && c->err_buf[0] == '\0') {
        snprintf(c->err_buf, c->err_cap, "%s", msg);
    }
}

static void jc_skip_ws(json_cursor_t *c) {
    while (*c->p && (*c->p == ' ' || *c->p == '\t' || *c->p == '\r' || *c->p == '\n')) {
        c->p++;
    }
}

static bool jc_parse_string(json_cursor_t *c, char *out, size_t out_cap) {
    jc_skip_ws(c);
    if (*c->p != '"') {
        jc_err(c, "expected JSON string");
        return false;
    }
    c->p++;
    size_t len = 0;
    while (*c->p && *c->p != '"') {
        unsigned char ch = (unsigned char)*c->p++;
        if (ch < 0x20) {
            jc_err(c, "unescaped control character in JSON string");
            return false;
        }
        if (ch == '\\') {
            char esc = *c->p++;
            switch (esc) {
                case '"':  ch = '"'; break;
                case '\\': ch = '\\'; break;
                case '/':  ch = '/'; break;
                case 'b':  ch = '\b'; break;
                case 'f':  ch = '\f'; break;
                case 'n':  ch = '\n'; break;
                case 'r':  ch = '\r'; break;
                case 't':  ch = '\t'; break;
                case 'u': {
                    unsigned int code = 0;
                    for (int i = 0; i < 4; i++) {
                        char h = *c->p++;
                        if (!isxdigit((unsigned char)h)) {
                            jc_err(c, "invalid \\u escape in JSON string");
                            return false;
                        }
                        code <<= 4;
                        if (h >= '0' && h <= '9') code |= (unsigned int)(h - '0');
                        else if (h >= 'a' && h <= 'f') code |= (unsigned int)(h - 'a' + 10);
                        else code |= (unsigned int)(h - 'A' + 10);
                    }
                    ch = (code < 0x80) ? (unsigned char)code : (unsigned char)'?';
                    break;
                }
                default:
                    jc_err(c, "unsupported escape sequence in JSON string");
                    return false;
            }
        }
        if (out && out_cap > 0) {
            if (len + 1 >= out_cap) {
                jc_err(c, "JSON string exceeds maximum length");
                return false;
            }
            out[len++] = (char)ch;
        }
    }
    if (*c->p != '"') {
        jc_err(c, "unterminated JSON string");
        return false;
    }
    c->p++;
    if (out && out_cap > 0) {
        out[len] = '\0';
    }
    return true;
}

static bool jc_parse_number(json_cursor_t *c, double *out_val, bool *is_int) {
    jc_skip_ws(c);
    const char *start = c->p;
    if (*c->p == '-') {
        c->p++;
    }
    if (!isdigit((unsigned char)*c->p)) {
        jc_err(c, "expected JSON number");
        return false;
    }
    if (*c->p == '0') {
        c->p++;
    } else {
        while (isdigit((unsigned char)*c->p)) c->p++;
    }
    bool has_frac_or_exp = false;
    if (*c->p == '.') {
        has_frac_or_exp = true;
        c->p++;
        if (!isdigit((unsigned char)*c->p)) {
            jc_err(c, "invalid decimal JSON number");
            return false;
        }
        while (isdigit((unsigned char)*c->p)) c->p++;
    }
    if (*c->p == 'e' || *c->p == 'E') {
        has_frac_or_exp = true;
        c->p++;
        if (*c->p == '+' || *c->p == '-') c->p++;
        if (!isdigit((unsigned char)*c->p)) {
            jc_err(c, "invalid exponent in JSON number");
            return false;
        }
        while (isdigit((unsigned char)*c->p)) c->p++;
    }
    char *endptr = NULL;
    errno = 0;
    double val = strtod(start, &endptr);
    if (errno != 0 || endptr != c->p || !isfinite(val)) {
        jc_err(c, "JSON number out of range");
        return false;
    }
    if (out_val) *out_val = val;
    if (is_int) *is_int = !has_frac_or_exp;
    return true;
}

static bool jc_skip_value(json_cursor_t *c, int depth);

static bool jc_skip_value(json_cursor_t *c, int depth) {
    if (depth > 16) {
        jc_err(c, "JSON nesting depth exceeded");
        return false;
    }
    jc_skip_ws(c);
    char ch = *c->p;
    if (ch == '"') {
        return jc_parse_string(c, NULL, 0);
    }
    if (ch == '-' || isdigit((unsigned char)ch)) {
        return jc_parse_number(c, NULL, NULL);
    }
    if (strncmp(c->p, "true", 4) == 0) {
        c->p += 4;
        return true;
    }
    if (strncmp(c->p, "false", 5) == 0) {
        c->p += 5;
        return true;
    }
    if (strncmp(c->p, "null", 4) == 0) {
        c->p += 4;
        return true;
    }
    if (ch == '[') {
        c->p++;
        jc_skip_ws(c);
        if (*c->p == ']') {
            c->p++;
            return true;
        }
        for (;;) {
            if (!jc_skip_value(c, depth + 1)) return false;
            jc_skip_ws(c);
            if (*c->p == ',') {
                c->p++;
                continue;
            }
            if (*c->p == ']') {
                c->p++;
                return true;
            }
            jc_err(c, "malformed JSON array");
            return false;
        }
    }
    if (ch == '{') {
        c->p++;
        jc_skip_ws(c);
        if (*c->p == '}') {
            c->p++;
            return true;
        }
        for (;;) {
            if (!jc_parse_string(c, NULL, 0)) return false;
            jc_skip_ws(c);
            if (*c->p != ':') {
                jc_err(c, "expected ':' in JSON object");
                return false;
            }
            c->p++;
            if (!jc_skip_value(c, depth + 1)) return false;
            jc_skip_ws(c);
            if (*c->p == ',') {
                c->p++;
                continue;
            }
            if (*c->p == '}') {
                c->p++;
                return true;
            }
            jc_err(c, "malformed JSON object");
            return false;
        }
    }
    jc_err(c, "unexpected token in JSON value");
    return false;
}

static simfb_ctrl_cmd_t parse_cmd_name(const char *s) {
    if (strcmp(s, "display-resize") == 0 || strcmp(s, "resize") == 0) {
        return SIMFB_CMD_DISPLAY_RESIZE;
    }
    if (strcmp(s, "display-add") == 0 || strcmp(s, "add") == 0) {
        return SIMFB_CMD_DISPLAY_ADD;
    }
    if (strcmp(s, "display-remove") == 0 || strcmp(s, "remove") == 0) {
        return SIMFB_CMD_DISPLAY_REMOVE;
    }
    if (strcmp(s, "display-list") == 0 || strcmp(s, "list") == 0) {
        return SIMFB_CMD_DISPLAY_LIST;
    }
    if (strcmp(s, "status") == 0) {
        return SIMFB_CMD_STATUS;
    }
    if (strcmp(s, "shutdown") == 0) {
        return SIMFB_CMD_SHUTDOWN;
    }
    return SIMFB_CMD_UNKNOWN;
}

static const char *cmd_to_str(simfb_ctrl_cmd_t cmd) {
    switch (cmd) {
        case SIMFB_CMD_DISPLAY_RESIZE: return "display-resize";
        case SIMFB_CMD_DISPLAY_ADD:    return "display-add";
        case SIMFB_CMD_DISPLAY_REMOVE: return "display-remove";
        case SIMFB_CMD_DISPLAY_LIST:   return "display-list";
        case SIMFB_CMD_STATUS:         return "status";
        case SIMFB_CMD_SHUTDOWN:       return "shutdown";
        default:                       return "unknown";
    }
}

static bool parse_u32_field(json_cursor_t *c, uint32_t *out, const char *field_name) {
    double v = 0.0;
    bool is_int = false;
    if (!jc_parse_number(c, &v, &is_int)) {
        return false;
    }
    if (!is_int || v < 0.0 || v > 4294967295.0) {
        char msg[96];
        snprintf(msg, sizeof(msg), "field '%s' must be a non-negative integer", field_name);
        jc_err(c, msg);
        return false;
    }
    *out = (uint32_t)v;
    return true;
}

bool simfb_ctrl_parse_ndjson(
    const char *line,
    simfb_ctrl_request_t *req,
    char *err_buf,
    size_t err_cap
) {
    if (err_buf && err_cap > 0) {
        err_buf[0] = '\0';
    }
    if (!line || !req) {
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "null argument");
        }
        return false;
    }
    memset(req, 0, sizeof(*req));

    json_cursor_t cur = { .p = line, .err_buf = err_buf, .err_cap = err_cap };
    jc_skip_ws(&cur);
    if (*cur.p != '{') {
        jc_err(&cur, "expected JSON object");
        return false;
    }
    cur.p++;
    jc_skip_ws(&cur);
    if (*cur.p == '}') {
        cur.p++;
        jc_err(&cur, "missing required 'cmd' field");
        return false;
    }

    bool saw_cmd = false;
    for (;;) {
        char key[64];
        if (!jc_parse_string(&cur, key, sizeof(key))) {
            return false;
        }
        jc_skip_ws(&cur);
        if (*cur.p != ':') {
            jc_err(&cur, "expected ':' after key");
            return false;
        }
        cur.p++;
        jc_skip_ws(&cur);

        if (strcmp(key, "cmd") == 0) {
            char val[64];
            if (!jc_parse_string(&cur, val, sizeof(val))) {
                return false;
            }
            req->cmd = parse_cmd_name(val);
            saw_cmd = true;
        } else if (strcmp(key, "display_id") == 0) {
            if (!parse_u32_field(&cur, &req->display_id, "display_id")) {
                return false;
            }
            req->has_display_id = true;
        } else if (strcmp(key, "width") == 0 || strcmp(key, "w") == 0) {
            if (!parse_u32_field(&cur, &req->width, "width")) {
                return false;
            }
            req->has_width = true;
        } else if (strcmp(key, "height") == 0 || strcmp(key, "h") == 0) {
            if (!parse_u32_field(&cur, &req->height, "height")) {
                return false;
            }
            req->has_height = true;
        } else if (strcmp(key, "scale") == 0) {
            double v = 0.0;
            if (!jc_parse_number(&cur, &v, NULL)) {
                return false;
            }
            req->scale = v;
            req->has_scale = true;
        } else if (strcmp(key, "ring_path") == 0) {
            if (strncmp(cur.p, "null", 4) == 0) {
                cur.p += 4;
            } else {
                if (!jc_parse_string(&cur, req->ring_path, sizeof(req->ring_path))) {
                    return false;
                }
                if (req->ring_path[0] != '\0') {
                    req->has_ring_path = true;
                }
            }
        } else {
            if (!jc_skip_value(&cur, 0)) {
                return false;
            }
        }

        jc_skip_ws(&cur);
        if (*cur.p == ',') {
            cur.p++;
            continue;
        }
        if (*cur.p == '}') {
            cur.p++;
            break;
        }
        jc_err(&cur, "expected ',' or '}' in JSON object");
        return false;
    }

    jc_skip_ws(&cur);
    if (*cur.p != '\0') {
        jc_err(&cur, "trailing characters after JSON object");
        return false;
    }
    if (!saw_cmd) {
        jc_err(&cur, "missing required 'cmd' field");
        return false;
    }
    if (req->cmd == SIMFB_CMD_UNKNOWN) {
        jc_err(&cur, "unknown command");
        return false;
    }
    return true;
}

/* ---------- Command dispatch ---------- */

bool simfb_ctrl_dispatch(
    simfb_ctrl_table_t *tbl,
    const simfb_ctrl_request_t *req,
    const simfb_ctrl_callbacks_t *cbs,
    char *resp_buf,
    size_t resp_cap
) {
    if (!tbl || !req || !resp_buf || resp_cap == 0) {
        return false;
    }

    tbl->total_requests++;
    const char *cname = cmd_to_str(req->cmd);
    strbuf_t sb;

    switch (req->cmd) {
        case SIMFB_CMD_DISPLAY_RESIZE: {
            uint32_t did = req->has_display_id ? req->display_id : 0u;
            if (did >= SIMFB_CTRL_MAX_DISPLAYS || !tbl->displays[did].active) {
                format_error_json(resp_buf, resp_cap, cname, "display_id not active");
                return false;
            }
            if (!req->has_width || !req->has_height || !valid_dim(req->width) || !valid_dim(req->height)) {
                format_error_json(resp_buf, resp_cap, cname, "width and height must be in [16, 16384]");
                return false;
            }
            simfb_display_state_t *d = &tbl->displays[did];
            double next_scale = req->has_scale ? req->scale : d->scale;
            if (!valid_scale(next_scale)) {
                format_error_json(resp_buf, resp_cap, cname, "scale must be in [0.5, 4.0]");
                return false;
            }
            simfb_display_state_t candidate = *d;
            candidate.width = req->width;
            candidate.height = req->height;
            candidate.scale = next_scale;
            candidate.generation = d->generation + 1;

            if (cbs && cbs->on_resize && !cbs->on_resize(&candidate, cbs->userdata)) {
                format_error_json(resp_buf, resp_cap, cname, "backend rejected display-resize");
                return false;
            }
            *d = candidate;
            tbl->resize_count++;

            sb_init(&sb, resp_buf, resp_cap);
            sb_append_raw(&sb, "{\"ok\":true,\"protocol\":");
            sb_append_json_str(&sb, SIMFB_CTRL_PROTOCOL);
            sb_append_raw(&sb, ",\"cmd\":\"display-resize\",\"display\":");
            append_display_json(&sb, d);
            sb_append_ch(&sb, '}');
            return !sb.overflow;
        }

        case SIMFB_CMD_DISPLAY_ADD: {
            uint32_t did = 0;
            if (req->has_display_id) {
                did = req->display_id;
                if (did == 0 || did >= SIMFB_CTRL_MAX_DISPLAYS) {
                    format_error_json(resp_buf, resp_cap, cname, "display_id for display-add must be in [1, 7]");
                    return false;
                }
                if (tbl->displays[did].active) {
                    format_error_json(resp_buf, resp_cap, cname, "display_id already exists");
                    return false;
                }
            } else {
                bool found = false;
                for (uint32_t i = 1; i < SIMFB_CTRL_MAX_DISPLAYS; i++) {
                    if (!tbl->displays[i].active) {
                        did = i;
                        found = true;
                        break;
                    }
                }
                if (!found) {
                    format_error_json(resp_buf, resp_cap, cname, "maximum display count reached");
                    return false;
                }
            }

            if (!req->has_width || !req->has_height || !valid_dim(req->width) || !valid_dim(req->height)) {
                format_error_json(resp_buf, resp_cap, cname, "width and height must be in [16, 16384]");
                return false;
            }
            double scale = req->has_scale ? req->scale : 2.0;
            if (!valid_scale(scale)) {
                format_error_json(resp_buf, resp_cap, cname, "scale must be in [0.5, 4.0]");
                return false;
            }

            simfb_display_state_t cand;
            memset(&cand, 0, sizeof(cand));
            cand.active = true;
            cand.display_id = did;
            cand.sfb_id = did + 1;
            cand.display_type = 1; /* external display */
            cand.width = req->width;
            cand.height = req->height;
            cand.scale = scale;
            cand.generation = 1;
            snprintf(cand.uid, sizeof(cand.uid), "x86Sim-ext-display-%u", did);
            snprintf(cand.name, sizeof(cand.name), "External-%u", did);
            if (req->has_ring_path) {
                snprintf(cand.ring_path, sizeof(cand.ring_path), "%s", req->ring_path);
            } else if (!simfb_ctrl_derive_ring_path(
                           tbl->base_ring_path, did, cand.ring_path, sizeof(cand.ring_path))) {
                format_error_json(resp_buf, resp_cap, cname, "derived ring_path exceeds buffer");
                return false;
            }

            if (cbs && cbs->on_add && !cbs->on_add(&cand, cbs->userdata)) {
                format_error_json(resp_buf, resp_cap, cname, "backend rejected display-add");
                return false;
            }
            tbl->displays[did] = cand;
            tbl->add_count++;

            sb_init(&sb, resp_buf, resp_cap);
            sb_append_raw(&sb, "{\"ok\":true,\"protocol\":");
            sb_append_json_str(&sb, SIMFB_CTRL_PROTOCOL);
            sb_append_raw(&sb, ",\"cmd\":\"display-add\",\"display\":");
            append_display_json(&sb, &tbl->displays[did]);
            sb_append_ch(&sb, '}');
            return !sb.overflow;
        }

        case SIMFB_CMD_DISPLAY_REMOVE: {
            if (!req->has_display_id) {
                format_error_json(resp_buf, resp_cap, cname, "missing required display_id");
                return false;
            }
            uint32_t did = req->display_id;
            if (did == 0) {
                format_error_json(resp_buf, resp_cap, cname, "cannot remove primary display 0");
                return false;
            }
            if (did >= SIMFB_CTRL_MAX_DISPLAYS || !tbl->displays[did].active) {
                format_error_json(resp_buf, resp_cap, cname, "display_id not active");
                return false;
            }
            simfb_display_state_t removed = tbl->displays[did];
            if (cbs && cbs->on_remove && !cbs->on_remove(&removed, cbs->userdata)) {
                format_error_json(resp_buf, resp_cap, cname, "backend rejected display-remove");
                return false;
            }
            memset(&tbl->displays[did], 0, sizeof(tbl->displays[did]));
            tbl->remove_count++;

            sb_init(&sb, resp_buf, resp_cap);
            sb_append_raw(&sb, "{\"ok\":true,\"protocol\":");
            sb_append_json_str(&sb, SIMFB_CTRL_PROTOCOL);
            sb_append_fmt(&sb, ",\"cmd\":\"display-remove\",\"display_id\":%u}", did);
            return !sb.overflow;
        }

        case SIMFB_CMD_DISPLAY_LIST: {
            sb_init(&sb, resp_buf, resp_cap);
            sb_append_raw(&sb, "{\"ok\":true,\"protocol\":");
            sb_append_json_str(&sb, SIMFB_CTRL_PROTOCOL);
            sb_append_raw(&sb, ",\"cmd\":\"display-list\",\"displays\":[");
            bool first = true;
            for (uint32_t i = 0; i < SIMFB_CTRL_MAX_DISPLAYS; i++) {
                if (!tbl->displays[i].active) continue;
                if (!first) sb_append_ch(&sb, ',');
                first = false;
                append_display_json(&sb, &tbl->displays[i]);
            }
            sb_append_raw(&sb, "]}");
            return !sb.overflow;
        }

        case SIMFB_CMD_STATUS: {
            sb_init(&sb, resp_buf, resp_cap);
            sb_append_raw(&sb, "{\"ok\":true,\"protocol\":");
            sb_append_json_str(&sb, SIMFB_CTRL_PROTOCOL);
            sb_append_fmt(
                &sb,
                ",\"cmd\":\"status\",\"max_displays\":%u,\"active_displays\":%u,"
                "\"total_requests\":%llu,\"resize_count\":%llu,\"add_count\":%llu,\"remove_count\":%llu,\"displays\":[",
                SIMFB_CTRL_MAX_DISPLAYS,
                simfb_ctrl_active_count(tbl),
                (unsigned long long)tbl->total_requests,
                (unsigned long long)tbl->resize_count,
                (unsigned long long)tbl->add_count,
                (unsigned long long)tbl->remove_count
            );
            bool first = true;
            for (uint32_t i = 0; i < SIMFB_CTRL_MAX_DISPLAYS; i++) {
                if (!tbl->displays[i].active) continue;
                if (!first) sb_append_ch(&sb, ',');
                first = false;
                append_display_json(&sb, &tbl->displays[i]);
            }
            sb_append_raw(&sb, "]}");
            return !sb.overflow;
        }

        case SIMFB_CMD_SHUTDOWN: {
            tbl->shutdown_requested = true;
            if (cbs && cbs->on_shutdown) {
                cbs->on_shutdown(cbs->userdata);
            }
            sb_init(&sb, resp_buf, resp_cap);
            sb_append_raw(&sb, "{\"ok\":true,\"protocol\":");
            sb_append_json_str(&sb, SIMFB_CTRL_PROTOCOL);
            sb_append_raw(&sb, ",\"cmd\":\"shutdown\"}");
            return !sb.overflow;
        }

        default:
            format_error_json(resp_buf, resp_cap, "unknown", "unsupported command");
            return false;
    }
}

bool simfb_ctrl_handle_line(
    simfb_ctrl_table_t *tbl,
    const char *line,
    const simfb_ctrl_callbacks_t *cbs,
    char *resp_buf,
    size_t resp_cap
) {
    simfb_ctrl_request_t req;
    char err[160];
    if (!simfb_ctrl_parse_ndjson(line, &req, err, sizeof(err))) {
        format_error_json(resp_buf, resp_cap, NULL, err);
        return false;
    }
    return simfb_ctrl_dispatch(tbl, &req, cbs, resp_buf, resp_cap);
}

/* ---------- POSIX AF_UNIX NDJSON helpers ---------- */

int simfb_ctrl_listen_unix(const char *sock_path) {
    if (!sock_path || !*sock_path) {
        return -1;
    }
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    if (strlen(sock_path) >= sizeof(addr.sun_path)) {
        errno = ENAMETOOLONG;
        return -1;
    }
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        return -1;
    }
    addr.sun_family = AF_UNIX;
    snprintf(addr.sun_path, sizeof(addr.sun_path), "%s", sock_path);
    unlink(sock_path);
    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        close(fd);
        return -1;
    }
    if (listen(fd, 16) != 0) {
        close(fd);
        unlink(sock_path);
        return -1;
    }
    return fd;
}

static void write_all_best_effort(int fd, const char *buf, size_t len) {
    size_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, buf + off, len - off);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) continue;
            break;
        }
        off += (size_t)n;
    }
}

void simfb_ctrl_serve_client_fd(
    int client_fd,
    simfb_ctrl_table_t *tbl,
    const simfb_ctrl_callbacks_t *cbs
) {
    if (client_fd < 0 || !tbl) {
        if (client_fd >= 0) close(client_fd);
        return;
    }
    char line[4096];
    char resp[8192];
    size_t used = 0;
    for (;;) {
        char buf[1024];
        ssize_t n = read(client_fd, buf, sizeof(buf));
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) {
            if (used > 0) {
                line[used] = '\0';
                simfb_ctrl_handle_line(tbl, line, cbs, resp, sizeof(resp));
                size_t rlen = strlen(resp);
                if (rlen + 1 < sizeof(resp)) {
                    resp[rlen++] = '\n';
                }
                write_all_best_effort(client_fd, resp, rlen);
            }
            break;
        }
        for (ssize_t i = 0; i < n; i++) {
            char ch = buf[i];
            if (ch == '\n') {
                line[used] = '\0';
                if (used > 0) {
                    simfb_ctrl_handle_line(tbl, line, cbs, resp, sizeof(resp));
                    size_t rlen = strlen(resp);
                    if (rlen + 1 < sizeof(resp)) {
                        resp[rlen++] = '\n';
                    }
                    write_all_best_effort(client_fd, resp, rlen);
                }
                used = 0;
            } else if (ch != '\r') {
                if (used + 1 < sizeof(line)) {
                    line[used++] = ch;
                }
            }
        }
    }
    close(client_fd);
}

/* ---------- Standalone self-test runner ---------- */

#ifdef SIMFB_CTRL_SELFTEST

#include <assert.h>
#include <pthread.h>

typedef struct {
    int resize_calls;
    int add_calls;
    int remove_calls;
    uint32_t last_w;
    uint32_t last_h;
    uint32_t last_id;
} test_hook_state_t;

static bool hook_on_resize(const simfb_display_state_t *d, void *ud) {
    test_hook_state_t *st = (test_hook_state_t *)ud;
    st->resize_calls++;
    st->last_id = d->display_id;
    st->last_w = d->width;
    st->last_h = d->height;
    return true;
}

static bool hook_on_add(const simfb_display_state_t *d, void *ud) {
    test_hook_state_t *st = (test_hook_state_t *)ud;
    st->add_calls++;
    st->last_id = d->display_id;
    st->last_w = d->width;
    st->last_h = d->height;
    return true;
}

static bool hook_on_remove(const simfb_display_state_t *d, void *ud) {
    test_hook_state_t *st = (test_hook_state_t *)ud;
    st->remove_calls++;
    st->last_id = d->display_id;
    return true;
}

typedef struct {
    int listen_fd;
    simfb_ctrl_table_t *tbl;
    const simfb_ctrl_callbacks_t *cbs;
} test_srv_arg_t;

static void *test_srv_thread(void *arg) {
    test_srv_arg_t *sa = (test_srv_arg_t *)arg;
    while (!sa->tbl->shutdown_requested) {
        int cfd = accept(sa->listen_fd, NULL, NULL);
        if (cfd < 0) break;
        simfb_ctrl_serve_client_fd(cfd, sa->tbl, sa->cbs);
    }
    return NULL;
}

static void unix_roundtrip(const char *sock_path, const char *req_line, char *out, size_t out_cap) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    assert(fd >= 0);
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    snprintf(addr.sun_path, sizeof(addr.sun_path), "%s", sock_path);
    assert(connect(fd, (struct sockaddr *)&addr, sizeof(addr)) == 0);
    size_t rlen = strlen(req_line);
    assert(write(fd, req_line, rlen) == (ssize_t)rlen);
    assert(write(fd, "\n", 1) == 1);
    shutdown(fd, SHUT_WR);
    size_t got = 0;
    while (got + 1 < out_cap) {
        ssize_t n = read(fd, out + got, out_cap - 1 - got);
        if (n <= 0) break;
        got += (size_t)n;
    }
    out[got] = '\0';
    close(fd);
}

int main(void) {
    simfb_ctrl_table_t tbl;
    test_hook_state_t hooks;
    memset(&hooks, 0, sizeof(hooks));
    simfb_ctrl_callbacks_t cbs = {
        .userdata = &hooks,
        .on_resize = hook_on_resize,
        .on_add = hook_on_add,
        .on_remove = hook_on_remove,
        .on_shutdown = NULL
    };

    assert(simfb_ctrl_table_init(&tbl, 400, 600, 2.0, "/tmp/test-simfb.ring"));
    assert(simfb_ctrl_active_count(&tbl) == 1);
    assert(strcmp(simfb_ctrl_orientation_for_dims(400, 600), "portrait") == 0);
    assert(strcmp(simfb_ctrl_orientation_for_dims(800, 500), "landscapeLeft") == 0);
    assert(simfb_ctrl_orientation_for_dims(500, 500) == NULL);

    char resp[4096];

    /* 1. Resize display 0 */
    assert(simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-resize\",\"width\":800,\"height\":500,\"scale\":2.0,\"display_id\":0}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":true") != NULL);
    assert(strstr(resp, "\"width\":800") != NULL);
    assert(strstr(resp, "\"height\":500") != NULL);
    assert(strstr(resp, "\"landscapeLeft\"") != NULL);
    assert(hooks.resize_calls == 1 && hooks.last_w == 800 && hooks.last_h == 500);
    assert(simfb_ctrl_find_display(&tbl, 0)->generation == 2);

    /* 2. Add external display 1 with derived ring path */
    assert(simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-add\",\"display_id\":1,\"width\":640,\"height\":480,\"scale\":2.0}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":true") != NULL);
    assert(strstr(resp, "/tmp/test-simfb-1.ring") != NULL);
    assert(simfb_ctrl_active_count(&tbl) == 2);
    assert(hooks.add_calls == 1 && hooks.last_id == 1);

    /* 3. Add external display 2 with explicit ring_path */
    assert(simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-add\",\"display_id\":2,\"width\":1024,\"height\":768,\"scale\":1.5,\"ring_path\":\"/tmp/ext2.ring\"}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":true") != NULL);
    assert(strstr(resp, "/tmp/ext2.ring") != NULL);
    assert(simfb_ctrl_active_count(&tbl) == 3);

    /* 4. Duplicate display-add must fail */
    assert(!simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-add\",\"display_id\":1,\"width\":320,\"height\":240}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":false") != NULL);

    /* 5. Refusing to remove display 0 */
    assert(!simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-remove\",\"display_id\":0}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":false") != NULL);

    /* 6. List displays */
    assert(simfb_ctrl_handle_line(&tbl, "{\"cmd\":\"display-list\"}", &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"display_id\":0") != NULL);
    assert(strstr(resp, "\"display_id\":1") != NULL);
    assert(strstr(resp, "\"display_id\":2") != NULL);

    /* 7. Remove display 1 */
    assert(simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-remove\",\"display_id\":1}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":true") != NULL);
    assert(simfb_ctrl_find_display(&tbl, 1) == NULL);
    assert(simfb_ctrl_active_count(&tbl) == 2);
    assert(hooks.remove_calls == 1);

    /* 8. Invalid inputs rejected cleanly */
    assert(!simfb_ctrl_handle_line(&tbl, "not json", &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":false") != NULL);
    assert(!simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-resize\",\"width\":4,\"height\":500}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":false") != NULL);
    assert(!simfb_ctrl_handle_line(
        &tbl,
        "{\"cmd\":\"display-resize\",\"width\":800,\"height\":500,\"scale\":9.0}",
        &cbs, resp, sizeof(resp)));
    assert(strstr(resp, "\"ok\":false") != NULL);

    /* 9. Real AF_UNIX NDJSON server roundtrip */
    char dir_tmpl[] = "/tmp/simfb-ctrl-test-XXXXXX";
    char *dir = mkdtemp(dir_tmpl);
    assert(dir != NULL);
    char sock_path[256];
    snprintf(sock_path, sizeof(sock_path), "%s/ctrl.sock", dir);
    int lfd = simfb_ctrl_listen_unix(sock_path);
    assert(lfd >= 0);

    test_srv_arg_t sa = { .listen_fd = lfd, .tbl = &tbl, .cbs = &cbs };
    pthread_t th;
    assert(pthread_create(&th, NULL, test_srv_thread, &sa) == 0);

    unix_roundtrip(sock_path, "{\"cmd\":\"display-resize\",\"width\":1280,\"height\":720,\"scale\":2.0}", resp, sizeof(resp));
    assert(strstr(resp, "\"ok\":true") != NULL);
    assert(strstr(resp, "\"width\":1280") != NULL);
    assert(strstr(resp, "\"height\":720") != NULL);

    unix_roundtrip(sock_path, "{\"cmd\":\"status\"}", resp, sizeof(resp));
    assert(strstr(resp, "\"ok\":true") != NULL);
    assert(strstr(resp, "\"active_displays\":2") != NULL);

    unix_roundtrip(sock_path, "{\"cmd\":\"shutdown\"}", resp, sizeof(resp));
    assert(strstr(resp, "\"ok\":true") != NULL);
    assert(strstr(resp, "\"cmd\":\"shutdown\"") != NULL);

    pthread_join(th, NULL);
    close(lfd);
    unlink(sock_path);
    rmdir(dir);

    printf("simfb_ctrl C11 self-tests passed (resizes=%d adds=%d removes=%d)\n",
           hooks.resize_calls, hooks.add_calls, hooks.remove_calls);
    return 0;
}

#endif /* SIMFB_CTRL_SELFTEST */
