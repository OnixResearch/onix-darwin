/*
 * onix_display_reflow.c
 *
 * SPDX-License-Identifier: Apache-2.0
 *
 * Clean-room, zero-Apple-SDK arm64 iOS Simulator dylib (`libonix_display_reflow.dylib`)
 * enabling true zero-restart arbitrary-WxH UIKit reflow on Display 0 (`internal_panel`)
 * when paired with patched `SimFramebuffer` (`onix-simfb-ctrl-v1`).
 *
 * Injected via stock `X86SIM_INSERT=/path/to/libonix_display_reflow.dylib`.
 *
 * How it works:
 *   1. Hooks `-[FBSDisplayMonitor _initWithDisplays:mainDisplay:bookendObserver:transformer:]`
 *      in processes that already link FrontBoardServices (inert no-op in CLI daemons).
 *   2. Marks `_mainDisplaySource._updatable = 1` and attaches a KVO observer on
 *      `CADisplay.mainDisplay` `"bounds"` that coalesces rapid notifications and
 *      dispatches asynchronously on `_dispatch_main_q` (never re-entrantly inside
 *      `CADisplay::update`) once `currentMode.width > 0 && height > 0`.
 *   3. In `SpringBoard`, registers an `FBSDisplayObserving` listener on `FBDisplayManager`
 *      that updates `SB-main` (`SSK.LCD.root(mainDisplay)`), `PosterKit` wallpaper scenes,
 *      `SBWindowScene`'s `UIWindow`s + main-screen internal root windows, and active
 *      Main-display `FBScene`s in `FBSceneManager` — delivering live edge-to-edge UIKit
 *      reflow with zero process restarts.
 *   4. In `SpringBoard`, defaults iPadOS to Full Screen Apps mode (disabling floating
 *      Windowed Apps / Stage Manager over Home Screen wallpaper unless the caller sets
 *      `ONIX_DISPLAY_REFLOW_WINDOWED_APPS=1`) by hooking `SBAppSwitcherDefaults` after
 *      `_bindAndRegisterDefaults` synthesizes its dynamic getters.
 *   5. In `backboardd`, updates `_BKDisplayInfo` (`setSize:`) and reevaluates
 *      `BKCADisplayMonitor` after clearing its cached immutable `CADisplay` snapshots
 *      whenever Display 0 resizes, so `BKMousePointerController` (`BKMousePointerRegion` /
 *      `BKMousePointerRegionArrangement`) and touch digitizer hit-testing stay 1:1 aligned
 *      with the resized display.
 */

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <pthread.h>

typedef void *id;
typedef void *Class;
typedef void *SEL;
typedef void *Method;
typedef void *Ivar;
typedef void (*IMP)(void);

typedef struct {
    double x;
    double y;
} onix_cgpoint_t;

typedef struct {
    double w;
    double h;
} onix_cgsize_t;

typedef struct {
    onix_cgpoint_t origin;
    onix_cgsize_t size;
} onix_cgrect_t;

/* Clean-room Darwin libc / libdispatch / libobjc ABI declarations */
extern int fflush(FILE *stream);
extern char *getenv(const char *name);
extern const char *getprogname(void);
extern int strcmp(const char *a, const char *b);
extern char *strstr(const char *haystack, const char *needle);
extern void dispatch_async_f(void *queue, void *context, void (*work)(void *));
extern struct dispatch_queue_s _dispatch_main_q;
extern void *_NSConcreteGlobalBlock[];
extern void os_unfair_lock_lock(void *lock);
extern void os_unfair_lock_unlock(void *lock);

extern Class objc_getClass(const char *name);
extern Class objc_allocateClassPair(Class superclass, const char *name, size_t extraBytes);
extern void objc_registerClassPair(Class cls);
extern bool class_addMethod(Class cls, SEL name, IMP imp, const char *types);
extern Method class_getInstanceMethod(Class cls, SEL name);
extern Ivar class_getInstanceVariable(Class cls, const char *name);
extern ptrdiff_t ivar_getOffset(Ivar v);
extern IMP method_getImplementation(Method m);
extern IMP method_setImplementation(Method m, IMP imp);
extern SEL sel_registerName(const char *str);
extern void objc_msgSend(void);
extern const char *object_getClassName(id obj);

