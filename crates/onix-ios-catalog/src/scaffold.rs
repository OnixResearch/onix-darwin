// SPDX-License-Identifier: Apache-2.0
//! SwiftUI iPad demo scaffolder (`scaffold-demo`) and Zero-SDK pure-C arm64 iOS Simulator
//! GUI scaffolder (`scaffold-c-gui`).

use crate::error::{
    CATALOG_SCHEMA, CatalogError, DEFAULT_IOS_VERSION, DEFAULT_TARGET_TRIPLE,
    DIRECT_SURFACE_PROTOCOL, VERSION, abs_path, sanitize_swift_ident,
};
use crate::macho::write_plist_dict;
use serde_json::{Value, json};
use std::fs;

fn dir_is_non_empty(path: &std::path::Path) -> bool {
    match fs::read_dir(path) {
        Ok(mut rd) => rd.next().is_some(),
        Err(_) => false,
    }
}

pub fn scaffold_demo_project(
    out_dir: &str,
    name: Option<&str>,
    bundle_id: Option<&str>,
    force: bool,
) -> Result<Value, CatalogError> {
    let out_abs = abs_path(out_dir);
    let default_name = out_abs
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "SwiftHelloiPad".to_string());
    let app_name = sanitize_swift_ident(name.unwrap_or(&default_name));
    let resolved_bundle_id = bundle_id
        .map(String::from)
        .unwrap_or_else(|| format!("dev.onixos.{}", app_name.to_ascii_lowercase()));

    if out_abs.exists() && dir_is_non_empty(&out_abs) && !force {
        return Err(CatalogError::new(
            format!(
                "Output directory '{}' already exists and is not empty (pass --force to overwrite).",
                out_abs.display()
            ),
            1,
        ));
    }

    let sources_dir = out_abs.join("Sources");
    fs::create_dir_all(&sources_dir).map_err(|e| {
        CatalogError::new(
            format!("Failed to create directory '{}': {e}", sources_dir.display()),
            1,
        )
    })?;

    let package_swift_path = out_abs.join("Package.swift");
    let info_plist_path = out_abs.join("Info.plist");
    let app_swift_path = sources_dir.join(format!("{app_name}.swift"));

    let package_swift = format!(
        r#"// swift-tools-version: 5.9
// SPDX-License-Identifier: Apache-2.0
import PackageDescription

let package = Package(
    name: "{app_name}",
    platforms: [
        .iOS(.v17)
    ],
    products: [
        .executable(name: "{app_name}", targets: ["{app_name}"])
    ],
    targets: [
        .executableTarget(
            name: "{app_name}",
            path: "Sources"
        )
    ]
)
"#
    );

    let app_swift = format!(
        r#"// SPDX-License-Identifier: Apache-2.0
import SwiftUI

@main
struct {app_name}App: App {{
    var body: some Scene {{
        WindowGroup {{
            ContentView()
        }}
    }}
}}

struct ContentView: View {{
    @State private var tapCount: Int = 0
    @State private var selectedSection: String? = "Overview"

    private let sections = ["Overview", "Stage Manager", "Environment"]

    var body: some View {{
        NavigationSplitView {{
            List(sections, id: \.self, selection: $selectedSection) {{ item in
                Label(item, systemImage: iconName(for: item))
            }}
            .navigationTitle("{app_name}")
        }} detail: {{
            VStack(spacing: 20) {{
                Image(systemName: "ipad.landscape")
                    .font(.system(size: 56))
                    .foregroundStyle(.tint)

                Text("Hello from {app_name}")
                    .font(.largeTitle.bold())

                Text("Built with SwiftUI for OnixOS iPadOS / iOS")
                    .font(.headline)
                    .foregroundStyle(.secondary)

                Text("Active section: \(selectedSection ?? "Overview")")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)

                Button {{
                    tapCount += 1
                }} label: {{
                    Label("Tap Count: \(tapCount)", systemImage: "plus.circle.fill")
                        .font(.title3.weight(.semibold))
                        .padding(.horizontal, 18)
                        .padding(.vertical, 10)
                }}
                .buttonStyle(.borderedProminent)
            }}
            .padding(32)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .navigationTitle(selectedSection ?? "Overview")
        }}
    }}

    private func iconName(for section: String) -> String {{
        switch section {{
        case "Stage Manager":
            return "macwindow.on.rectangle"
        case "Environment":
            return "cpu"
        default:
            return "sparkles"
        }}
    }}
}}
"#
    );

    let mut scene_manifest = plist::Dictionary::new();
    scene_manifest.insert(
        "UIApplicationSupportsMultipleScenes".to_string(),
        plist::Value::Boolean(true),
    );
    scene_manifest.insert(
        "UISceneConfigurations".to_string(),
        plist::Value::Dictionary(plist::Dictionary::new()),
    );

    let mut plist_dict = plist::Dictionary::new();
    plist_dict.insert(
        "CFBundleDevelopmentRegion".to_string(),
        plist::Value::String("en".to_string()),
    );
    plist_dict.insert(
        "CFBundleDisplayName".to_string(),
        plist::Value::String(app_name.clone()),
    );
    plist_dict.insert(
        "CFBundleExecutable".to_string(),
        plist::Value::String(app_name.clone()),
    );
    plist_dict.insert(
        "CFBundleIdentifier".to_string(),
        plist::Value::String(resolved_bundle_id.clone()),
    );
    plist_dict.insert(
        "CFBundleInfoDictionaryVersion".to_string(),
        plist::Value::String("6.0".to_string()),
    );
    plist_dict.insert(
        "CFBundleName".to_string(),
        plist::Value::String(app_name.clone()),
    );
    plist_dict.insert(
        "CFBundlePackageType".to_string(),
        plist::Value::String("APPL".to_string()),
    );
    plist_dict.insert(
        "CFBundleShortVersionString".to_string(),
        plist::Value::String("0.1.0".to_string()),
    );
    plist_dict.insert(
        "CFBundleVersion".to_string(),
        plist::Value::String("1".to_string()),
    );
    plist_dict.insert(
        "LSRequiresIPhoneOS".to_string(),
        plist::Value::Boolean(true),
    );
    plist_dict.insert(
        "MinimumOSVersion".to_string(),
        plist::Value::String("17.0".to_string()),
    );
    plist_dict.insert(
        "UIDeviceFamily".to_string(),
        plist::Value::Array(vec![plist::Value::from(1i64), plist::Value::from(2i64)]),
    );
    plist_dict.insert(
        "UIRequiresFullScreen".to_string(),
        plist::Value::Boolean(false),
    );
    plist_dict.insert(
        "UILaunchScreen".to_string(),
        plist::Value::Dictionary(plist::Dictionary::new()),
    );
    plist_dict.insert(
        "UIApplicationSceneManifest".to_string(),
        plist::Value::Dictionary(scene_manifest),
    );
    plist_dict.insert(
        "UISupportedInterfaceOrientations".to_string(),
        plist::Value::Array(vec![
            plist::Value::String("UIInterfaceOrientationPortrait".to_string()),
            plist::Value::String("UIInterfaceOrientationLandscapeLeft".to_string()),
            plist::Value::String("UIInterfaceOrientationLandscapeRight".to_string()),
        ]),
    );
    plist_dict.insert(
        "UISupportedInterfaceOrientations~ipad".to_string(),
        plist::Value::Array(vec![
            plist::Value::String("UIInterfaceOrientationPortrait".to_string()),
            plist::Value::String("UIInterfaceOrientationPortraitUpsideDown".to_string()),
            plist::Value::String("UIInterfaceOrientationLandscapeLeft".to_string()),
            plist::Value::String("UIInterfaceOrientationLandscapeRight".to_string()),
        ]),
    );

    fs::write(&package_swift_path, package_swift).map_err(|e| {
        CatalogError::new(
            format!("Failed to write '{}': {e}", package_swift_path.display()),
            1,
        )
    })?;
    fs::write(&app_swift_path, app_swift).map_err(|e| {
        CatalogError::new(
            format!("Failed to write '{}': {e}", app_swift_path.display()),
            1,
        )
    })?;
    write_plist_dict(&info_plist_path, &plist_dict, false)?;

    let out_str = out_abs.to_string_lossy().into_owned();
    Ok(json!({
        "ok": true,
        "schema": CATALOG_SCHEMA,
        "action": "scaffold-demo",
        "name": app_name,
        "bundle_id": resolved_bundle_id,
        "out_dir": out_str,
        "files": [
            package_swift_path.to_string_lossy(),
            info_plist_path.to_string_lossy(),
            app_swift_path.to_string_lossy(),
        ],
        "next_command": format!("onix-ios build-app {out_str} --scheme {app_name} --install --run"),
    }))
}

