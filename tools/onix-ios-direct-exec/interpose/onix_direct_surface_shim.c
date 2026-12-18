/*
 * onix_direct_surface_shim.c
 *
 * SPDX-License-Identifier: Apache-2.0
 *
 * Layer B.2 Milestone 3: Zero-SpringBoard GUI Interpose Shim
 * (`libonix_direct_surface.dylib` on arm64 iOS Simulator under Darling,
 *  `libonix_direct_surface_hosttest.so` on Linux host self-tests).
 *
 * Clean-room C11 implementation:
 *   - Strictly Apache-2.0, ZERO Apple SDK headers, ZERO Nix store references
 *     to x86sim or qemu-vphone, ZERO proprietary Apple binaries.
 *   - Speaks the exact `onix-direct-surface-v1` protocol over AF_UNIX
 *     SOCK_STREAM (`ONIX_DIRECT_SURFACE_SOCK`) with zero-copy `SCM_RIGHTS`
 *     memfd pixel surfaces (`CREATE_SURFACE`, `COMMIT_SURFACE`,
 *     `RESIZE_SURFACE`, `DESTROY_SURFACE`) and asynchronous `INPUT_EVENT`
 *     delivery into a thread-safe ring queue for `UIEvent` injection.
 *   - Under `#ifdef __APPLE__`, installs Mach-O `__DATA,__interpose` hooks for
 *     `IOSurfaceCreate`/`IOSurfaceLock`/`IOSurfaceUnlock` and `CARenderServer`
 *     flush, plus dynamic ObjC runtime swizzling via `dlsym(RTLD_DEFAULT, ...)`
 *     (`objc_getClass`, `class_getInstanceMethod`, `class_getClassMethod`,
 *     `method_exchangeImplementations`) with zero Apple SDK headers.
 *   - Under `#else` (Linux), builds cleanly with `-Wall -Wextra -Werror` as a
 *     host-testable shared library exposing the exact same C API and protocol.
 */

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include "onix_direct_surface_shim.h"

#if defined(__APPLE__) && !defined(ONIX_SHIM_ZERO_SDK)
#if defined(__has_include)
#if !__has_include(<sys/socket.h>)
#define ONIX_SHIM_ZERO_SDK 1
#endif
#endif
#endif

#if defined(__APPLE__) && defined(ONIX_SHIM_ZERO_SDK)

/*
 * Clean-room zero-SDK Darwin arm64 (LP64) ABI declarations.
 * Compiles with `-nostdlibinc -fno-stack-protector` against pure POSIX/Darwin
 * symbol stub `libSystem.B.tbd` with ZERO Apple SDK headers.
 */
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef __PTRDIFF_TYPE__ ssize_t;
typedef int64_t off_t;
typedef long time_t;
typedef uint32_t socklen_t;
typedef uint8_t sa_family_t;
typedef unsigned int nfds_t;

#define EINTR           4
#define EAGAIN          35

#define AF_UNIX         1
#define SOCK_STREAM     1
#define SOL_SOCKET      0xffff
#define SO_NOSIGPIPE    0x1022
#define SCM_RIGHTS      1
#define O_NONBLOCK      0x0004

#define PROT_READ       1
#define PROT_WRITE      2
#define MAP_SHARED      1
#define MAP_FAILED      ((void *)-1)

#define POLLIN          0x0001
#define SEEK_SET        0
#define SEEK_END        2

#define CLOCK_REALTIME  0
#define CLOCK_MONOTONIC 6

#define RTLD_DEFAULT    ((void *)-2)

struct timespec {
    time_t tv_sec;
    long   tv_nsec;
};

struct sockaddr {
    uint8_t     sa_len;
    sa_family_t sa_family;
    char        sa_data[14];
};

struct sockaddr_un {
    uint8_t     sun_len;
    sa_family_t sun_family;
    char        sun_path[104];
};

struct iovec {
    void  *iov_base;
    size_t iov_len;
};

struct msghdr {
    void         *msg_name;
    socklen_t     msg_namelen;
    struct iovec *msg_iov;
    int           msg_iovlen;
    void         *msg_control;
    socklen_t     msg_controllen;
    int           msg_flags;
};

struct cmsghdr {
    socklen_t cmsg_len;
    int       cmsg_level;
    int       cmsg_type;
};

struct pollfd {
    int   fd;
    short events;
    short revents;
};

typedef struct {
    long __sig;
    char __opaque[56];
} pthread_mutex_t;

#define PTHREAD_MUTEX_INITIALIZER { 0x32AAABA7L, { 0 } }

#define ONIX_CMSG_ALIGN(n) (((size_t)(n) + 3u) & ~(size_t)3u)
#define CMSG_LEN(l)        (ONIX_CMSG_ALIGN(sizeof(struct cmsghdr)) + (size_t)(l))
#define CMSG_SPACE(l)      (ONIX_CMSG_ALIGN(sizeof(struct cmsghdr)) + ONIX_CMSG_ALIGN(l))
#define CMSG_DATA(cmsg)    ((unsigned char *)(cmsg) + ONIX_CMSG_ALIGN(sizeof(struct cmsghdr)))

_Static_assert(sizeof(struct sockaddr_un) == 106u, "Darwin sockaddr_un must be 106 bytes");
_Static_assert(sizeof(struct msghdr) == 48u, "Darwin arm64 msghdr must be 48 bytes");
_Static_assert(sizeof(struct cmsghdr) == 12u, "Darwin cmsghdr must be 12 bytes");
_Static_assert(CMSG_LEN(sizeof(int)) == 16u, "Darwin SCM_RIGHTS cmsg_len must be 16 bytes");
_Static_assert(sizeof(pthread_mutex_t) == 64u, "Darwin arm64 pthread_mutex_t must be 64 bytes");

static inline struct cmsghdr *onix_cmsg_firsthdr(const struct msghdr *mhdr) {
    if (!mhdr || !mhdr->msg_control || (size_t)mhdr->msg_controllen < sizeof(struct cmsghdr)) {
        return NULL;
    }
    return (struct cmsghdr *)mhdr->msg_control;
}

static inline struct cmsghdr *onix_cmsg_nxthdr(const struct msghdr *mhdr, const struct cmsghdr *cmsg) {
    if (!mhdr || !cmsg || !mhdr->msg_control) {
        return NULL;
    }
    if ((size_t)cmsg->cmsg_len < sizeof(struct cmsghdr)) {
        return NULL;
    }
    const unsigned char *base = (const unsigned char *)mhdr->msg_control;
    const unsigned char *end = base + (size_t)mhdr->msg_controllen;
    const unsigned char *cur = (const unsigned char *)cmsg;
    size_t step = ONIX_CMSG_ALIGN(cmsg->cmsg_len);
    if (step > (size_t)(end - cur)) {
        return NULL;
    }
    const unsigned char *next = cur + step;
    if ((size_t)(end - next) < sizeof(struct cmsghdr)) {
        return NULL;
    }
    return (struct cmsghdr *)next;
}

#define CMSG_FIRSTHDR(mhdr)       onix_cmsg_firsthdr((mhdr))
#define CMSG_NXTHDR(mhdr, cmsg)   onix_cmsg_nxthdr((mhdr), (cmsg))

extern int *__error(void);
#define errno (*__error())