/* Standard open LLVM/Clang Global Block ABI layout */
struct onix_block_desc {
    unsigned long reserved;
    unsigned long size;
};

struct onix_global_block {
    void *isa;
    int flags;
    int reserved;
    void *invoke;
    struct onix_block_desc *descriptor;
};

static id (*msg_id)(id, SEL) = (id (*)(id, SEL))objc_msgSend;
static void (*msg_void)(id, SEL) = (void (*)(id, SEL))objc_msgSend;
static bool (*msg_bool)(id, SEL) = (bool (*)(id, SEL))objc_msgSend;
static double (*msg_dbl)(id, SEL) = (double (*)(id, SEL))objc_msgSend;
static unsigned long (*msg_ul)(id, SEL) = (unsigned long (*)(id, SEL))objc_msgSend;
static onix_cgrect_t (*msg_rect)(id, SEL) = (onix_cgrect_t (*)(id, SEL))objc_msgSend;
static id (*msg_id_id)(id, SEL, id) = (id (*)(id, SEL, id))objc_msgSend;
static void (*msg_void_id)(id, SEL, id) = (void (*)(id, SEL, id))objc_msgSend;
static void (*msg_void_dbl)(id, SEL, double) = (void (*)(id, SEL, double))objc_msgSend;
static void (*msg_void_rect)(id, SEL, onix_cgrect_t) =
    (void (*)(id, SEL, onix_cgrect_t))objc_msgSend;
static void (*msg_void_id_id)(id, SEL, id, id) = (void (*)(id, SEL, id, id))objc_msgSend;
static id (*msg_id_cstr)(id, SEL, const char *) = (id (*)(id, SEL, const char *))objc_msgSend;
static const char *(*msg_cstr)(id, SEL) = (const char *(*)(id, SEL))objc_msgSend;
static id (*msg_id_idx)(id, SEL, unsigned long) = (id (*)(id, SEL, unsigned long))objc_msgSend;
static id (*msg_allw)(id, SEL, bool, bool) = (id (*)(id, SEL, bool, bool))objc_msgSend;
static void (*msg_add_obs)(id, SEL, id, id, unsigned long, void *) =
    (void (*)(id, SEL, id, id, unsigned long, void *))objc_msgSend;
static void (*msg_kvo)(id, SEL, id, id, id, void *) =
    (void (*)(id, SEL, id, id, id, void *))objc_msgSend;

static id (*g_orig_mon_init)(id, SEL, id, id, id, id) = NULL;
static id (*g_orig_ws_init)(id, SEL, id) = NULL;
static void (*g_orig_switcher_bind)(id, SEL) = NULL;
static void (*g_orig_di_set_size)(id, SEL, onix_cgsize_t) = NULL;
static id (*g_orig_bkmon_init)(id, SEL, id, id, id) = NULL;

static id g_ns_current_mode = NULL;
static id g_ns_bounds = NULL;
static id g_ns_reason = NULL;
static SEL g_sel_kvo = NULL;
static id g_observer = NULL;
static id g_cadisplay = NULL;

#define MAX_DISPLAY_SOURCES 32
#define MAX_BK_ITEMS 16

static pthread_mutex_t g_mu = PTHREAD_MUTEX_INITIALIZER;
static id g_sources[MAX_DISPLAY_SOURCES];
static size_t g_nsources = 0;
static id g_bk_display_infos[MAX_BK_ITEMS];
static size_t g_nbk_display_infos = 0;
static id g_bk_monitors[MAX_BK_ITEMS];
static size_t g_nbk_monitors = 0;
static id g_main_ws = NULL;
static id g_poster_ws = NULL;
static int g_pending = 0;
static double g_last_w = 0.0;
static double g_last_h = 0.0;
static bool g_verbose = false;
static bool g_windowed_apps = false;
static bool g_is_backboardd = false;