pub fn render_c_gui_source(app_name: &str, bundle_id: &str, width: i64, height: i64) -> String {
    let tmpl = r#"/*
 * __APP_NAME__.c
 *
 * SPDX-License-Identifier: Apache-2.0
 *
 * Clean-room zero-SDK pure-C arm64-apple-ios17.0-simulator GUI app speaking
 * `onix-direct-surface-v1` (SCM_RIGHTS memfd zero-copy BGRA8888 surface +
 * async INPUT_EVENT handling). Compiles on Linux with `clang` + `ld64.lld`
 * and zero Apple SDK headers; runs in ~110 ms with zero SpringBoard via:
 *   onix-ios-direct-exec run-with-surface __APP_NAME__.app
 */

typedef __UINT8_TYPE__   uint8_t;
typedef __UINT16_TYPE__  uint16_t;
typedef __UINT32_TYPE__  uint32_t;
typedef __UINT64_TYPE__  uint64_t;
typedef __INT32_TYPE__   int32_t;
typedef __INT64_TYPE__   int64_t;
typedef __SIZE_TYPE__    size_t;
typedef __PTRDIFF_TYPE__ ssize_t;

#define NULL ((void *)0)

/* Darwin arm64 ABI constants (zero Apple SDK headers required) */
#define DARWIN_AF_UNIX     1
#define DARWIN_SOCK_STREAM 1
#define DARWIN_SOL_SOCKET  0xffff
#define DARWIN_SCM_RIGHTS  1
#define DARWIN_PROT_READ   1
#define DARWIN_PROT_WRITE  2
#define DARWIN_MAP_SHARED  1
#define DARWIN_MAP_FAILED  ((void *)(int64_t)-1)
#define DARWIN_POLLIN      0x0001
#define DARWIN_EINTR       4

#define DEFAULT_WIDTH      __WIDTH__u
#define DEFAULT_HEIGHT     __HEIGHT__u
#define DEFAULT_FRAMES     120u
#define MAX_SURFACE_DIM    4096u
#define LINE_BUF_CAP       4096u

struct darwin_sockaddr_un {
    uint8_t sun_len;
    uint8_t sun_family;
    char    sun_path[104];
};

struct darwin_iovec {
    void   *iov_base;
    size_t  iov_len;
};

struct darwin_msghdr {
    void                *msg_name;
    uint32_t             msg_namelen;
    uint32_t             _pad0;
    struct darwin_iovec *msg_iov;
    int                  msg_iovlen;
    int                  _pad1;
    void                *msg_control;
    uint32_t             msg_controllen;
    int                  msg_flags;
};

struct darwin_cmsghdr {
    uint32_t cmsg_len;
    int      cmsg_level;
    int      cmsg_type;
};

struct darwin_pollfd {
    int   fd;
    short events;
    short revents;
};

/* Standard POSIX symbols resolved at runtime from /usr/lib/libSystem.B.dylib */
extern char   *getenv(const char *name);
extern int     socket(int domain, int type, int protocol);
extern int     connect(int fd, const void *addr, uint32_t addrlen);
extern int     close(int fd);
extern ssize_t write(int fd, const void *buf, size_t count);
extern ssize_t recvmsg(int fd, struct darwin_msghdr *msg, int flags);
extern int     poll(struct darwin_pollfd *fds, uint32_t nfds, int timeout_ms);
extern void   *mmap(void *addr, size_t len, int prot, int flags, int fd, int64_t offset);
extern int     munmap(void *addr, size_t len);
extern int     usleep(uint32_t usec);
extern void   *memcpy(void *dst, const void *src, size_t n);
extern void   *memset(void *dst, int c, size_t n);
extern size_t  strlen(const char *s);
extern char   *strstr(const char *haystack, const char *needle);
extern int     snprintf(char *buf, size_t size, const char *fmt, ...);
extern long    strtol(const char *nptr, char **endptr, int base);
extern int    *__error(void);

struct surface_ctx {
    int      sock_fd;
    int      mem_fd;
    uint8_t *pixels;
    size_t   mapped_bytes;
    uint32_t surface_id;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t seq;
    int32_t  pointer_x;
    int32_t  pointer_y;
    uint32_t tap_count;
    uint32_t pulse_frames;
    int      quit_requested;
    uint32_t pending_resize_w;
    uint32_t pending_resize_h;
};

static void write_stdout(const char *msg) {
    if (!msg) return;
    (void)write(1, msg, strlen(msg));
}

static int send_all(int fd, const char *buf, size_t len) {
    size_t sent = 0;
    while (sent < len) {
        ssize_t n = write(fd, buf + sent, len - sent);
        if (n < 0) {
            if (*__error() == DARWIN_EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        sent += (size_t)n;
    }
    return 0;
}

static int connect_unix(const char *path) {
    if (!path || !path[0]) return -1;
    size_t path_len = strlen(path);
    if (path_len >= sizeof(((struct darwin_sockaddr_un *)0)->sun_path)) {
        return -1;
    }
    int fd = socket(DARWIN_AF_UNIX, DARWIN_SOCK_STREAM, 0);
    if (fd < 0) return -1;

    struct darwin_sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = DARWIN_AF_UNIX;
    addr.sun_len = (uint8_t)(2u + path_len + 1u);
    memcpy(addr.sun_path, path, path_len);

    if (connect(fd, &addr, (uint32_t)addr.sun_len) < 0) {
        close(fd);
        return -1;
    }
    return fd;
}

/*
 * Read one newline-delimited JSON line, capturing any attached SCM_RIGHTS fd.
 * Returns: >0 line length, 0 EOF, -1 error, -2 poll timeout.
 */
static ssize_t recv_line_with_fd(int sock_fd, char *out, size_t cap, int *out_fd, int timeout_ms) {
    if (out_fd) *out_fd = -1;
    if (cap < 2u) return -1;

    size_t pos = 0;
    for (;;) {
        if (timeout_ms >= 0) {
            struct darwin_pollfd pfd;
            pfd.fd = sock_fd;
            pfd.events = DARWIN_POLLIN;
            pfd.revents = 0;
            int prc = poll(&pfd, 1u, pos == 0 ? timeout_ms : 250);
            if (prc == 0) {
                if (pos == 0) return -2;
                if (out_fd && *out_fd >= 0) {
                    close(*out_fd);
                    *out_fd = -1;
                }
                return -1;
            }
            if (prc < 0) {
                if (*__error() == DARWIN_EINTR) continue;
                if (out_fd && *out_fd >= 0) {
                    close(*out_fd);
                    *out_fd = -1;
                }
                return -1;
            }
        }

        char ch = 0;
        struct darwin_iovec iov;
        iov.iov_base = &ch;
        iov.iov_len = 1u;

        uint8_t ctrl[64];
        memset(ctrl, 0, sizeof(ctrl));

        struct darwin_msghdr msg;
        memset(&msg, 0, sizeof(msg));
        msg.msg_iov = &iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl;
        msg.msg_controllen = (uint32_t)sizeof(ctrl);

        ssize_t n = recvmsg(sock_fd, &msg, 0);
        if (n < 0) {
            if (*__error() == DARWIN_EINTR) continue;
            if (out_fd && *out_fd >= 0) {
                close(*out_fd);
                *out_fd = -1;
            }
            return -1;
        }

        size_t off = 0;
        while (off + sizeof(struct darwin_cmsghdr) <= (size_t)msg.msg_controllen) {
            struct darwin_cmsghdr chdr;
            memcpy(&chdr, ctrl + off, sizeof(chdr));
            if (chdr.cmsg_len < sizeof(struct darwin_cmsghdr) ||
                off + (size_t)chdr.cmsg_len > (size_t)msg.msg_controllen) {
                break;
            }
            if (chdr.cmsg_level == DARWIN_SOL_SOCKET && chdr.cmsg_type == DARWIN_SCM_RIGHTS) {
                size_t data_off = off + sizeof(struct darwin_cmsghdr);
                size_t data_len = (size_t)chdr.cmsg_len - sizeof(struct darwin_cmsghdr);
                size_t nfds = data_len / sizeof(int);
                for (size_t i = 0; i < nfds; i++) {
                    int rfd = -1;
                    memcpy(&rfd, ctrl + data_off + i * sizeof(int), sizeof(int));
                    if (out_fd && *out_fd < 0) {
                        *out_fd = rfd;
                    } else if (rfd >= 0) {
                        close(rfd);
                    }
                }
            }
            off += ((size_t)chdr.cmsg_len + 3u) & ~(size_t)3u;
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
        if (pos + 1u >= cap) {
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

static int parse_json_int(const char *line, const char *key, int64_t *out_val) {
    char pat[64];
    int n = snprintf(pat, sizeof(pat), "\"%s\":", key);
    if (n <= 0 || (size_t)n >= sizeof(pat)) return 0;
    const char *p = strstr(line, pat);
    if (!p) return 0;
    p += (size_t)n;
    while (*p == ' ' || *p == '\t') p++;
    if ((*p < '0' || *p > '9') && *p != '-') return 0;
    char *end = NULL;
    long v = strtol(p, &end, 10);
    if (end == p) return 0;
    *out_val = (int64_t)v;
    return 1;
}

static void handle_input_event(struct surface_ctx *ctx, const char *line) {
    if (strstr(line, "\"quit\"") != NULL) {
        ctx->quit_requested = 1;
        return;
    }
    int64_t x = 0;
    int64_t y = 0;
    if (parse_json_int(line, "x", &x) && parse_json_int(line, "y", &y)) {
        if (x >= 0 && x < (int64_t)ctx->width) ctx->pointer_x = (int32_t)x;
        if (y >= 0 && y < (int64_t)ctx->height) ctx->pointer_y = (int32_t)y;
    }
    if (strstr(line, "\"mouse_down\"") != NULL ||
        strstr(line, "\"touch\"") != NULL ||
        strstr(line, "\"key_down\"") != NULL) {
        ctx->tap_count++;
        ctx->pulse_frames = 24u;
    }
    if (strstr(line, "\"resize\"") != NULL) {
        int64_t rw = 0;
        int64_t rh = 0;
        if (parse_json_int(line, "width", &rw) && parse_json_int(line, "height", &rh) &&
            rw >= 64 && rh >= 64 && rw <= (int64_t)MAX_SURFACE_DIM && rh <= (int64_t)MAX_SURFACE_DIM) {
            ctx->pending_resize_w = (uint32_t)rw;
            ctx->pending_resize_h = (uint32_t)rh;
        }
    }
}

static int wait_reply_line(struct surface_ctx *ctx, char *line, size_t cap, int *out_fd, int timeout_ms) {
    for (int tries = 0; tries < 32; tries++) {
        int fd = -1;
        ssize_t n = recv_line_with_fd(ctx->sock_fd, line, cap, &fd, timeout_ms);
        if (n <= 0) {
            if (fd >= 0) close(fd);
            return -1;
        }
        if (strstr(line, "\"INPUT_EVENT\"") != NULL) {
            if (fd >= 0) close(fd);
            handle_input_event(ctx, line);
            continue;
        }
        if (out_fd) {
            *out_fd = fd;
        } else if (fd >= 0) {
            close(fd);
        }
        return 0;
    }
    return -1;
}

static void drain_input_events(struct surface_ctx *ctx) {
    char line[LINE_BUF_CAP];
    for (int i = 0; i < 16; i++) {
        int fd = -1;
        ssize_t n = recv_line_with_fd(ctx->sock_fd, line, sizeof(line), &fd, 0);
        if (fd >= 0) close(fd);
        if (n == -2) break;
        if (n <= 0) {
            ctx->quit_requested = 1;
            break;
        }
        if (strstr(line, "\"INPUT_EVENT\"") != NULL) {
            handle_input_event(ctx, line);
        }
    }
}

static int create_or_resize_surface(struct surface_ctx *ctx, uint32_t w, uint32_t h, int is_resize) {
    char req[256];
    int n = 0;
    if (is_resize) {
        n = snprintf(
            req, sizeof(req),
            "{\"op\":\"RESIZE_SURFACE\",\"surface_id\":%u,\"width\":%u,\"height\":%u}\n",
            ctx->surface_id, w, h
        );
    } else {
        n = snprintf(
            req, sizeof(req),
            "{\"op\":\"CREATE_SURFACE\",\"width\":%u,\"height\":%u,\"format\":\"BGRA8888\"}\n",
            w, h
        );
    }
    if (n <= 0 || (size_t)n >= sizeof(req)) return -1;
    if (send_all(ctx->sock_fd, req, (size_t)n) != 0) return -1;

    char reply[LINE_BUF_CAP];
    int new_fd = -1;
    if (wait_reply_line(ctx, reply, sizeof(reply), &new_fd, 5000) != 0) return -1;
    if (new_fd < 0 || strstr(reply, "\"ok\":true") == NULL) {
        if (new_fd >= 0) close(new_fd);
        return -1;
    }

    int64_t sid = (int64_t)ctx->surface_id;
    int64_t stride = (int64_t)(w * 4u);
    int64_t bytes = (int64_t)((uint64_t)w * (uint64_t)h * 4u);
    (void)parse_json_int(reply, "surface_id", &sid);
    (void)parse_json_int(reply, "stride", &stride);
    (void)parse_json_int(reply, "bytes", &bytes);
    if (stride <= 0 || bytes <= 0) {
        close(new_fd);
        return -1;
    }

    void *mapped = mmap(NULL, (size_t)bytes, DARWIN_PROT_READ | DARWIN_PROT_WRITE, DARWIN_MAP_SHARED, new_fd, 0);
    if (mapped == DARWIN_MAP_FAILED) {
        close(new_fd);
        return -1;
    }

    if (ctx->pixels && ctx->mapped_bytes > 0u) {
        munmap(ctx->pixels, ctx->mapped_bytes);
    }
    if (ctx->mem_fd >= 0) {
        close(ctx->mem_fd);
    }

    ctx->mem_fd = new_fd;
    ctx->pixels = (uint8_t *)mapped;
    ctx->mapped_bytes = (size_t)bytes;
    ctx->surface_id = (uint32_t)sid;
    ctx->width = w;
    ctx->height = h;
    ctx->stride = (uint32_t)stride;
    return 0;
}

static inline void put_bgra(uint8_t *row, uint32_t x, uint8_t b, uint8_t g, uint8_t r) {
    uint32_t off = x * 4u;
    row[off + 0u] = b;
    row[off + 1u] = g;
    row[off + 2u] = r;
    row[off + 3u] = 0xffu;
}

/* Paint a clean animated BGRA8888 UI card with live pointer & tap feedback. */
static void paint_ui_card(const struct surface_ctx *ctx, uint32_t frame) {
    uint32_t w = ctx->width;
    uint32_t h = ctx->height;
    uint32_t pad_x = w / 10u;
    uint32_t pad_y = h / 10u;
    uint32_t card_x0 = pad_x;
    uint32_t card_y0 = pad_y;
    uint32_t card_x1 = w - pad_x;
    uint32_t card_y1 = h - pad_y;
    uint32_t card_w = (card_x1 > card_x0) ? (card_x1 - card_x0) : 1u;

    uint32_t bar_x0 = card_x0 + 28u;
    uint32_t bar_x1 = (card_x1 > 28u) ? (card_x1 - 28u) : card_x1;
    uint32_t bar_y0 = card_y0 + 96u;
    uint32_t bar_y1 = bar_y0 + 22u;
    uint32_t bar_w = (bar_x1 > bar_x0) ? (bar_x1 - bar_x0) : 1u;
    uint32_t sweep = (frame * 6u) % (bar_w + 1u);

    uint32_t pulse_boost = ctx->pulse_frames * 4u;

    for (uint32_t y = 0; y < h; y++) {
        uint8_t *row = ctx->pixels + (size_t)y * (size_t)ctx->stride;
        uint8_t bg_r = (uint8_t)(14u + (y * 16u) / (h ? h : 1u));
        uint8_t bg_g = (uint8_t)(19u + (y * 22u) / (h ? h : 1u));
        uint8_t bg_b = (uint8_t)(32u + (y * 34u) / (h ? h : 1u));

        for (uint32_t x = 0; x < w; x++) {
            uint8_t r = bg_r;
            uint8_t g = bg_g;
            uint8_t b = bg_b;

            if (x >= card_x0 && x < card_x1 && y >= card_y0 && y < card_y1) {
                int on_border = (x < card_x0 + 2u || x + 2u >= card_x1 ||
                                 y < card_y0 + 2u || y + 2u >= card_y1);
                if (on_border) {
                    r = (uint8_t)(72u + (pulse_boost > 120u ? 120u : pulse_boost));
                    g = 196u;
                    b = 248u;
                } else if (y < card_y0 + 44u) {
                    /* Animated cyan-to-indigo header accent bar */
                    uint32_t rel = ((x - card_x0) + frame * 3u) % card_w;
                    r = (uint8_t)(38u + (rel * 92u) / card_w);
                    g = (uint8_t)(112u + (rel * 86u) / card_w);
                    b = (uint8_t)(210u + (rel * 40u) / card_w);
                } else if (x >= bar_x0 && x < bar_x1 && y >= bar_y0 && y < bar_y1) {
                    /* Animated progress rail */
                    if (x - bar_x0 <= sweep) {
                        r = 56u;
                        g = 224u;
                        b = 188u;
                    } else {
                        r = 38u;
                        g = 48u;
                        b = 68u;
                    }
                } else {
                    /* Elevated card body with subtle animated grid tiles */
                    uint32_t gx = (x - card_x0) / 32u;
                    uint32_t gy = (y - card_y0) / 32u;
                    uint8_t shade = (uint8_t)(((gx + gy + (ctx->tap_count & 3u)) & 1u) ? 28u : 24u);
                    r = shade;
                    g = (uint8_t)(shade + 7u);
                    b = (uint8_t)(shade + 18u);
                }
            }

            /* Interactive pointer indicator & tap ripple */
            int32_t dx = (int32_t)x - ctx->pointer_x;
            int32_t dy = (int32_t)y - ctx->pointer_y;
            uint32_t d2 = (uint32_t)(dx * dx + dy * dy);
            if (d2 <= 64u) {
                r = 250u;
                g = 214u;
                b = 92u;
            } else if (ctx->pulse_frames > 0u) {
                uint32_t rad = (25u - ctx->pulse_frames) * 3u;
                uint32_t inner = (rad > 3u) ? (rad - 3u) * (rad - 3u) : 0u;
                uint32_t outer = (rad + 2u) * (rad + 2u);
                if (d2 >= inner && d2 <= outer) {
                    r = 120u;
                    g = 240u;
                    b = 255u;
                }
            }

            put_bgra(row, x, b, g, r);
        }
    }
}

static int commit_surface(struct surface_ctx *ctx) {
    ctx->seq++;
    char req[256];
    int n = snprintf(
        req, sizeof(req),
        "{\"op\":\"COMMIT_SURFACE\",\"surface_id\":%u,\"seq\":%u,\"damage\":[0,0,%u,%u]}\n",
        ctx->surface_id, ctx->seq, ctx->width, ctx->height
    );
    if (n <= 0 || (size_t)n >= sizeof(req)) return -1;
    if (send_all(ctx->sock_fd, req, (size_t)n) != 0) return -1;

    char reply[LINE_BUF_CAP];
    if (wait_reply_line(ctx, reply, sizeof(reply), NULL, 5000) != 0) return -1;
    return strstr(reply, "\"ok\":true") != NULL ? 0 : -1;
}

static uint32_t env_u32(const char *name, uint32_t fallback, uint32_t max_val) {
    const char *v = getenv(name);
    if (!v || !v[0]) return fallback;
    char *end = NULL;
    long parsed = strtol(v, &end, 10);
    if (end == v || parsed < 0) return fallback;
    if ((uint64_t)parsed > (uint64_t)max_val) return max_val;
    return (uint32_t)parsed;
}

int main(void) {
    const char *sock_path = getenv("ONIX_DIRECT_SURFACE_SOCK");
    if (!sock_path || !sock_path[0]) {
        write_stdout("__APP_NAME__ (__BUNDLE_ID__): set ONIX_DIRECT_SURFACE_SOCK or launch via onix-ios-direct-exec run-with-surface.\n");
        return 0;
    }

    uint32_t init_w = env_u32("ONIX_DIRECT_SURFACE_W", DEFAULT_WIDTH, MAX_SURFACE_DIM);
    uint32_t init_h = env_u32("ONIX_DIRECT_SURFACE_H", DEFAULT_HEIGHT, MAX_SURFACE_DIM);
    uint32_t max_frames = env_u32("ONIX_DIRECT_SURFACE_FRAMES", DEFAULT_FRAMES, 1000000u);
    if (init_w < 64u) init_w = DEFAULT_WIDTH;
    if (init_h < 64u) init_h = DEFAULT_HEIGHT;

    struct surface_ctx ctx;
    memset(&ctx, 0, sizeof(ctx));
    ctx.sock_fd = connect_unix(sock_path);
    ctx.mem_fd = -1;
    ctx.pointer_x = (int32_t)(init_w / 2u);
    ctx.pointer_y = (int32_t)(init_h / 2u);
    if (ctx.sock_fd < 0) {
        write_stdout("__APP_NAME__: failed to connect to ONIX_DIRECT_SURFACE_SOCK.\n");
        return 1;
    }

    if (create_or_resize_surface(&ctx, init_w, init_h, 0) != 0) {
        close(ctx.sock_fd);
        return 1;
    }

    uint32_t frame = 0;
    while (!ctx.quit_requested && (max_frames == 0u || frame < max_frames)) {
        drain_input_events(&ctx);
        if (ctx.quit_requested) break;

        if (ctx.pending_resize_w > 0u && ctx.pending_resize_h > 0u) {
            uint32_t nw = ctx.pending_resize_w;
            uint32_t nh = ctx.pending_resize_h;
            ctx.pending_resize_w = 0u;
            ctx.pending_resize_h = 0u;
            if (create_or_resize_surface(&ctx, nw, nh, 1) != 0) break;
        }

        paint_ui_card(&ctx, frame);
        if (commit_surface(&ctx) != 0) break;

        if (ctx.pulse_frames > 0u) ctx.pulse_frames--;
        frame++;
        (void)usleep(16000u);
    }

    char destroy_req[128];
    int dn = snprintf(
        destroy_req, sizeof(destroy_req),
        "{\"op\":\"DESTROY_SURFACE\",\"surface_id\":%u}\n",
        ctx.surface_id
    );
    if (dn > 0 && (size_t)dn < sizeof(destroy_req)) {
        (void)send_all(ctx.sock_fd, destroy_req, (size_t)dn);
    }

    if (ctx.pixels && ctx.mapped_bytes > 0u) {
        munmap(ctx.pixels, ctx.mapped_bytes);
    }
    if (ctx.mem_fd >= 0) close(ctx.mem_fd);
    close(ctx.sock_fd);
    return 0;
}
"#;

    tmpl.replace("__APP_NAME__", app_name)
        .replace("__BUNDLE_ID__", bundle_id)
        .replace("__WIDTH__", &width.to_string())
        .replace("__HEIGHT__", &height.to_string())
}

pub fn scaffold_c_gui_project(
    out_dir: &str,
    name: Option<&str>,
    bundle_id: Option<&str>,
    width: i64,
    height: i64,
    force: bool,
) -> Result<Value, CatalogError> {
    let out_abs = abs_path(out_dir);
    let default_name = out_abs
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "SwiftHelloiPad".to_string());
    let app_name = sanitize_swift_ident(name.unwrap_or(&default_name));
    let resolved_bundle_id = bundle_id
        .map(String::from)
        .unwrap_or_else(|| format!("dev.onixos.{}", app_name.to_ascii_lowercase()));
    let w = width.clamp(64, 4096);
    let h = height.clamp(64, 4096);

    if out_abs.exists() && dir_is_non_empty(&out_abs) && !force {
        return Err(CatalogError::new(
            format!(
                "Output directory '{}' already exists and is not empty (pass --force to overwrite).",
                out_abs.display()
            ),
            1,
        ));
    }

    let sources_dir = out_abs.join("Sources");
    fs::create_dir_all(&sources_dir).map_err(|e| {
        CatalogError::new(
            format!("Failed to create directory '{}': {e}", sources_dir.display()),
            1,
        )
    })?;

    let info_plist_path = out_abs.join("Info.plist");
    let c_source_path = sources_dir.join(format!("{app_name}.c"));
    let readme_path = out_abs.join("README.md");

    let mut plist_dict = plist::Dictionary::new();
    plist_dict.insert(
        "CFBundleDevelopmentRegion".to_string(),
        plist::Value::String("en".to_string()),
    );
    plist_dict.insert(
        "CFBundleDisplayName".to_string(),
        plist::Value::String(app_name.clone()),
    );
    plist_dict.insert(
        "CFBundleExecutable".to_string(),
        plist::Value::String(app_name.clone()),
    );
    plist_dict.insert(
        "CFBundleIdentifier".to_string(),
        plist::Value::String(resolved_bundle_id.clone()),
    );
    plist_dict.insert(
        "CFBundleInfoDictionaryVersion".to_string(),
        plist::Value::String("6.0".to_string()),
    );
    plist_dict.insert(
        "CFBundleName".to_string(),
        plist::Value::String(app_name.clone()),
    );
    plist_dict.insert(
        "CFBundlePackageType".to_string(),
        plist::Value::String("APPL".to_string()),
    );
    plist_dict.insert(
        "CFBundleShortVersionString".to_string(),
        plist::Value::String("0.1.0".to_string()),
    );
    plist_dict.insert(
        "CFBundleVersion".to_string(),
        plist::Value::String("1".to_string()),
    );
    plist_dict.insert(
        "CFBundleSupportedPlatforms".to_string(),
        plist::Value::Array(vec![plist::Value::String("iPhoneSimulator".to_string())]),
    );
    plist_dict.insert(
        "DTPlatformName".to_string(),
        plist::Value::String("iphonesimulator".to_string()),
    );
    plist_dict.insert(
        "DTSDKName".to_string(),
        plist::Value::String(format!("iphonesimulator{DEFAULT_IOS_VERSION}")),
    );
    plist_dict.insert(
        "LSRequiresIPhoneOS".to_string(),
        plist::Value::Boolean(true),
    );
    plist_dict.insert(
        "MinimumOSVersion".to_string(),
        plist::Value::String(DEFAULT_IOS_VERSION.to_string()),
    );
    plist_dict.insert(
        "UIDeviceFamily".to_string(),
        plist::Value::Array(vec![plist::Value::from(1i64), plist::Value::from(2i64)]),
    );
    plist_dict.insert(
        "UIRequiresFullScreen".to_string(),
        plist::Value::Boolean(false),
    );
    plist_dict.insert(
        "UILaunchScreen".to_string(),
        plist::Value::Dictionary(plist::Dictionary::new()),
    );

    let out_str = out_abs.to_string_lossy().into_owned();
    let c_source = render_c_gui_source(&app_name, &resolved_bundle_id, w, h);
    let readme_txt = format!(
        r#"# {app_name}

Zero-SDK pure-C `arm64-apple-ios17.0-simulator` GUI application scaffolded by
`onix-ios-catalog scaffold-c-gui` (v{VERSION}, Apache-2.0).

## Overview

- **Bundle ID**: `{resolved_bundle_id}`
- **Target**: `{DEFAULT_TARGET_TRIPLE}`
- **Surface Protocol**: `{DIRECT_SURFACE_PROTOCOL}` (`ONIX_DIRECT_SURFACE_SOCK`, `SCM_RIGHTS` `memfd`, BGRA8888 `{w}x{h}`, async `INPUT_EVENT` handling)
- **Zero Apple SDK / Zero Mac**: compiles directly on any Linux host (`x86_64-linux` or `aarch64-linux`) with `clang` and `ld64.lld` on `PATH` using an automatically synthesized clean-room `libSystem.B.tbd` stub.

## Build on Linux (Zero-Mac)

```bash
onix-ios-catalog build-local {out_str} --toolchain clang
```

## Run with Zero SpringBoard (~110 ms)

```bash
onix-ios-direct-exec run-with-surface {out_str}/.onix-build/{app_name}.app \
  --width {w} --height {h}
```
"#
    );

    write_plist_dict(&info_plist_path, &plist_dict, false)?;
    fs::write(&c_source_path, c_source).map_err(|e| {
        CatalogError::new(
            format!("Failed to write '{}': {e}", c_source_path.display()),
            1,
        )
    })?;
    fs::write(&readme_path, readme_txt).map_err(|e| {
        CatalogError::new(format!("Failed to write '{}': {e}", readme_path.display()), 1)
    })?;

    Ok(json!({
        "ok": true,
        "schema": CATALOG_SCHEMA,
        "version": VERSION,
        "action": "scaffold-c-gui",
        "name": app_name,
        "bundle_id": resolved_bundle_id,
        "out_dir": out_str,
        "target_triple": DEFAULT_TARGET_TRIPLE,
        "surface_protocol": DIRECT_SURFACE_PROTOCOL,
        "default_width": w,
        "default_height": h,
        "files": [
            info_plist_path.to_string_lossy(),
            c_source_path.to_string_lossy(),
            readme_path.to_string_lossy(),
        ],
        "build_command": format!("onix-ios-catalog build-local {out_str} --toolchain clang"),
        "run_command": format!("onix-ios-direct-exec run-with-surface {out_str}/.onix-build/{app_name}.app"),
    }))
}

pub fn cmd_scaffold_demo(
    out_dir: &str,
    name: Option<&str>,
    bundle_id: Option<&str>,
    force: bool,
    json_out: bool,
) -> Result<i32, CatalogError> {
    let result = scaffold_demo_project(out_dir, name, bundle_id, force)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).expect("serialize json")
        );
    } else {
        println!(
            "Scaffolded SwiftUI iPad demo '{}' in {}:",
            result["name"].as_str().unwrap_or(""),
            result["out_dir"].as_str().unwrap_or("")
        );
        if let Some(files) = result["files"].as_array() {
            for f in files {
                if let Some(s) = f.as_str() {
                    println!("  - {s}");
                }
            }
        }
        println!(
            "\nBuild & run:\n  {}",
            result["next_command"].as_str().unwrap_or("")
        );
    }
    Ok(0)
}

pub fn cmd_scaffold_c_gui(
    out_dir: &str,
    name: Option<&str>,
    bundle_id: Option<&str>,
    width: i64,
    height: i64,
    force: bool,
    json_out: bool,
) -> Result<i32, CatalogError> {
    let result = scaffold_c_gui_project(out_dir, name, bundle_id, width, height, force)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).expect("serialize json")
        );
    } else {
        println!(
            "Scaffolded Zero-SDK pure-C iOS Simulator GUI app '{}' in {}:",
            result["name"].as_str().unwrap_or(""),
            result["out_dir"].as_str().unwrap_or("")
        );
        if let Some(files) = result["files"].as_array() {
            for f in files {
                if let Some(s) = f.as_str() {
                    println!("  - {s}");
                }
            }
        }
        println!(
            "\nBuild on Linux (Zero-Mac):\n  {}",
            result["build_command"].as_str().unwrap_or("")
        );
        println!(
            "\nRun with zero SpringBoard:\n  {}",
            result["run_command"].as_str().unwrap_or("")
        );
    }
    Ok(0)
}