extern char *getenv(const char *name);
extern void *memcpy(void *dst, const void *src, size_t n);
extern void *memset(void *b, int c, size_t len);
extern size_t strlen(const char *s);
extern int strcmp(const char *s1, const char *s2);
extern int strncmp(const char *s1, const char *s2, size_t n);
extern char *strstr(const char *haystack, const char *needle);
extern int snprintf(char *str, size_t size, const char *format, ...);
extern unsigned long strtoul(const char *str, char **endptr, int base);
extern unsigned long long strtoull(const char *str, char **endptr, int base);
extern double strtod(const char *str, char **endptr);

extern int socket(int domain, int type, int protocol);
extern int connect(int sockfd, const struct sockaddr *addr, socklen_t addrlen);
extern int setsockopt(int sockfd, int level, int optname, const void *optval, socklen_t optlen);
extern ssize_t send(int sockfd, const void *buf, size_t len, int flags);
extern ssize_t recvmsg(int sockfd, struct msghdr *msg, int flags);
extern int close(int fd);
extern ssize_t write(int fd, const void *buf, size_t count);
extern off_t lseek(int fd, off_t offset, int whence);
extern int poll(struct pollfd *fds, nfds_t nfds, int timeout);
extern void *mmap(void *addr, size_t len, int prot, int flags, int fd, off_t offset);
extern int munmap(void *addr, size_t len);
extern int clock_gettime(int clock_id, struct timespec *tp);
extern int nanosleep(const struct timespec *rqtp, struct timespec *rmtp);
extern int pthread_mutex_lock(pthread_mutex_t *mutex);
extern int pthread_mutex_unlock(pthread_mutex_t *mutex);
extern void *dlsym(void *handle, const char *symbol);

#else /* Linux hosttest or Apple SDK build */

#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <poll.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#ifdef __APPLE__
#include <dlfcn.h>
#endif

#endif /* defined(__APPLE__) && defined(ONIX_SHIM_ZERO_SDK) */

#ifdef MSG_NOSIGNAL
#define ONIX_SEND_FLAGS MSG_NOSIGNAL
#else
#define ONIX_SEND_FLAGS 0
#endif

#define ONIX_MAX_LINE_BYTES 16384u

/* ============================================================================
 * Internal State & Thread-Safe Input Ring Queue
 * ============================================================================ */

typedef struct {
    onix_input_event_t items[ONIX_SHIM_INPUT_QUEUE_CAP];
    uint32_t head;
    uint32_t tail;
    uint32_t count;
    uint64_t received;
    uint64_t dropped;
} input_ring_t;

typedef struct {
    pthread_mutex_t io_mu;
    pthread_mutex_t queue_mu;

    bool initialized;
    bool verbose;
    bool apple_interpose_active;
    char sock_path[256];

    int sock_fd;
    uint32_t surface_id;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    size_t size_bytes;
    int memfd;
    uint8_t *mapped;
    uint64_t seq;

    uint64_t frames_committed;
    uint64_t resizes_completed;

    input_ring_t input_ring;
} shim_state_t;

static shim_state_t g_shim = {
    .io_mu = PTHREAD_MUTEX_INITIALIZER,
    .queue_mu = PTHREAD_MUTEX_INITIALIZER,
    .initialized = false,
    .verbose = false,
    .apple_interpose_active = false,
    .sock_path = {0},
    .sock_fd = -1,
    .surface_id = 0,
    .width = 0,
    .height = 0,
    .stride = 0,
    .size_bytes = 0,
    .memfd = -1,
    .mapped = NULL,
    .seq = 0,
    .frames_committed = 0,
    .resizes_completed = 0,
};

/* ============================================================================
 * Time, Env & Minimal JSON Helpers
 * ============================================================================ */

static uint64_t now_monotonic_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)(ts.tv_nsec / 1000000L);
}

static uint64_t now_realtime_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts) != 0) {
        return 0;
    }
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static void sleep_ms(uint32_t ms) {
    struct timespec ts;
    ts.tv_sec = (time_t)(ms / 1000u);
    ts.tv_nsec = (long)((ms % 1000u) * 1000000u);
    while (nanosleep(&ts, &ts) == -1 && errno == EINTR) {
    }
}

static uint32_t parse_env_u32(const char *name, uint32_t fallback) {
    const char *v = getenv(name);
    if (!v || !v[0]) return fallback;
    char *end = NULL;
    errno = 0;
    unsigned long parsed = strtoul(v, &end, 10);
    if (errno != 0 || end == v || parsed == 0 || parsed > ONIX_SHIM_MAX_DIMENSION) {
        return fallback;
    }
    return (uint32_t)parsed;
}

static const char *json_find_key(const char *json, const char *key) {
    if (!json || !key) return NULL;
    char pat[128];
    int n = snprintf(pat, sizeof(pat), "\"%s\"", key);
    if (n <= 0 || (size_t)n >= sizeof(pat)) return NULL;
    const char *p = json;
    while ((p = strstr(p, pat)) != NULL) {
        p += (size_t)n;
        while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
        if (*p == ':') {
            p++;
            while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
            return p;
        }
    }
    return NULL;
}

static bool json_get_string(const char *json, const char *key, char *out, size_t cap) {
    const char *p = json_find_key(json, key);
    if (!p || *p != '"' || !out || cap == 0) return false;
    p++;
    size_t j = 0;
    while (*p && *p != '"' && j + 1 < cap) {
        if (*p == '\\' && p[1] != '\0') {
            p++;
            if (*p == 'n') {
                out[j++] = '\n';
                p++;
                continue;
            }
            if (*p == 'r') {
                out[j++] = '\r';
                p++;
                continue;
            }
            if (*p == 't') {
                out[j++] = '\t';
                p++;
                continue;
            }
        }
        out[j++] = *p++;
    }
    if (*p != '"') return false;
    out[j] = '\0';
    return true;
}

static inline bool onix_is_digit(unsigned char c) {
    return c >= '0' && c <= '9';
}

static bool json_get_u64(const char *json, const char *key, uint64_t *out) {
    const char *p = json_find_key(json, key);
    if (!p || !onix_is_digit((unsigned char)*p) || !out) return false;
    char *end = NULL;
    errno = 0;
    unsigned long long v = strtoull(p, &end, 10);
    if (errno != 0 || end == p) return false;
    *out = (uint64_t)v;
    return true;
}

static bool json_get_double(const char *json, const char *key, double *out) {
    const char *p = json_find_key(json, key);
    if (!p || !out) return false;
    if (!onix_is_digit((unsigned char)*p) && *p != '-' && *p != '+' && *p != '.') return false;
    char *end = NULL;
    errno = 0;
    double v = strtod(p, &end);
    if (errno != 0 || end == p) return false;
    *out = v;
    return true;
}

static bool json_get_bool(const char *json, const char *key, bool *out) {
    const char *p = json_find_key(json, key);
    if (!p || !out) return false;
    if (strncmp(p, "true", 4) == 0) {
        *out = true;
        return true;
    }
    if (strncmp(p, "false", 5) == 0) {
        *out = false;
        return true;
    }
    return false;
}

/* ============================================================================
 * Input Ring Queue (Lock Order: always io_mu -> queue_mu when nested)
 * ============================================================================ */