static bool ret_no(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return false;
}

static void force_bool_false(Class cls, const char *sel_name) {
    if (!cls) return;
    SEL s = sel_registerName(sel_name);
    Method m = class_getInstanceMethod(cls, s);
    if (m) {
        method_setImplementation(m, (IMP)ret_no);
    } else {
        class_addMethod(cls, s, (IMP)ret_no, "B@:");
    }
}

static void hooked_switcher_bind(id self, SEL _cmd) {
    g_orig_switcher_bind(self, _cmd);
    Class cls = objc_getClass("SBAppSwitcherDefaults");
    if (!cls) return;
    force_bool_false(cls, "chamoisWindowingEnabled");
    force_bool_false(cls, "isChamoisWindowingEnabled");
    force_bool_false(cls, "wantsManyForegroundWindows");
    force_bool_false(cls, "medusaMultitaskingEnabled");
    force_bool_false(cls, "isMedusaMultitaskingEnabled");
    force_bool_false(cls, "_shouldMedusaMultitaskingBeEnabledByDefault");
    if (g_verbose) {
        fprintf(stderr, "onix-display-reflow: [SpringBoard] iPadOS Full Screen Apps mode active\n");
        fflush(stderr);
    }
}

static bool always_yes_scene_predicate(void *block, id scene) {
    (void)block;
    (void)scene;
    return true;
}

static struct onix_block_desc g_yes_block_desc = {
    0UL,
    sizeof(struct onix_global_block),
};

static struct onix_global_block g_yes_block = {
    &_NSConcreteGlobalBlock,
    (1 << 28), /* BLOCK_IS_GLOBAL */
    0,
    (void *)always_yes_scene_predicate,
    &g_yes_block_desc,
};

static const char *obj_desc_cstr(id obj) {
    if (!obj) return "";
    id d = msg_id(obj, sel_registerName("description"));
    if (!d) return "";
    const char *s = msg_cstr(d, sel_registerName("UTF8String"));
    return s ? s : "";
}

static double abs_diff(double a, double b) {
    return (a >= b) ? (a - b) : (b - a);
}

static void update_scene_if_main(
    id sc,
    id config,
    onix_cgrect_t bounds,
    double prev_w,
    double prev_h,
    bool force_fullscreen
) {
    if (!sc) return;
    id st = msg_id(sc, sel_registerName("settings"));
    if (!st) return;
    id dcfg = msg_id(st, sel_registerName("displayConfiguration"));
    id did = dcfg ? msg_id(dcfg, sel_registerName("identity")) : NULL;
    if (!did || !msg_bool(did, sel_registerName("isMainDisplay"))) return;

    onix_cgrect_t old_f = msg_rect(st, sel_registerName("frame"));
    if (old_f.size.w <= 0.0 || old_f.size.h <= 0.0) return;

    id mut = msg_id(st, sel_registerName("mutableCopy"));
    if (!mut) return;

    msg_void_id(mut, sel_registerName("setDisplayConfiguration:"), config);

    bool set_full = force_fullscreen;
    if (!set_full) {
        const char *ident = obj_desc_cstr(msg_id(sc, sel_registerName("identifier")));
        if (strstr(ident, "remote-keyboard") != NULL) {
            set_full = true;
        } else if (!g_windowed_apps && strstr(ident, "sceneID:") != NULL) {
            set_full = true;
        } else if (prev_w > 0.0 && prev_h > 0.0) {
            bool matched_prev =
                (abs_diff(old_f.size.w, prev_w) <= 8.0 && abs_diff(old_f.size.h, prev_h) <= 8.0) ||
                (abs_diff(old_f.size.w, prev_h) <= 8.0 && abs_diff(old_f.size.h, prev_w) <= 8.0);
            if (matched_prev) set_full = true;
        }
    }

    if (set_full) {
        msg_void_rect(mut, sel_registerName("setFrame:"), bounds);
    } else if (old_f.size.w > bounds.size.w || old_f.size.h > bounds.size.h) {
        onix_cgrect_t clamped = old_f;
        if (clamped.size.w > bounds.size.w) clamped.size.w = bounds.size.w;
        if (clamped.size.h > bounds.size.h) clamped.size.h = bounds.size.h;
        if (clamped.origin.x + clamped.size.w > bounds.size.w) clamped.origin.x = 0.0;
        if (clamped.origin.y + clamped.size.h > bounds.size.h) clamped.origin.y = 0.0;
        msg_void_rect(mut, sel_registerName("setFrame:"), clamped);
    }

    msg_void_id_id(sc, sel_registerName("updateSettings:withTransitionContext:"), mut, NULL);
    msg_id(mut, sel_registerName("release"));
}

