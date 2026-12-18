#include <uml/emulator.h>
#include <dlfcn.h>
#include <errno.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern int memorystatus_control(uint32_t command, int32_t pid, uint32_t flags, void *buffer, size_t buffersize);

typedef void (*set_win_fn)(uintptr_t, uintptr_t);
typedef void (*set_img_fn)(const void *, size_t);
typedef void (*enable_inplace_fn)(uintptr_t, size_t);
typedef int (*create_fn)(const struct uml_emulator_config *, struct uml_emulator **);
typedef void (*destroy_fn)(struct uml_emulator *);
typedef int (*caps_fn)(const struct uml_emulator *, struct uml_emulator_capabilities *);
typedef int (*run_fn)(struct uml_emulator *, int, const char *const[], const char *const[]);
typedef int (*run_end_fn)(const struct uml_emulator *, struct uml_emulator_run_end *);

static int inspect_vmlinux_dylib(const struct mach_header_64 *hdr, size_t *out_elf_span, size_t *out_window_total) {
    if (!hdr || hdr->magic != MH_MAGIC_64) return -1;
    const uint8_t *cur = (const uint8_t *)(hdr + 1);
    uint64_t data_end = 0;
    uint64_t kwin_end = 0;
    for (uint32_t i = 0; i < hdr->ncmds; i++) {
        const struct load_command *lc = (const struct load_command *)cur;
        if (lc->cmd == LC_SEGMENT_64) {
            const struct segment_command_64 *seg = (const struct segment_command_64 *)cur;
            if (strncmp(seg->segname, "__DATA", 16) == 0) {
                data_end = seg->vmaddr + seg->vmsize;
            } else if (strncmp(seg->segname, "__KWINDOW", 16) == 0) {
                kwin_end = seg->vmaddr + seg->vmsize;
            }
        }
        cur += lc->cmdsize;
    }
    if (data_end <= 0x4000ULL || kwin_end <= data_end) return -1;
    *out_elf_span = (size_t)(data_end - 0x4000ULL);
    *out_window_total = (size_t)(kwin_end - 0x4000ULL);
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s <rootfs.erofs> [kernel args...]\n", argv[0]);
        return 2;
    }
    const char *rootfs_path = argv[1];
    const char *vmlinux_dylib_path = getenv("ONIX_LIBVMLINUX_PATH");
    if (!vmlinux_dylib_path || !*vmlinux_dylib_path) {
        vmlinux_dylib_path = "/bin/libvmlinux.dylib";
    }
    const char *uml_dylib_path = getenv("ONIX_LIBUML_PATH");
    if (!uml_dylib_path || !*uml_dylib_path) {
        uml_dylib_path = "/bin/libuml_emulator.dylib";
    }

    int mrc = memorystatus_control(6, getpid(), 0, NULL, 0);
    fprintf(stderr, "[onix-ios] memorystatus_control(6, %d, 0): rc=%d errno=%d\n",
            getpid(), mrc, mrc ? errno : 0);
    fflush(stderr);

    void *hv = dlopen(vmlinux_dylib_path, RTLD_NOW);
    if (!hv) {
        fprintf(stderr, "[onix-ios] dlopen(%s) failed: %s\n", vmlinux_dylib_path, dlerror());
        return 1;
    }

    const struct mach_header_64 *vmlinux_hdr = NULL;
    uint32_t icnt = _dyld_image_count();
    for (uint32_t i = 0; i < icnt; i++) {
        const char *name = _dyld_get_image_name(i);
        if (name && (strcmp(name, vmlinux_dylib_path) == 0 || strstr(name, "libvmlinux"))) {
            vmlinux_hdr = (const struct mach_header_64 *)_dyld_get_image_header(i);
            break;
        }
    }
    if (!vmlinux_hdr) {
        fprintf(stderr, "[onix-ios] failed to locate %s image header\n", vmlinux_dylib_path);
        return 1;
    }

    size_t elf_span = 0;
    size_t window_total = 0;
    if (inspect_vmlinux_dylib(vmlinux_hdr, &elf_span, &window_total) != 0) {
        fprintf(stderr, "[onix-ios] invalid Mach-O segment layout in %s\n", vmlinux_dylib_path);
        return 1;
    }

    const uintptr_t vmlinux_dylib_base = (uintptr_t)vmlinux_hdr;
    const uintptr_t native_start = vmlinux_dylib_base + 0x4000ULL;
    const uintptr_t native_end = native_start + (uintptr_t)window_total;
    fprintf(stderr, "[onix-ios] %s loaded at %#lx -> native=[%#lx..%#lx) elf_span=%#zx\n",
            vmlinux_dylib_path, (unsigned long)vmlinux_dylib_base,
            (unsigned long)native_start, (unsigned long)native_end, elf_span);
    fflush(stderr);

    void *h = dlopen(uml_dylib_path, RTLD_NOW | RTLD_GLOBAL);
    if (!h) {
        fprintf(stderr, "[onix-ios] dlopen(%s) failed: %s\n", uml_dylib_path, dlerror());
        return 1;
    }
    fprintf(stderr, "[onix-ios] dlopen(%s) OK: %p\n", uml_dylib_path, h);
    fflush(stderr);

    set_win_fn set_win = (set_win_fn)dlsym(h, "onix_set_preloaded_kernel_window");
    set_img_fn set_img = (set_img_fn)dlsym(h, "onix_set_preloaded_kernel_image");
    enable_inplace_fn enable_inplace = (enable_inplace_fn)dlsym(h, "onix_enable_inplace_dylib_loader");
    create_fn emu_create = (create_fn)dlsym(h, "uml_emulator_create");
    destroy_fn emu_destroy = (destroy_fn)dlsym(h, "uml_emulator_destroy");
    caps_fn emu_caps = (caps_fn)dlsym(h, "uml_emulator_get_capabilities");
    run_fn emu_run = (run_fn)dlsym(h, "uml_emulator_run");
    run_end_fn emu_run_end = (run_end_fn)dlsym(h, "uml_emulator_get_run_end");
    if (!set_win || !set_img || !enable_inplace || !emu_create || !emu_destroy || !emu_caps || !emu_run || !emu_run_end) {
        fprintf(stderr, "[onix-ios] dlsym missing required symbol from %s\n", uml_dylib_path);
        return 1;
    }

    set_win(native_start, native_end);
    set_img((const void *)native_start, elf_span);
    enable_inplace(native_start, elf_span);

    struct uml_emulator *emu = NULL;
    struct uml_emulator_config cfg = {
        .abi_version = UML_EMULATOR_ABI_VERSION,
        .struct_size = sizeof(cfg),
        .rootfs_path = rootfs_path,
        .kernel_image = (const void *)native_start,
        .kernel_image_size = elf_span,
        .network = NULL,
    };
    int rc = emu_create(&cfg, &emu);
    if (rc != UML_EMULATOR_OK) {
        fprintf(stderr, "[onix-ios] uml_emulator_create failed: %d\n", rc);
        return 1;
    }

    struct uml_emulator_capabilities caps = { .struct_size = sizeof(caps) };
    emu_caps(emu, &caps);
    fprintf(stderr, "[onix-ios] capabilities: platform=%s abi=%u exec=%d can_run=%d sandbox_safe=%d\n",
            caps.platform ? caps.platform : "?", caps.abi_version,
            (int)caps.userspace_execution, caps.can_run, caps.sandbox_safe);
    fflush(stderr);

    int kargc = argc - 1;
    const char **kargv = calloc((size_t)(kargc + 1), sizeof(char *));
    if (!kargv) {
        emu_destroy(emu);
        return 1;
    }
    kargv[0] = "linux";
    for (int i = 2; i < argc; i++) {
        kargv[i - 1] = argv[i];
    }

    fprintf(stderr, "[onix-ios] launching uml_emulator_run (kargc=%d)...\n", kargc);
    fflush(stderr);
    int run_rc = emu_run(emu, kargc, kargv, NULL);
    struct uml_emulator_run_end end = { .struct_size = sizeof(end) };
    emu_run_end(emu, &end);
    fprintf(stderr, "[onix-ios] uml_emulator_run finished: rc=%d end_kind=%d boot_completed=%u init_observed=%u\n",
            run_rc, (int)end.kind, end.boot_completed, end.init_observed);
    fflush(stderr);

    free(kargv);
    emu_destroy(emu);
    return run_rc < 0 ? 1 : 0;
}