static void parse_input_event_json(const char *line, onix_input_event_t *ev) {
    memset(ev, 0, sizeof(*ev));
    ev->kind = ONIX_INPUT_UNKNOWN;
    ev->phase = ONIX_INPUT_PHASE_NONE;
    ev->timestamp_ns = now_realtime_ns();

    if (line) {
        size_t len = strlen(line);
        if (len >= sizeof(ev->raw_json)) {
            len = sizeof(ev->raw_json) - 1;
        }
        memcpy(ev->raw_json, line, len);
        ev->raw_json[len] = '\0';
    }

    const char *scope = json_find_key(line, "event");
    if (!scope) {
        scope = line;
    }

    char etype[32] = {0};
    if (json_get_string(scope, "type", etype, sizeof(etype))) {
        memcpy(ev->raw_type, etype, sizeof(ev->raw_type));
        ev->raw_type[sizeof(ev->raw_type) - 1] = '\0';
    }

    (void)json_get_double(scope, "x", &ev->x);
    (void)json_get_double(scope, "y", &ev->y);

    uint64_t tmp = 0;
    if (json_get_u64(scope, "buttons", &tmp) || json_get_u64(scope, "button", &tmp)) {
        ev->buttons = (uint32_t)tmp;
    }
    if (json_get_u64(scope, "keycode", &tmp) || json_get_u64(scope, "key", &tmp)) {
        ev->keycode = (uint32_t)tmp;
    }
    if (json_get_u64(scope, "mods", &tmp) || json_get_u64(scope, "modifiers", &tmp)) {
        ev->modifiers = (uint32_t)tmp;
    }
    if (json_get_u64(scope, "width", &tmp)) {
        ev->width = (uint32_t)tmp;
    }
    if (json_get_u64(scope, "height", &tmp)) {
        ev->height = (uint32_t)tmp;
    }
    if (json_get_u64(scope, "touch_id", &tmp) || json_get_u64(scope, "id", &tmp)) {
        ev->touch_id = (uint32_t)tmp;
    }
    (void)json_get_string(scope, "text", ev->text, sizeof(ev->text));

    if (strcmp(etype, "mouse_move") == 0 || strcmp(etype, "pointer_move") == 0) {
        ev->kind = ONIX_INPUT_POINTER;
        ev->phase = ONIX_INPUT_PHASE_MOVE;
    } else if (strcmp(etype, "mouse_down") == 0 || strcmp(etype, "pointer_down") == 0) {
        ev->kind = ONIX_INPUT_POINTER;
        ev->phase = ONIX_INPUT_PHASE_DOWN;
    } else if (strcmp(etype, "mouse_up") == 0 || strcmp(etype, "pointer_up") == 0) {
        ev->kind = ONIX_INPUT_POINTER;
        ev->phase = ONIX_INPUT_PHASE_UP;
    } else if (strcmp(etype, "scroll") == 0 || strcmp(etype, "pointer_scroll") == 0) {
        ev->kind = ONIX_INPUT_POINTER;
        ev->phase = ONIX_INPUT_PHASE_SCROLL;
    } else if (strcmp(etype, "key_down") == 0) {
        ev->kind = ONIX_INPUT_KEY;
        ev->phase = ONIX_INPUT_PHASE_DOWN;
    } else if (strcmp(etype, "key_up") == 0) {
        ev->kind = ONIX_INPUT_KEY;
        ev->phase = ONIX_INPUT_PHASE_UP;
    } else if (strcmp(etype, "touch_down") == 0 || strcmp(etype, "touch_began") == 0) {
        ev->kind = ONIX_INPUT_TOUCH;
        ev->phase = ONIX_INPUT_PHASE_DOWN;
    } else if (strcmp(etype, "touch_move") == 0 || strcmp(etype, "touch_moved") == 0) {
        ev->kind = ONIX_INPUT_TOUCH;
        ev->phase = ONIX_INPUT_PHASE_MOVE;
    } else if (strcmp(etype, "touch_up") == 0 || strcmp(etype, "touch_ended") == 0) {
        ev->kind = ONIX_INPUT_TOUCH;
        ev->phase = ONIX_INPUT_PHASE_UP;
    } else if (strcmp(etype, "touch_cancel") == 0 || strcmp(etype, "touch_cancelled") == 0) {
        ev->kind = ONIX_INPUT_TOUCH;
        ev->phase = ONIX_INPUT_PHASE_CANCEL;
    } else if (strcmp(etype, "resize") == 0) {
        ev->kind = ONIX_INPUT_RESIZE;
        ev->phase = ONIX_INPUT_PHASE_NONE;
    } else if (strcmp(etype, "quit") == 0) {
        ev->kind = ONIX_INPUT_QUIT;
        ev->phase = ONIX_INPUT_PHASE_NONE;
    } else if (strncmp(etype, "pointer", 7) == 0 || strncmp(etype, "mouse", 5) == 0) {
        ev->kind = ONIX_INPUT_POINTER;
    } else if (strncmp(etype, "key", 3) == 0) {
        ev->kind = ONIX_INPUT_KEY;
    } else if (strncmp(etype, "touch", 5) == 0) {
        ev->kind = ONIX_INPUT_TOUCH;
    }
}

static void enqueue_input_line(const char *line) {
    onix_input_event_t ev;
    parse_input_event_json(line, &ev);

    pthread_mutex_lock(&g_shim.queue_mu);
    g_shim.input_ring.received++;
    if (g_shim.input_ring.count == ONIX_SHIM_INPUT_QUEUE_CAP) {
        /* Overwrite oldest event to preserve freshness under backpressure */
        g_shim.input_ring.head = (g_shim.input_ring.head + 1u) % ONIX_SHIM_INPUT_QUEUE_CAP;
        g_shim.input_ring.count--;
        g_shim.input_ring.dropped++;
    }
    g_shim.input_ring.items[g_shim.input_ring.tail] = ev;
    g_shim.input_ring.tail = (g_shim.input_ring.tail + 1u) % ONIX_SHIM_INPUT_QUEUE_CAP;
    g_shim.input_ring.count++;
    pthread_mutex_unlock(&g_shim.queue_mu);
}

static bool dequeue_input_event(onix_input_event_t *out_ev) {
    bool got = false;
    pthread_mutex_lock(&g_shim.queue_mu);
    if (g_shim.input_ring.count > 0) {
        *out_ev = g_shim.input_ring.items[g_shim.input_ring.head];
        g_shim.input_ring.head = (g_shim.input_ring.head + 1u) % ONIX_SHIM_INPUT_QUEUE_CAP;
        g_shim.input_ring.count--;
        got = true;
    }
    pthread_mutex_unlock(&g_shim.queue_mu);
    return got;
}

/* ============================================================================
 * AF_UNIX Socket + SCM_RIGHTS Wire Helpers (onix-direct-surface-v1)
 * ============================================================================ */

static int send_all(int fd, const void *buf, size_t len) {
    const uint8_t *p = (const uint8_t *)buf;
    size_t sent = 0;
    while (sent < len) {
        ssize_t n = send(fd, p + sent, len - sent, ONIX_SEND_FLAGS);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        sent += (size_t)n;
    }
    return 0;
}

/*
 * Read one newline-delimited JSON line, preserving any SCM_RIGHTS fd attached
 * to the control message. Reading 1 byte at a time keeps line/cmsg boundaries
 * exact across CREATE_SURFACE and RESIZE_SURFACE replies.
 *
 * Returns:
 *   > 0 : line length
 *     0 : EOF
 *    -1 : error / overflow
 *    -2 : timeout
 */