static void update_workspace_scenes(
    id ws,
    id config,
    onix_cgrect_t bounds,
    double prev_w,
    double prev_h
) {
    if (!ws) return;
    id sc_set = msg_id(ws, sel_registerName("allScenes"));
    id arr = sc_set ? msg_id(sc_set, sel_registerName("allObjects")) : NULL;
    unsigned long cnt = arr ? msg_ul(arr, sel_registerName("count")) : 0UL;
    for (unsigned long i = 0UL; i < cnt; i++) {
        id sc = msg_id_idx(arr, sel_registerName("objectAtIndex:"), i);
        update_scene_if_main(sc, config, bounds, prev_w, prev_h, true);
    }
}

static void on_display_updated(id self, SEL _cmd, id monitor, id identity, id config) {
    (void)self;
    (void)_cmd;
    (void)monitor;
    if (!identity || !config) return;
    if (!msg_bool(identity, sel_registerName("isMainDisplay"))) return;

    const char *prog = getprogname();
    if (!prog || strcmp(prog, "SpringBoard") != 0) return;

    onix_cgrect_t bounds = msg_rect(config, sel_registerName("bounds"));
    if (bounds.size.w <= 0.0 || bounds.size.h <= 0.0) return;
    if (bounds.size.w == g_last_w && bounds.size.h == g_last_h) return;

    double prev_w = g_last_w;
    double prev_h = g_last_h;
    g_last_w = bounds.size.w;
    g_last_h = bounds.size.h;

    if (g_verbose) {
        fprintf(stderr, "onix-display-reflow: [SpringBoard] Main {%.0f,%.0f} -> {%.0f,%.0f}\n",
                prev_w, prev_h, bounds.size.w, bounds.size.h);
        fflush(stderr);
    }

    /* 1. Update SB-main and PosterKit wallpaper scenes */
    update_workspace_scenes(g_main_ws, config, bounds, prev_w, prev_h);
    update_workspace_scenes(g_poster_ws, config, bounds, prev_w, prev_h);

    /* 2. Resize every UIWindow in SBWindowScene and main-screen internal root windows */
    Class ui_scr_cls = objc_getClass("UIScreen");
    id main_scr = ui_scr_cls ? msg_id((id)ui_scr_cls, sel_registerName("mainScreen")) : NULL;

    Class ui_app_cls = objc_getClass("UIApplication");
    id app = ui_app_cls ? msg_id((id)ui_app_cls, sel_registerName("sharedApplication")) : NULL;
    id cscenes = app ? msg_id(app, sel_registerName("connectedScenes")) : NULL;
    id sarr = cscenes ? msg_id(cscenes, sel_registerName("allObjects")) : NULL;
    unsigned long scnt = sarr ? msg_ul(sarr, sel_registerName("count")) : 0UL;
    for (unsigned long i = 0UL; i < scnt; i++) {
        id sc = msg_id_idx(sarr, sel_registerName("objectAtIndex:"), i);
        if (strcmp(object_getClassName(sc), "SBWindowScene") != 0) continue;
        id wins = msg_id(sc, sel_registerName("windows"));
        unsigned long wcnt = wins ? msg_ul(wins, sel_registerName("count")) : 0UL;
        for (unsigned long k = 0UL; k < wcnt; k++) {
            id w = msg_id_idx(wins, sel_registerName("objectAtIndex:"), k);
            msg_void_rect(w, sel_registerName("setFrame:"), bounds);
            msg_void(w, sel_registerName("setNeedsLayout"));
            msg_void(w, sel_registerName("layoutIfNeeded"));
        }
    }

    Class ui_win_cls = objc_getClass("UIWindow");
    if (ui_win_cls && main_scr) {
        id all_w = msg_allw(
            (id)ui_win_cls,
            sel_registerName("allWindowsIncludingInternalWindows:onlyVisibleWindows:"),
            true,
            false
        );
        unsigned long awc = all_w ? msg_ul(all_w, sel_registerName("count")) : 0UL;
        for (unsigned long k = 0UL; k < awc; k++) {
            id w = msg_id_idx(all_w, sel_registerName("objectAtIndex:"), k);
            id wscr = msg_id(w, sel_registerName("screen"));
            if (wscr != main_scr) continue;
            const char *wc = object_getClassName(w);
            if (strstr(wc, "RootScene") != NULL ||
                strstr(wc, "SystemGesture") != NULL ||
                strstr(wc, "TextEffects") != NULL ||
                strstr(wc, "StatusBar") != NULL) {
                msg_void_rect(w, sel_registerName("setFrame:"), bounds);
                msg_void(w, sel_registerName("layoutIfNeeded"));
            }
        }
    }

    /* 3. Update active Main-display app scenes in FBSceneManager */
    Class fbsm_cls = objc_getClass("FBSceneManager");
    id sm = fbsm_cls ? msg_id((id)fbsm_cls, sel_registerName("sharedInstance")) : NULL;
    if (sm) {
        id scenes_set = msg_id_id(sm, sel_registerName("scenesPassingTest:"), (id)&g_yes_block);
        id arr = scenes_set ? msg_id(scenes_set, sel_registerName("allObjects")) : NULL;
        unsigned long cnt = arr ? msg_ul(arr, sel_registerName("count")) : 0UL;
        for (unsigned long i = 0UL; i < cnt; i++) {
            id sc = msg_id_idx(arr, sel_registerName("objectAtIndex:"), i);
            update_scene_if_main(sc, config, bounds, prev_w, prev_h, false);
        }
    }
}

static void refresh_backboard_displays_on_main(id ca) {
    if (!g_is_backboardd || !ca) return;

    id dis[MAX_BK_ITEMS];
    size_t ndi = 0;
    id mons[MAX_BK_ITEMS];
    size_t nmon = 0;

    pthread_mutex_lock(&g_mu);
    ndi = g_nbk_display_infos;
    for (size_t i = 0; i < ndi; i++) dis[i] = g_bk_display_infos[i];
    nmon = g_nbk_monitors;
    for (size_t i = 0; i < nmon; i++) mons[i] = g_bk_monitors[i];
    pthread_mutex_unlock(&g_mu);

    onix_cgrect_t cb = msg_rect(ca, sel_registerName("bounds"));
    if (cb.size.w <= 0.0 || cb.size.h <= 0.0) return;

    SEL sel_is_ext = sel_registerName("isExternal");
    SEL sel_wsd = sel_registerName("windowServerDisplay");
    SEL sel_bounds = sel_registerName("bounds");
    SEL sel_scale = sel_registerName("scale");
    SEL sel_set_scale = sel_registerName("setScale:");
    SEL sel_set_size = sel_registerName("setSize:");

    for (size_t i = 0; i < ndi; i++) {
        if (msg_bool(dis[i], sel_is_ext)) continue;
        id wsd = msg_id(dis[i], sel_wsd);
        onix_cgrect_t wb = wsd ? msg_rect(wsd, sel_bounds) : cb;
        if (wb.size.w > 0.0 && wb.size.h > 0.0 && g_orig_di_set_size) {
            g_orig_di_set_size(dis[i], sel_set_size, wb.size);
        }
        double ws_scale = wsd ? msg_dbl(wsd, sel_scale) : 0.0;
        if (ws_scale > 0.0) {
            double cur_scale = msg_dbl(dis[i], sel_scale);
            if (cur_scale > 0.0 && abs_diff(cur_scale, ws_scale) > 0.01) {
                msg_void_dbl(dis[i], sel_set_scale, ws_scale);
            }
        }
    }

    Class bkm_cls = objc_getClass("BKCADisplayMonitor");
    Ivar iv_lock = bkm_cls ? class_getInstanceVariable(bkm_cls, "_displayLock") : NULL;
    Ivar iv_dict =
        bkm_cls
            ? class_getInstanceVariable(bkm_cls, "_displayLock_displayUUIDKeyToImmutableCADisplay")
            : NULL;
    SEL sel_remove_all = sel_registerName("removeAllObjects");
    SEL sel_reeval = sel_registerName("reevaluateActiveDisplaysWithReason:");

    for (size_t i = 0; i < nmon; i++) {
        if (iv_dict) {
            void *lock_ptr = iv_lock ? (void *)((char *)mons[i] + ivar_getOffset(iv_lock)) : NULL;
            if (lock_ptr) os_unfair_lock_lock(lock_ptr);
            id dict = *(id *)((char *)mons[i] + ivar_getOffset(iv_dict));
            if (dict) msg_void(dict, sel_remove_all);
            if (lock_ptr) os_unfair_lock_unlock(lock_ptr);
        }
        msg_void_id(mons[i], sel_reeval, g_ns_reason);
    }

    if (g_verbose) {
        fprintf(stderr, "onix-display-reflow: [backboardd] refreshed %zu _BKDisplayInfo + %zu BKCADisplayMonitor -> {%.0f,%.0f}\n",
                ndi, nmon, cb.size.w, cb.size.h);
        fflush(stderr);
    }
}