static ssize_t recv_line_with_fd(int sock_fd, char *out, size_t cap, int *out_fd, int timeout_ms) {
    if (out_fd) *out_fd = -1;
    if (cap < 2) return -1;

    size_t pos = 0;
    uint64_t deadline = (timeout_ms >= 0) ? (now_monotonic_ms() + (uint64_t)timeout_ms) : 0;

    for (;;) {
        if (timeout_ms >= 0) {
            uint64_t now = now_monotonic_ms();
            int rem = (now < deadline) ? (int)(deadline - now) : 0;
            struct pollfd pfd;
            pfd.fd = sock_fd;
            pfd.events = POLLIN;
            pfd.revents = 0;
            int prc = poll(&pfd, 1, rem);
            if (prc == 0) {
                if (pos == 0) return -2;
                if (out_fd && *out_fd >= 0) {
                    close(*out_fd);
                    *out_fd = -1;
                }
                return -1;
            }
            if (prc < 0) {
                if (errno == EINTR) continue;
                if (out_fd && *out_fd >= 0) {
                    close(*out_fd);
                    *out_fd = -1;
                }
                return -1;
            }
        }

        char ch = 0;
        struct iovec iov;
        iov.iov_base = &ch;
        iov.iov_len = 1;

        union {
            char buf[CMSG_SPACE(sizeof(int) * 4)];
            struct cmsghdr align;
        } ctrl;
        memset(&ctrl, 0, sizeof(ctrl));

        struct msghdr msg;
        memset(&msg, 0, sizeof(msg));
        msg.msg_iov = &iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl.buf;
        msg.msg_controllen = sizeof(ctrl.buf);

        ssize_t n = recvmsg(sock_fd, &msg, 0);
        if (n < 0) {
            if (errno == EINTR) continue;
            if (out_fd && *out_fd >= 0) {
                close(*out_fd);
                *out_fd = -1;
            }
            return -1;
        }

        for (struct cmsghdr *c = CMSG_FIRSTHDR(&msg); c != NULL; c = CMSG_NXTHDR(&msg, c)) {
            if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS &&
                (size_t)c->cmsg_len >= CMSG_LEN(0)) {
                size_t data_len = (size_t)c->cmsg_len - CMSG_LEN(0);
                size_t nfds = data_len / sizeof(int);
                for (size_t i = 0; i < nfds; i++) {
                    int rfd = -1;
                    memcpy(&rfd, CMSG_DATA(c) + i * sizeof(int), sizeof(int));
                    if (out_fd && *out_fd < 0) {
                        *out_fd = rfd;
                    } else if (rfd >= 0) {
                        close(rfd);
                    }
                }
            }
        }

        if (n == 0) {
            if (pos == 0) {
                if (out_fd && *out_fd >= 0) {
                    close(*out_fd);
                    *out_fd = -1;
                }
                return 0;
            }
            break;
        }

        if (ch == '\n') break;
        if (ch == '\r') continue;
        if (pos + 1 >= cap) {
            if (out_fd && *out_fd >= 0) {
                close(*out_fd);
                *out_fd = -1;
            }
            return -1;
        }
        out[pos++] = ch;
    }

    out[pos] = '\0';
    return (ssize_t)pos;
}

static int connect_unix_socket(const char *path, int max_attempts) {
    if (!path || !path[0]) return -1;
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
#ifdef __APPLE__
    addr.sun_len = (uint8_t)sizeof(addr);
#endif
    addr.sun_family = AF_UNIX;
    size_t path_len = strlen(path);
    if (path_len >= sizeof(addr.sun_path)) {
        return -1;
    }
    memcpy(addr.sun_path, path, path_len + 1);

    for (int attempt = 0; attempt < max_attempts; attempt++) {
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0) return -1;
#ifdef SO_NOSIGPIPE
        int one = 1;
        (void)setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
#endif
        if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) == 0) {
            return fd;
        }
        close(fd);
        if (attempt + 1 < max_attempts) {
            sleep_ms(20);
        }
    }
    return -1;
}

/*
 * Wait for a protocol reply matching `expected_op`, enqueueing any interleaved
 * asynchronous INPUT_EVENT lines into the thread-safe input ring queue.
 * Caller MUST hold `g_shim.io_mu`.
 */
static bool read_op_reply_locked(
    const char *expected_op,
    char *reply_buf,
    size_t reply_cap,
    int *out_fd,
    int timeout_ms
) {
    if (out_fd) *out_fd = -1;
    if (g_shim.sock_fd < 0) return false;

    uint64_t deadline = now_monotonic_ms() + (uint64_t)timeout_ms;
    for (;;) {
        uint64_t now = now_monotonic_ms();
        if (now >= deadline) return false;
        int rem = (int)(deadline - now);
        int fd = -1;
        ssize_t n = recv_line_with_fd(g_shim.sock_fd, reply_buf, reply_cap, &fd, rem);
        if (n <= 0) {
            if (fd >= 0) close(fd);
            return false;
        }

        char op[64] = {0};
        if (json_get_string(reply_buf, "op", op, sizeof(op)) && strcmp(op, "INPUT_EVENT") == 0) {
            if (fd >= 0) close(fd);
            enqueue_input_line(reply_buf);
            continue;
        }
        if (strcmp(op, expected_op) == 0) {
            if (out_fd) {
                *out_fd = fd;
            } else if (fd >= 0) {
                close(fd);
            }
            return true;
        }
        if (fd >= 0) close(fd);
    }
}

/*
 * Drain any pending asynchronous INPUT_EVENT lines from the surface socket.
 * Caller MUST hold `g_shim.io_mu`.
 */
static void drain_socket_input_locked(int wait_ms) {
    if (g_shim.sock_fd < 0) return;

    char line[4096];
    int first_timeout = (wait_ms < 0) ? 0 : wait_ms;
    for (int iter = 0; iter < 32; iter++) {
        int fd = -1;
        ssize_t n = recv_line_with_fd(
            g_shim.sock_fd,
            line,
            sizeof(line),
            &fd,
            (iter == 0) ? first_timeout : 0
        );
        if (fd >= 0) close(fd);
        if (n == -2) break; /* timeout / no more pending bytes */
        if (n <= 0) break;  /* EOF or error */
        char op[64] = {0};
        if (json_get_string(line, "op", op, sizeof(op)) && strcmp(op, "INPUT_EVENT") == 0) {
            enqueue_input_line(line);
        }
    }
}

/* ============================================================================
 * Internal Surface Operations (Caller holds g_shim.io_mu)
 * ============================================================================ */

static void cleanup_surface_locked(bool send_destroy) {
    if (send_destroy && g_shim.sock_fd >= 0 && g_shim.surface_id != 0) {
        char req[128];
        char resp[512];
        snprintf(req, sizeof(req), "{\"op\":\"DESTROY_SURFACE\",\"surface_id\":%u}\n", g_shim.surface_id);
        if (send_all(g_shim.sock_fd, req, strlen(req)) == 0) {
            (void)read_op_reply_locked("DESTROY_SURFACE", resp, sizeof(resp), NULL, 1000);
        }
    }
    if (g_shim.mapped) {
        munmap(g_shim.mapped, g_shim.size_bytes);
        g_shim.mapped = NULL;
    }
    if (g_shim.memfd >= 0) {
        close(g_shim.memfd);
        g_shim.memfd = -1;
    }
    if (g_shim.sock_fd >= 0) {
        close(g_shim.sock_fd);
        g_shim.sock_fd = -1;
    }
    g_shim.initialized = false;
    g_shim.surface_id = 0;
    g_shim.width = 0;
    g_shim.height = 0;
    g_shim.stride = 0;
    g_shim.size_bytes = 0;
    g_shim.sock_path[0] = '\0';
}