static void notify_sources_on_main(void *ctx) {
    (void)ctx;
    id local[MAX_DISPLAY_SOURCES];
    size_t n = 0;
    id ca = NULL;

    pthread_mutex_lock(&g_mu);
    g_pending = 0;
    n = g_nsources;
    for (size_t i = 0; i < n; i++) local[i] = g_sources[i];
    ca = g_cadisplay;
    pthread_mutex_unlock(&g_mu);

    if (!ca) return;

    id mode = msg_id(ca, sel_registerName("currentMode"));
    unsigned long mw = mode ? msg_ul(mode, sel_registerName("width")) : 0UL;
    unsigned long mh = mode ? msg_ul(mode, sel_registerName("height")) : 0UL;
    if (!mode || mw == 0UL || mh == 0UL) {
        /* Skip transient 0x0 mode while QuartzCore completes atomic swapchain update */
        return;
    }

    if (g_is_backboardd) {
        refresh_backboard_displays_on_main(ca);
    }

    for (size_t i = 0; i < n; i++) {
        msg_kvo(local[i], g_sel_kvo, g_ns_current_mode, ca, NULL, NULL);
    }
}

static void observer_kvo(id self, SEL _cmd, id key_path, id object, id change, void *ctx) {
    (void)self;
    (void)_cmd;
    (void)key_path;
    (void)object;
    (void)change;
    (void)ctx;

    pthread_mutex_lock(&g_mu);
    int already = g_pending;
    g_pending = 1;
    pthread_mutex_unlock(&g_mu);

    if (!already) {
        dispatch_async_f((void *)&_dispatch_main_q, NULL, notify_sources_on_main);
    }
}

static void ensure_cadisplay_observer(id ca) {
    if (!ca) return;
    pthread_mutex_lock(&g_mu);
    bool need_obs = (g_observer == NULL);
    if (need_obs) g_cadisplay = ca;
    pthread_mutex_unlock(&g_mu);
    if (!need_obs) return;

    Class ns_obj = objc_getClass("NSObject");
    Class obs_cls = objc_allocateClassPair(ns_obj, "OnixDisplayReflowObserver", 0);
    if (!obs_cls) return;
    class_addMethod(obs_cls, g_sel_kvo, (IMP)observer_kvo, "v@:@@@?");
    class_addMethod(
        obs_cls,
        sel_registerName("displayMonitor:didUpdateIdentity:withConfiguration:"),
        (IMP)on_display_updated,
        "v@:@@@"
    );
    objc_registerClassPair(obs_cls);
    id o = msg_id((id)obs_cls, sel_registerName("alloc"));
    o = msg_id(o, sel_registerName("init"));
    pthread_mutex_lock(&g_mu);
    if (g_observer == NULL) {
        g_observer = o;
        g_cadisplay = ca;
        pthread_mutex_unlock(&g_mu);
        msg_add_obs(
            ca,
            sel_registerName("addObserver:forKeyPath:options:context:"),
            o,
            g_ns_bounds,
            0UL,
            NULL
        );
    } else {
        pthread_mutex_unlock(&g_mu);
    }
}

static void hooked_di_set_size(id self, SEL _cmd, onix_cgsize_t sz) {
    g_orig_di_set_size(self, _cmd, sz);
    pthread_mutex_lock(&g_mu);
    bool dup = false;
    for (size_t i = 0; i < g_nbk_display_infos; i++) {
        if (g_bk_display_infos[i] == self) {
            dup = true;
            break;
        }
    }
    if (!dup && g_nbk_display_infos < MAX_BK_ITEMS) {
        g_bk_display_infos[g_nbk_display_infos++] = self;
    }
    pthread_mutex_unlock(&g_mu);
}

static id hooked_bkmon_init(id self, SEL _cmd, id provider, id log_obj, id predicate) {
    id res = g_orig_bkmon_init(self, _cmd, provider, log_obj, predicate);
    if (res) {
        pthread_mutex_lock(&g_mu);
        bool dup = false;
        for (size_t i = 0; i < g_nbk_monitors; i++) {
            if (g_bk_monitors[i] == res) {
                dup = true;
                break;
            }
        }
        if (!dup && g_nbk_monitors < MAX_BK_ITEMS) {
            g_bk_monitors[g_nbk_monitors++] = res;
        }
        bool need_ca = (g_observer == NULL);
        pthread_mutex_unlock(&g_mu);
        if (need_ca) {
            Class ca_cls = objc_getClass("CADisplay");
            id ca = ca_cls ? msg_id((id)ca_cls, sel_registerName("mainDisplay")) : NULL;
            ensure_cadisplay_observer(ca);
        }
    }
    return res;
}

static id hooked_workspace_init(id self, SEL _cmd, id ident) {
    id res = g_orig_ws_init(self, _cmd, ident);
    if (res && ident) {
        const char *s = obj_desc_cstr(ident);
        if (strstr(s, "SSK.LCD.root") != NULL) {
            g_main_ws = res;
        } else if (strcmp(s, "PosterKit") == 0) {
            g_poster_ws = res;
        }
    }
    return res;
}

static id hooked_monitor_init(
    id self,
    SEL _cmd,
    id displays,
    id main_display,
    id bookend,
    id transformer
) {
    id res = g_orig_mon_init(self, _cmd, displays, main_display, bookend, transformer);
    if (!res) return res;

    Class mon_cls = objc_getClass("FBSDisplayMonitor");
    Ivar iv_src = mon_cls ? class_getInstanceVariable(mon_cls, "_mainDisplaySource") : NULL;
    if (!iv_src) return res;

    id src = *(id *)((char *)res + ivar_getOffset(iv_src));
    if (!src) return res;

    Class src_cls = objc_getClass("FBSDisplaySource");
    Ivar iv_upd = src_cls ? class_getInstanceVariable(src_cls, "_updatable") : NULL;
    Ivar iv_disp = src_cls ? class_getInstanceVariable(src_cls, "_display") : NULL;
    if (iv_upd) {
        *((uint8_t *)src + ivar_getOffset(iv_upd)) = 1;
    }

    id ca = iv_disp ? *(id *)((char *)src + ivar_getOffset(iv_disp)) : NULL;

    pthread_mutex_lock(&g_mu);
    if (g_nsources < MAX_DISPLAY_SOURCES) {
        bool dup = false;
        for (size_t i = 0; i < g_nsources; i++) {
            if (g_sources[i] == src) {
                dup = true;
                break;
            }
        }
        if (!dup) g_sources[g_nsources++] = src;
    }
    pthread_mutex_unlock(&g_mu);

    ensure_cadisplay_observer(ca);

    if (g_observer && strcmp(object_getClassName(res), "FBDisplayManager") == 0) {
        msg_void_id(res, sel_registerName("addObserver:"), g_observer);
    }

    return res;
}