static int resize_surface_locked(uint32_t new_width, uint32_t new_height) {
    if (!g_shim.initialized || g_shim.sock_fd < 0 || g_shim.surface_id == 0) {
        return ONIX_SHIM_ERR_NOT_INIT;
    }
    if (new_width == 0 || new_height == 0 ||
        new_width > ONIX_SHIM_MAX_DIMENSION || new_height > ONIX_SHIM_MAX_DIMENSION) {
        return ONIX_SHIM_ERR_INVALID;
    }
    if (new_width == g_shim.width && new_height == g_shim.height && g_shim.mapped != NULL) {
        return ONIX_SHIM_OK;
    }

    char req[256];
    char resp[4096];
    snprintf(
        req, sizeof(req),
        "{\"op\":\"RESIZE_SURFACE\",\"surface_id\":%u,\"width\":%u,\"height\":%u}\n",
        g_shim.surface_id, new_width, new_height
    );
    if (send_all(g_shim.sock_fd, req, strlen(req)) != 0) {
        return ONIX_SHIM_ERR_IO;
    }

    int new_mfd = -1;
    if (!read_op_reply_locked("RESIZE_SURFACE", resp, sizeof(resp), &new_mfd, 5000)) {
        if (new_mfd >= 0) close(new_mfd);
        return ONIX_SHIM_ERR_PROTOCOL;
    }

    bool ok_flag = false;
    uint64_t stride64 = 0;
    uint64_t bytes64 = 0;
    if (!json_get_bool(resp, "ok", &ok_flag) || !ok_flag ||
        !json_get_u64(resp, "stride", &stride64) ||
        !json_get_u64(resp, "bytes", &bytes64) ||
        new_mfd < 0 || bytes64 == 0 || bytes64 > ONIX_SHIM_MAX_SURFACE_BYTES) {
        if (new_mfd >= 0) close(new_mfd);
        return ONIX_SHIM_ERR_PROTOCOL;
    }

#if defined(__APPLE__) && defined(ONIX_SHIM_ZERO_SDK)
    off_t fsz = lseek(new_mfd, 0, SEEK_END);
    if (fsz >= 0) {
        (void)lseek(new_mfd, 0, SEEK_SET);
        if ((uint64_t)fsz < bytes64) {
            close(new_mfd);
            return ONIX_SHIM_ERR_PROTOCOL;
        }
    }
#else
    struct stat st_fd;
    if (fstat(new_mfd, &st_fd) != 0 || (uint64_t)st_fd.st_size < bytes64) {
        close(new_mfd);
        return ONIX_SHIM_ERR_PROTOCOL;
    }
#endif

    void *new_mapped = mmap(NULL, (size_t)bytes64, PROT_READ | PROT_WRITE, MAP_SHARED, new_mfd, 0);
    if (new_mapped == MAP_FAILED) {
        close(new_mfd);
        return ONIX_SHIM_ERR_MMAP;
    }

    if (g_shim.mapped) {
        munmap(g_shim.mapped, g_shim.size_bytes);
    }
    if (g_shim.memfd >= 0) {
        close(g_shim.memfd);
    }

    g_shim.mapped = (uint8_t *)new_mapped;
    g_shim.memfd = new_mfd;
    g_shim.width = new_width;
    g_shim.height = new_height;
    g_shim.stride = (uint32_t)stride64;
    g_shim.size_bytes = (size_t)bytes64;
    g_shim.resizes_completed++;
    return ONIX_SHIM_OK;
}

/* ============================================================================
 * Apple Darwin / arm64 iOS Simulator Interpose & ObjC Swizzling Layer
 * (ZERO Apple SDK headers; uses __DATA,__interpose + dlsym(RTLD_DEFAULT, ...))
 * ============================================================================ */

#ifdef __APPLE__

typedef void *onix_iosurface_ref_t;
typedef void *onix_objc_id_t;
typedef void *onix_objc_class_t;
typedef void *onix_objc_sel_t;
typedef void *onix_objc_method_t;
typedef void (*onix_objc_imp_t)(void);

#ifndef ONIX_SHIM_ZERO_SDK
/* Weak-imported Darwin framework symbols (resolved dynamically when built with an SDK) */
extern onix_iosurface_ref_t IOSurfaceCreate(const void *properties) __attribute__((weak_import));
extern int IOSurfaceLock(onix_iosurface_ref_t buffer, uint32_t options, uint32_t *seed) __attribute__((weak_import));
extern int IOSurfaceUnlock(onix_iosurface_ref_t buffer, uint32_t options, uint32_t *seed) __attribute__((weak_import));
extern void CARenderServerFlush(void *ctx) __attribute__((weak_import));

/* Clean-room Mach-O __DATA,__interpose entry */
typedef struct {
    const void *replacement;
    const void *replacee;
} onix_interpose_entry_t;

#define ONIX_DYLD_INTERPOSE(_replacement, _replacee) \
    __attribute__((used)) static const onix_interpose_entry_t \
        onix_interpose_##_replacee \
        __attribute__((section("__DATA,__interpose"))) = { \
            (const void *)(_replacement), \
            (const void *)(_replacee) \
        }
#endif /* !ONIX_SHIM_ZERO_SDK */

typedef void *(*fn_iosurface_base_t)(onix_iosurface_ref_t);
typedef size_t (*fn_iosurface_dim_t)(onix_iosurface_ref_t);
typedef int (*fn_iosurface_lock_t)(onix_iosurface_ref_t, uint32_t, uint32_t *);

typedef onix_objc_class_t (*fn_objc_getClass_t)(const char *);
typedef onix_objc_sel_t (*fn_sel_registerName_t)(const char *);
typedef onix_objc_method_t (*fn_class_getMethod_t)(onix_objc_class_t, onix_objc_sel_t);
typedef void (*fn_method_exchange_t)(onix_objc_method_t, onix_objc_method_t);
typedef onix_objc_imp_t (*fn_method_getImp_t)(onix_objc_method_t);
typedef onix_objc_imp_t (*fn_method_setImp_t)(onix_objc_method_t, onix_objc_imp_t);

static pthread_mutex_t g_apple_mu = PTHREAD_MUTEX_INITIALIZER;
static onix_iosurface_ref_t g_tracked_surface = NULL;
static fn_iosurface_base_t g_fn_iosurface_base = NULL;
static fn_iosurface_dim_t g_fn_iosurface_width = NULL;
static fn_iosurface_dim_t g_fn_iosurface_height = NULL;
static fn_iosurface_dim_t g_fn_iosurface_bpr = NULL;
static fn_iosurface_lock_t g_fn_iosurface_lock = NULL;
static fn_iosurface_lock_t g_fn_iosurface_unlock = NULL;
static void (*g_orig_catransaction_flush)(onix_objc_id_t, onix_objc_sel_t) = NULL;
static void (*g_orig_metal_present)(onix_objc_id_t, onix_objc_sel_t) = NULL;
static bool g_apple_hooks_installed = false;

static void apple_resolve_iosurface_syms(void) {
    if (!g_fn_iosurface_base) {
        g_fn_iosurface_base = (fn_iosurface_base_t)dlsym(RTLD_DEFAULT, "IOSurfaceGetBaseAddress");
    }
    if (!g_fn_iosurface_width) {
        g_fn_iosurface_width = (fn_iosurface_dim_t)dlsym(RTLD_DEFAULT, "IOSurfaceGetWidth");
    }
    if (!g_fn_iosurface_height) {
        g_fn_iosurface_height = (fn_iosurface_dim_t)dlsym(RTLD_DEFAULT, "IOSurfaceGetHeight");
    }
    if (!g_fn_iosurface_bpr) {
        g_fn_iosurface_bpr = (fn_iosurface_dim_t)dlsym(RTLD_DEFAULT, "IOSurfaceGetBytesPerRow");
    }
    if (!g_fn_iosurface_lock) {
        g_fn_iosurface_lock = (fn_iosurface_lock_t)dlsym(RTLD_DEFAULT, "IOSurfaceLock");
    }
    if (!g_fn_iosurface_unlock) {
        g_fn_iosurface_unlock = (fn_iosurface_lock_t)dlsym(RTLD_DEFAULT, "IOSurfaceUnlock");
    }
}

static void apple_present_iosurface(onix_iosurface_ref_t surface, bool already_locked) {
    if (!surface || !g_shim.initialized) return;
    apple_resolve_iosurface_syms();
    if (!g_fn_iosurface_base || !g_fn_iosurface_width ||
        !g_fn_iosurface_height || !g_fn_iosurface_bpr) {
        return;
    }

    size_t w = g_fn_iosurface_width(surface);
    size_t h = g_fn_iosurface_height(surface);
    size_t bpr = g_fn_iosurface_bpr(surface);
    if (w == 0 || h == 0 || bpr < w * 4u ||
        w > ONIX_SHIM_MAX_DIMENSION || h > ONIX_SHIM_MAX_DIMENSION) {
        return;
    }

    /* kIOSurfaceLockReadOnly == 1 */
    if (!already_locked && g_fn_iosurface_lock) {
        (void)g_fn_iosurface_lock(surface, 1u, NULL);
    }
    const uint8_t *base = (const uint8_t *)g_fn_iosurface_base(surface);
    if (base) {
        (void)onix_shim_present_bgra(base, (uint32_t)w, (uint32_t)h, (uint32_t)bpr);
    }
    if (!already_locked && g_fn_iosurface_unlock) {
        (void)g_fn_iosurface_unlock(surface, 1u, NULL);
    }
}

static void apple_drain_input_for_uievent(void) {
    onix_input_event_t ev;
    while (onix_shim_poll_input(&ev, 0) == 1) {
        if (ev.kind == ONIX_INPUT_RESIZE && ev.width > 0 && ev.height > 0) {
            (void)onix_shim_resize(ev.width, ev.height);
        }
        /*
         * Future Milestone 3+ refinement: synthesize UIEvent / IOHIDEvent
         * delivery into [UIApplication sharedApplication] via objc_msgSend.
         */
    }
}

#ifndef ONIX_SHIM_ZERO_SDK
static onix_iosurface_ref_t onix_hook_IOSurfaceCreate(const void *properties) {
    onix_iosurface_ref_t surf = IOSurfaceCreate ? IOSurfaceCreate(properties) : NULL;
    if (surf) {
        pthread_mutex_lock(&g_apple_mu);
        g_tracked_surface = surf;
        pthread_mutex_unlock(&g_apple_mu);
    }
    return surf;
}

static int onix_hook_IOSurfaceLock(onix_iosurface_ref_t buffer, uint32_t options, uint32_t *seed) {
    return IOSurfaceLock ? IOSurfaceLock(buffer, options, seed) : -1;
}

static int onix_hook_IOSurfaceUnlock(onix_iosurface_ref_t buffer, uint32_t options, uint32_t *seed) {
    /* Before releasing a write lock (options & 1 == 0), forward BGRA surface to host */
    if (buffer && (options & 1u) == 0u && g_shim.initialized) {
        pthread_mutex_lock(&g_apple_mu);
        g_tracked_surface = buffer;
        pthread_mutex_unlock(&g_apple_mu);
        apple_present_iosurface(buffer, true);
    }
    int rc = IOSurfaceUnlock ? IOSurfaceUnlock(buffer, options, seed) : 0;
    if (g_shim.initialized) {
        apple_drain_input_for_uievent();
    }
    return rc;
}

static void onix_hook_CARenderServerFlush(void *ctx) {
    if (CARenderServerFlush) {
        CARenderServerFlush(ctx);
    }
    pthread_mutex_lock(&g_apple_mu);
    onix_iosurface_ref_t surf = g_tracked_surface;
    pthread_mutex_unlock(&g_apple_mu);
    if (surf && g_shim.initialized) {
        apple_present_iosurface(surf, false);
        apple_drain_input_for_uievent();
    }
}

ONIX_DYLD_INTERPOSE(onix_hook_IOSurfaceCreate, IOSurfaceCreate);
ONIX_DYLD_INTERPOSE(onix_hook_IOSurfaceLock, IOSurfaceLock);
ONIX_DYLD_INTERPOSE(onix_hook_IOSurfaceUnlock, IOSurfaceUnlock);
ONIX_DYLD_INTERPOSE(onix_hook_CARenderServerFlush, CARenderServerFlush);
#endif /* !ONIX_SHIM_ZERO_SDK */

static void onix_swizzled_catransaction_flush(onix_objc_id_t self, onix_objc_sel_t cmd) {
    if (g_orig_catransaction_flush) {
        g_orig_catransaction_flush(self, cmd);
    }
    pthread_mutex_lock(&g_apple_mu);
    onix_iosurface_ref_t surf = g_tracked_surface;
    pthread_mutex_unlock(&g_apple_mu);
    if (surf && g_shim.initialized) {
        apple_present_iosurface(surf, false);
        apple_drain_input_for_uievent();
    }
}

static void onix_swizzled_metal_present(onix_objc_id_t self, onix_objc_sel_t cmd) {
    if (g_orig_metal_present) {
        g_orig_metal_present(self, cmd);
    }
    pthread_mutex_lock(&g_apple_mu);
    onix_iosurface_ref_t surf = g_tracked_surface;
    pthread_mutex_unlock(&g_apple_mu);
    if (surf && g_shim.initialized) {
        apple_present_iosurface(surf, false);
        apple_drain_input_for_uievent();
    }
}