__attribute__((constructor))
static void onix_display_reflow_ctor(void) {
    const char *dis = getenv("ONIX_DISPLAY_REFLOW_DISABLE");
    if (dis && dis[0] == '1') return;

    const char *verb = getenv("ONIX_DISPLAY_REFLOW_VERBOSE");
    g_verbose = (verb && verb[0] == '1');

    const char *win_apps = getenv("ONIX_DISPLAY_REFLOW_WINDOWED_APPS");
    g_windowed_apps = (win_apps && win_apps[0] == '1');

    const char *prog = getprogname();
    if (!g_windowed_apps && prog && strcmp(prog, "SpringBoard") == 0) {
        Class swd_cls = objc_getClass("SBAppSwitcherDefaults");
        if (swd_cls) {
            Method bind_m =
                class_getInstanceMethod(swd_cls, sel_registerName("_bindAndRegisterDefaults"));
            if (bind_m) {
                g_orig_switcher_bind = (void (*)(id, SEL))method_getImplementation(bind_m);
                method_setImplementation(bind_m, (IMP)hooked_switcher_bind);
            }
            force_bool_false(swd_cls, "_shouldMedusaMultitaskingBeEnabledByDefault");
        }
    }

    Class mon_cls = objc_getClass("FBSDisplayMonitor");
    if (!mon_cls) return;

    SEL sel_init = sel_registerName("_initWithDisplays:mainDisplay:bookendObserver:transformer:");
    Method m = class_getInstanceMethod(mon_cls, sel_init);
    if (!m) return;

    Class ns_str = objc_getClass("NSString");
    SEL sel_str = sel_registerName("stringWithUTF8String:");
    g_ns_current_mode = msg_id_cstr((id)ns_str, sel_str, "currentMode");
    g_ns_bounds = msg_id_cstr((id)ns_str, sel_str, "bounds");
    g_ns_reason = msg_id_cstr((id)ns_str, sel_str, "onix-display-reflow");
    g_sel_kvo = sel_registerName("observeValueForKeyPath:ofObject:change:context:");

    if (prog && strcmp(prog, "backboardd") == 0) {
        g_is_backboardd = true;
        Class di_cls = objc_getClass("_BKDisplayInfo");
        if (di_cls) {
            Method dm = class_getInstanceMethod(di_cls, sel_registerName("setSize:"));
            if (dm) {
                g_orig_di_set_size = (void (*)(id, SEL, onix_cgsize_t))method_getImplementation(dm);
                method_setImplementation(dm, (IMP)hooked_di_set_size);
            }
        }
        Class bkm_cls = objc_getClass("BKCADisplayMonitor");
        if (bkm_cls) {
            Method bm = class_getInstanceMethod(
                bkm_cls,
                sel_registerName("initWithDisplayProvider:log:filterPredicate:")
            );
            if (bm) {
                g_orig_bkmon_init = (id (*)(id, SEL, id, id, id))method_getImplementation(bm);
                method_setImplementation(bm, (IMP)hooked_bkmon_init);
            }
        }
    }

    g_orig_mon_init = (id (*)(id, SEL, id, id, id, id))method_getImplementation(m);
    method_setImplementation(m, (IMP)hooked_monitor_init);

    Class ws_cls = objc_getClass("FBSceneWorkspace");
    if (ws_cls) {
        Method wm = class_getInstanceMethod(ws_cls, sel_registerName("initWithIdentifier:"));
        if (wm) {
            g_orig_ws_init = (id (*)(id, SEL, id))method_getImplementation(wm);
            method_setImplementation(wm, (IMP)hooked_workspace_init);
        }
    }
}