static void apple_install_objc_swizzles(void) {
    pthread_mutex_lock(&g_apple_mu);
    if (g_apple_hooks_installed) {
        pthread_mutex_unlock(&g_apple_mu);
        return;
    }

    apple_resolve_iosurface_syms();

    fn_objc_getClass_t fn_get_class = (fn_objc_getClass_t)dlsym(RTLD_DEFAULT, "objc_getClass");
    fn_sel_registerName_t fn_sel_reg = (fn_sel_registerName_t)dlsym(RTLD_DEFAULT, "sel_registerName");
    fn_class_getMethod_t fn_inst_method = (fn_class_getMethod_t)dlsym(RTLD_DEFAULT, "class_getInstanceMethod");
    fn_class_getMethod_t fn_cls_method = (fn_class_getMethod_t)dlsym(RTLD_DEFAULT, "class_getClassMethod");
    fn_method_exchange_t fn_exchange = (fn_method_exchange_t)dlsym(RTLD_DEFAULT, "method_exchangeImplementations");
    fn_method_getImp_t fn_get_imp = (fn_method_getImp_t)dlsym(RTLD_DEFAULT, "method_getImplementation");
    fn_method_setImp_t fn_set_imp = (fn_method_setImp_t)dlsym(RTLD_DEFAULT, "method_setImplementation");

    (void)fn_exchange; /* Referenced for dynamic runtime discovery */

    if (fn_get_class && fn_sel_reg && fn_get_imp && fn_set_imp) {
        if (fn_cls_method) {
            onix_objc_class_t ca_tx = fn_get_class("CATransaction");
            if (ca_tx) {
                onix_objc_sel_t sel_flush = fn_sel_reg("flush");
                onix_objc_method_t m_flush = fn_cls_method(ca_tx, sel_flush);
                if (m_flush) {
                    g_orig_catransaction_flush =
                        (void (*)(onix_objc_id_t, onix_objc_sel_t))fn_get_imp(m_flush);
                    (void)fn_set_imp(m_flush, (onix_objc_imp_t)onix_swizzled_catransaction_flush);
                }
            }
        }
        if (fn_inst_method) {
            onix_objc_class_t caml = fn_get_class("CAMetalDrawable");
            if (caml) {
                onix_objc_sel_t sel_present = fn_sel_reg("present");
                onix_objc_method_t m_present = fn_inst_method(caml, sel_present);
                if (m_present) {
                    g_orig_metal_present =
                        (void (*)(onix_objc_id_t, onix_objc_sel_t))fn_get_imp(m_present);
                    (void)fn_set_imp(m_present, (onix_objc_imp_t)onix_swizzled_metal_present);
                }
            }
        }
    }

    g_apple_hooks_installed = true;
    g_shim.apple_interpose_active = true;
    pthread_mutex_unlock(&g_apple_mu);
}

#endif /* __APPLE__ */

/* ============================================================================
 * Public C11 Shim API
 * ============================================================================ */

ONIX_SHIM_API int onix_shim_init(const char *sock_path, uint32_t width, uint32_t height) {
    const char *eff_sock = (sock_path && sock_path[0]) ? sock_path : getenv(ONIX_SHIM_ENV_SOCK);
    if (!eff_sock || !eff_sock[0]) {
        return ONIX_SHIM_ERR_INVALID;
    }

    uint32_t eff_w = (width > 0) ? width : parse_env_u32(ONIX_SHIM_ENV_WIDTH, ONIX_SHIM_DEFAULT_WIDTH);
    uint32_t eff_h = (height > 0) ? height : parse_env_u32(ONIX_SHIM_ENV_HEIGHT, ONIX_SHIM_DEFAULT_HEIGHT);
    if (eff_w == 0 || eff_h == 0 || eff_w > ONIX_SHIM_MAX_DIMENSION || eff_h > ONIX_SHIM_MAX_DIMENSION) {
        return ONIX_SHIM_ERR_INVALID;
    }

    pthread_mutex_lock(&g_shim.io_mu);

    const char *v_env = getenv(ONIX_SHIM_ENV_VERBOSE);
    g_shim.verbose = (v_env && v_env[0] && strcmp(v_env, "0") != 0);

    if (g_shim.initialized) {
        if (strcmp(g_shim.sock_path, eff_sock) == 0) {
            if (g_shim.width != eff_w || g_shim.height != eff_h) {
                int rrc = resize_surface_locked(eff_w, eff_h);
                pthread_mutex_unlock(&g_shim.io_mu);
                return rrc;
            }
            pthread_mutex_unlock(&g_shim.io_mu);
            return ONIX_SHIM_OK;
        }
        cleanup_surface_locked(true);
    }

    /* Reset input ring queue on fresh connection */
    pthread_mutex_lock(&g_shim.queue_mu);
    memset(&g_shim.input_ring, 0, sizeof(g_shim.input_ring));
    pthread_mutex_unlock(&g_shim.queue_mu);

    int sfd = connect_unix_socket(eff_sock, 100);
    if (sfd < 0) {
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_CONNECT;
    }
    g_shim.sock_fd = sfd;

    char req[256];
    char resp[4096];
    snprintf(
        req, sizeof(req),
        "{\"op\":\"CREATE_SURFACE\",\"width\":%u,\"height\":%u,\"format\":\"BGRA8888\"}\n",
        eff_w, eff_h
    );
    if (send_all(g_shim.sock_fd, req, strlen(req)) != 0) {
        cleanup_surface_locked(false);
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_IO;
    }

    int mfd = -1;
    if (!read_op_reply_locked("CREATE_SURFACE", resp, sizeof(resp), &mfd, 5000)) {
        if (mfd >= 0) close(mfd);
        cleanup_surface_locked(false);
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_PROTOCOL;
    }

    bool ok_flag = false;
    uint64_t id64 = 0, stride64 = 0, bytes64 = 0;
    if (!json_get_bool(resp, "ok", &ok_flag) || !ok_flag ||
        !json_get_u64(resp, "surface_id", &id64) ||
        !json_get_u64(resp, "stride", &stride64) ||
        !json_get_u64(resp, "bytes", &bytes64) ||
        mfd < 0 || bytes64 == 0 || bytes64 > ONIX_SHIM_MAX_SURFACE_BYTES) {
        if (mfd >= 0) close(mfd);
        cleanup_surface_locked(false);
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_PROTOCOL;
    }

#if defined(__APPLE__) && defined(ONIX_SHIM_ZERO_SDK)
    off_t fsz = lseek(mfd, 0, SEEK_END);
    if (fsz >= 0) {
        (void)lseek(mfd, 0, SEEK_SET);
        if ((uint64_t)fsz < bytes64) {
            close(mfd);
            cleanup_surface_locked(false);
            pthread_mutex_unlock(&g_shim.io_mu);
            return ONIX_SHIM_ERR_PROTOCOL;
        }
    }
#else
    struct stat st_fd;
    if (fstat(mfd, &st_fd) != 0 || (uint64_t)st_fd.st_size < bytes64) {
        close(mfd);
        cleanup_surface_locked(false);
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_PROTOCOL;
    }
#endif

    void *mapped = mmap(NULL, (size_t)bytes64, PROT_READ | PROT_WRITE, MAP_SHARED, mfd, 0);
    if (mapped == MAP_FAILED) {
        close(mfd);
        cleanup_surface_locked(false);
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_MMAP;
    }

    g_shim.memfd = mfd;
    g_shim.mapped = (uint8_t *)mapped;
    g_shim.surface_id = (uint32_t)id64;
    g_shim.width = eff_w;
    g_shim.height = eff_h;
    g_shim.stride = (uint32_t)stride64;
    g_shim.size_bytes = (size_t)bytes64;
    g_shim.seq = 0;
    g_shim.frames_committed = 0;
    g_shim.resizes_completed = 0;
    snprintf(g_shim.sock_path, sizeof(g_shim.sock_path), "%s", eff_sock);
    g_shim.initialized = true;

#ifdef __APPLE__
    apple_install_objc_swizzles();
#endif

    if (g_shim.verbose) {
#if defined(__APPLE__) && defined(ONIX_SHIM_ZERO_SDK)
        char logbuf[384];
        int ln = snprintf(
            logbuf, sizeof(logbuf),
            "onix_direct_surface_shim: connected sock=%s surface_id=%u %ux%u stride=%u\n",
            g_shim.sock_path, g_shim.surface_id, g_shim.width, g_shim.height, g_shim.stride
        );
        if (ln > 0) {
            size_t wlen = (size_t)ln < sizeof(logbuf) ? (size_t)ln : (sizeof(logbuf) - 1u);
            (void)write(2, logbuf, wlen);
        }
#else
        fprintf(
            stderr,
            "onix_direct_surface_shim: connected sock=%s surface_id=%u %ux%u stride=%u\n",
            g_shim.sock_path, g_shim.surface_id, g_shim.width, g_shim.height, g_shim.stride
        );
#endif
    }

    pthread_mutex_unlock(&g_shim.io_mu);
    return ONIX_SHIM_OK;
}

ONIX_SHIM_API int onix_shim_resize(uint32_t new_width, uint32_t new_height) {
    pthread_mutex_lock(&g_shim.io_mu);
    int rc = resize_surface_locked(new_width, new_height);
    pthread_mutex_unlock(&g_shim.io_mu);
    return rc;
}

ONIX_SHIM_API int onix_shim_present_bgra(
    const uint8_t *bgra_pixels,
    uint32_t width,
    uint32_t height,
    uint32_t src_stride
) {
    if (!bgra_pixels || width == 0 || height == 0 ||
        width > ONIX_SHIM_MAX_DIMENSION || height > ONIX_SHIM_MAX_DIMENSION) {
        return ONIX_SHIM_ERR_INVALID;
    }

    uint32_t row_bytes = width * 4u;
    uint32_t eff_src_stride = (src_stride == 0) ? row_bytes : src_stride;
    if (eff_src_stride < row_bytes) {
        return ONIX_SHIM_ERR_INVALID;
    }

    pthread_mutex_lock(&g_shim.io_mu);
    if (!g_shim.initialized || g_shim.sock_fd < 0 || !g_shim.mapped) {
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_NOT_INIT;
    }

    if (width != g_shim.width || height != g_shim.height) {
        int rrc = resize_surface_locked(width, height);
        if (rrc != ONIX_SHIM_OK) {
            pthread_mutex_unlock(&g_shim.io_mu);
            return rrc;
        }
    }

    if ((size_t)g_shim.stride < (size_t)row_bytes ||
        (size_t)g_shim.stride * (size_t)height > g_shim.size_bytes) {
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_PROTOCOL;
    }

    if (eff_src_stride == g_shim.stride) {
        memcpy(g_shim.mapped, bgra_pixels, (size_t)g_shim.stride * (size_t)height);
    } else {
        for (uint32_t y = 0; y < height; y++) {
            memcpy(
                g_shim.mapped + (size_t)y * (size_t)g_shim.stride,
                bgra_pixels + (size_t)y * (size_t)eff_src_stride,
                row_bytes
            );
        }
    }

    __atomic_thread_fence(__ATOMIC_RELEASE);

    uint64_t next_seq = g_shim.seq + 1u;
    char req[256];
    char resp[4096];
    snprintf(
        req, sizeof(req),
        "{\"op\":\"COMMIT_SURFACE\",\"surface_id\":%u,\"seq\":%llu,\"damage\":[0,0,%u,%u]}\n",
        g_shim.surface_id, (unsigned long long)next_seq, width, height
    );
    if (send_all(g_shim.sock_fd, req, strlen(req)) != 0) {
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_IO;
    }

    if (!read_op_reply_locked("COMMIT_SURFACE", resp, sizeof(resp), NULL, 15000)) {
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_PROTOCOL;
    }

    bool ok_flag = false;
    if (!json_get_bool(resp, "ok", &ok_flag) || !ok_flag) {
        pthread_mutex_unlock(&g_shim.io_mu);
        return ONIX_SHIM_ERR_PROTOCOL;
    }

    g_shim.seq = next_seq;
    g_shim.frames_committed++;
    pthread_mutex_unlock(&g_shim.io_mu);
    return ONIX_SHIM_OK;
}

ONIX_SHIM_API int onix_shim_poll_input(onix_input_event_t *out_event, int timeout_ms) {
    if (!out_event) {
        return ONIX_SHIM_ERR_INVALID;
    }

    if (dequeue_input_event(out_event)) {
        return 1;
    }

    uint64_t deadline = (timeout_ms > 0) ? (now_monotonic_ms() + (uint64_t)timeout_ms) : 0;

    for (;;) {
        pthread_mutex_lock(&g_shim.io_mu);
        bool active = (g_shim.initialized && g_shim.sock_fd >= 0);
        if (!active) {
            pthread_mutex_unlock(&g_shim.io_mu);
            return ONIX_SHIM_ERR_NOT_INIT;
        }

        int slice_ms = 0;
        if (timeout_ms > 0) {
            uint64_t now = now_monotonic_ms();
            if (now < deadline) {
                uint64_t rem = deadline - now;
                slice_ms = (rem > 25u) ? 25 : (int)rem;
            }
        }
        drain_socket_input_locked(slice_ms);
        pthread_mutex_unlock(&g_shim.io_mu);

        if (dequeue_input_event(out_event)) {
            return 1;
        }
        if (timeout_ms <= 0 || now_monotonic_ms() >= deadline) {
            return 0;
        }
    }
}

ONIX_SHIM_API int onix_shim_shutdown(void) {
    pthread_mutex_lock(&g_shim.io_mu);
    cleanup_surface_locked(true);
    pthread_mutex_unlock(&g_shim.io_mu);
    return ONIX_SHIM_OK;
}

ONIX_SHIM_API int onix_shim_get_stats(onix_shim_stats_t *out_stats) {
    if (!out_stats) {
        return ONIX_SHIM_ERR_INVALID;
    }
    memset(out_stats, 0, sizeof(*out_stats));
    out_stats->abi_version = ONIX_SHIM_ABI_VERSION;

    pthread_mutex_lock(&g_shim.io_mu);
    out_stats->surface_id = g_shim.surface_id;
    out_stats->width = g_shim.width;
    out_stats->height = g_shim.height;
    out_stats->stride = g_shim.stride;
    out_stats->frames_committed = g_shim.frames_committed;
    out_stats->resizes_completed = g_shim.resizes_completed;
    out_stats->connected = g_shim.initialized ? 1u : 0u;
    out_stats->apple_interpose_active = g_shim.apple_interpose_active ? 1u : 0u;
    pthread_mutex_lock(&g_shim.queue_mu);
    out_stats->input_events_received = g_shim.input_ring.received;
    out_stats->input_events_dropped = g_shim.input_ring.dropped;
    pthread_mutex_unlock(&g_shim.queue_mu);
    pthread_mutex_unlock(&g_shim.io_mu);
    return ONIX_SHIM_OK;
}

/* ============================================================================
 * Automatic Activation via __attribute__((constructor)) / ((destructor))
 * ============================================================================ */

__attribute__((constructor))
static void onix_shim_auto_constructor(void) {
    const char *no_auto = getenv(ONIX_SHIM_ENV_NO_AUTO_INIT);
    if (no_auto && no_auto[0] != '\0' && strcmp(no_auto, "0") != 0) {
        return;
    }
    const char *sock = getenv(ONIX_SHIM_ENV_SOCK);
    if (!sock || !sock[0]) {
        return;
    }
    uint32_t w = parse_env_u32(ONIX_SHIM_ENV_WIDTH, ONIX_SHIM_DEFAULT_WIDTH);
    uint32_t h = parse_env_u32(ONIX_SHIM_ENV_HEIGHT, ONIX_SHIM_DEFAULT_HEIGHT);
    (void)onix_shim_init(sock, w, h);
}

__attribute__((destructor))
static void onix_shim_auto_destructor(void) {
    (void)onix_shim_shutdown();
}
