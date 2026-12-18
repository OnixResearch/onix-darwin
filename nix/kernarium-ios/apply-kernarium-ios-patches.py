#!/usr/bin/env python3
"""Apply minimal zero-vm_remap iOS dylib & read-only ramdisk patches to Kernarium."""

import os
import sys


def patch_file(path, fn):
    with open(path, "r", encoding="utf-8") as fh:
        src = fh.read()
    out = fn(src)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(out)


def must_replace(src, old, new, label):
    if old not in src:
        raise SystemExit(f"error: patch anchor not found for {label}")
    return src.replace(old, new, 1)


def main():
    root = sys.argv[1] if len(sys.argv) > 1 else "."

    # 1. address_layout.cpp: allow dyld-placed native window below DARWIN_UML_NATIVE_ADDRESS_START
    patch_file(
        os.path.join(root, "darwin/memory/mmu/address_layout.cpp"),
        lambda s: must_replace(
            s,
            "if (start > end || start < DARWIN_UML_NATIVE_ADDRESS_START ||",
            "if (start > end || start < 0x100000000ULL ||",
            "address_layout.cpp",
        ),
    )

    # 2. native_kernel_layout.cpp: admit preloaded libvmlinux.dylib contiguous window
    def patch_native_layout(s):
        hook = """
static std::uintptr_t g_preloaded_win_start = 0;
static std::uintptr_t g_preloaded_win_end = 0;

extern "C" __attribute__((visibility("default")))
void onix_set_preloaded_kernel_window(std::uintptr_t start, std::uintptr_t end) noexcept
{
\tg_preloaded_win_start = start;
\tg_preloaded_win_end = end;
}
"""
        s = must_replace(s, "namespace uml::runtime {", hook + "\nnamespace uml::runtime {", "native_kernel_layout.cpp ns")
        old_prep = """NativeKernelLayout prepare_native_kernel_layout(
\tstd::size_t guest_memory) noexcept
{
\tconst auto product = native_kernel_placement(guest_memory);"""
        new_prep = """NativeKernelLayout prepare_native_kernel_layout(
\tstd::size_t guest_memory) noexcept
{
\tconst auto product = native_kernel_placement(guest_memory);
\tif (g_preloaded_win_start != 0 && product.geometry.valid) {
\t\tconst std::size_t length = static_cast<std::size_t>(
\t\t\tproduct.geometry.window_end - product.geometry.window_start);
\t\tif (g_preloaded_win_end > g_preloaded_win_start &&
\t\t    g_preloaded_win_end - g_preloaded_win_start >= length) {
\t\t\tstd::lock_guard lock{process_window.mutex};
\t\t\tprocess_window.begin = g_preloaded_win_start;
\t\t\tprocess_window.end = g_preloaded_win_start + host_reservation_length(length);
\t\t\tprocess_window.attempt = WindowAttempt::none;
\t\t\tstd::fprintf(stderr, "[onix-layout] using preloaded libvmlinux window [%#lx .. %#lx) len=%#zx\\n",
\t\t\t\tstatic_cast<unsigned long>(g_preloaded_win_start),
\t\t\t\tstatic_cast<unsigned long>(g_preloaded_win_start + length),
\t\t\t\tlength);
\t\t\tstd::fflush(stderr);
\t\t\treturn {
\t\t\t\t.load_bias = g_preloaded_win_start - DARWIN_UML_NATIVE_LINK_ADDRESS,
\t\t\t\t.window_start = g_preloaded_win_start,
\t\t\t\t.window_end = g_preloaded_win_start + length,
\t\t\t\t.valid = true,
\t\t\t\t.reserved = true,
\t\t\t};
\t\t}
\t}"""
        return must_replace(s, old_prep, new_prep, "native_kernel_layout.cpp prepare")

    patch_file(os.path.join(root, "darwin/runtime/native_kernel_layout.cpp"), patch_native_layout)

    # 3. kernel_signal_scope.cpp: recognize preloaded libvmlinux.dylib as embedded signed image
    def patch_signal_scope(s):
        hook = """
static const void *g_preloaded_kernel_ptr = nullptr;
static std::size_t g_preloaded_kernel_size = 0;

extern "C" __attribute__((visibility("default")))
void onix_set_preloaded_kernel_image(const void *base, std::size_t size) noexcept
{
\tg_preloaded_kernel_ptr = base;
\tg_preloaded_kernel_size = size;
}
"""
        s = must_replace(s, "namespace uml::runtime {", hook + "\nnamespace uml::runtime {", "kernel_signal_scope.cpp ns")
        old_is = """bool is_embedded_kernel_image(const void *image, std::size_t size) noexcept
{
\tif (image == nullptr || size == 0)
\t\treturn false;"""
        new_is = """bool is_embedded_kernel_image(const void *image, std::size_t size) noexcept
{
\tif (image == nullptr || size == 0)
\t\treturn false;
\tif (g_preloaded_kernel_ptr != nullptr &&
\t    image == g_preloaded_kernel_ptr && size == g_preloaded_kernel_size)
\t\treturn true;"""
        return must_replace(s, old_is, new_is, "kernel_signal_scope.cpp is_embedded")

    patch_file(os.path.join(root, "darwin/runtime/kernel_signal_scope.cpp"), patch_signal_scope)

    # 4. bridge.cpp: read-only iOS ramdisk fallback via unique-inode pipe() token
    def patch_bridge(s):
        s = must_replace(
            s,
            "#include <unistd.h>",
            "#include <unistd.h>\nextern int g_onix_anon_token_fd;",
            "bridge.cpp include",
        )
        old = """\tconst int descriptor = mkstemp(name);
\tif (descriptor < 0)
\t\treturn -1;
\tif (unlink(name) == 0 &&
\t    ::uml::memory::register_anonymous_shared_backing(descriptor))
\t\treturn descriptor;"""
        new = """\tint descriptor = mkstemp(name);
\tif (descriptor >= 0) {
\t\tif (unlink(name) == 0 &&
\t\t    ::uml::memory::register_anonymous_shared_backing(descriptor)) {
\t\t\tg_onix_anon_token_fd = descriptor;
\t\t\treturn descriptor;
\t\t}
\t\tconst int error = errno;
\t\t(void)close(descriptor);
\t\terrno = error;
\t\treturn -1;
\t}
\t// Read-only iOS ramdisk fallback: pipe() has a unique 64-bit st_ino on XNU without a writable filesystem.
\tint pfds[2] = {-1, -1};
\tif (pipe(pfds) == 0) {
\t\t(void)close(pfds[1]);
\t\tdescriptor = pfds[0];
\t\tif (::uml::memory::register_anonymous_shared_backing(descriptor)) {
\t\t\tg_onix_anon_token_fd = descriptor;
\t\t\treturn descriptor;
\t\t}
\t\t(void)close(descriptor);
\t}
\treturn -1;"""
        return must_replace(s, old, new, "bridge.cpp mkstemp")

    patch_file(os.path.join(root, "darwin/runtime/bridge.cpp"), patch_bridge)

    # 5. shared_backing.cpp: fall back to recorded ftruncate size for pipe token
    def patch_shared_backing(s):
        s = must_replace(
            s,
            "#include <unistd.h>",
            "#include <unistd.h>\nextern off_t g_onix_anon_token_size;",
            "shared_backing.cpp include",
        )
        s = s.replace("status.st_size", "effective_backing_st_size(status)")
        helper = """
[[nodiscard]] off_t effective_backing_st_size(const struct stat &st) noexcept
{
\treturn st.st_size > 0 ? st.st_size : g_onix_anon_token_size;
}
"""
        return must_replace(
            s,
            "[[nodiscard]] bool validate_anonymous_range_locked(",
            helper + "\n[[nodiscard]] bool validate_anonymous_range_locked(",
            "shared_backing.cpp helper",
        )

    patch_file(os.path.join(root, "darwin/memory/shared_backing.cpp"), patch_shared_backing)

    # 6. mapped_backing.cpp: fall back to recorded ftruncate size for pipe token
    def patch_mapped_backing(s):
        s = "#include <sys/types.h>\nextern off_t g_onix_anon_token_size;\n" + s
        return s.replace("status.st_size", "(status.st_size > 0 ? status.st_size : g_onix_anon_token_size)")

    patch_file(os.path.join(root, "darwin/memory/mmu/mapped_backing.cpp"), patch_mapped_backing)

    # 7. elf_loader.cpp: zero-vm_remap in-place dylib loader + ftruncate size hook
    def patch_elf_loader(s):
        ftrunc_hook = """
int g_onix_anon_token_fd = -1;
off_t g_onix_anon_token_size = 0;
static int onix_ftruncate(int fd, off_t length) {
\tif (fd >= 0 && fd == g_onix_anon_token_fd) {
\t\tg_onix_anon_token_size = length;
\t\treturn 0;
\t}
\treturn ftruncate(fd, length);
}
"""
        s = must_replace(s, "#include <unistd.h>", "#include <unistd.h>\n" + ftrunc_hook, "elf_loader.cpp include")
        s = must_replace(
            s,
            'if (strcmp(name, "pthread_create") == 0 ||',
            'if (strcmp(name, "ftruncate") == 0) return reinterpret_cast<void *>(&onix_ftruncate);\n\tif (strcmp(name, "pthread_create") == 0 ||',
            "elf_loader.cpp ftruncate",
        )

        inplace_code = """
static uintptr_t g_inplace_dylib_base = 0;
static size_t g_inplace_dylib_span = 0;

extern "C" __attribute__((visibility("default")))
void onix_enable_inplace_dylib_loader(uintptr_t native_start, size_t span) noexcept
{
\tg_inplace_dylib_base = native_start;
\tg_inplace_dylib_span = span;
}

namespace {

[[nodiscard]] bool signed_runtime_address(int64_t signed_bias, uint64_t vaddr,
\tuintptr_t &out) noexcept
{
\tif (vaddr > static_cast<uint64_t>(std::numeric_limits<int64_t>::max()))
\t\treturn false;
\tconst int64_t sv = static_cast<int64_t>(vaddr);
\tif ((signed_bias > 0 && sv > std::numeric_limits<int64_t>::max() - signed_bias) ||
\t    (signed_bias < 0 && sv < -signed_bias))
\t\treturn false;
\tout = static_cast<uintptr_t>(sv + signed_bias);
\treturn true;
}

[[nodiscard]] int run_elf_inplace_dylib(const void *image, size_t image_size,
\tuintptr_t window_start, uintptr_t window_end,
\tint argc, char **argv, char **envp,
\tvoid (*entering)(void *), void *context)
{
\t(void)image_size;
\tconst uintptr_t base = reinterpret_cast<uintptr_t>(image);
\tconst int64_t signed_bias =
\t\tstatic_cast<int64_t>(base) - static_cast<int64_t>(0xc00000000ULL);
\tconst auto *bytes = static_cast<const unsigned char *>(image);
\tconst auto *header = static_cast<const uml_elf64_ehdr *>(image);
\tif (header->ident[0] != UML_ELFMAG0 || header->ident[1] != UML_ELFMAG1 ||
\t    header->ident[2] != UML_ELFMAG2 || header->ident[3] != UML_ELFMAG3 ||
\t    header->ident[4] != UML_ELFCLASS64 || header->ident[5] != UML_ELFDATA2LSB ||
\t    header->type != UML_ET_DYN || header->machine != UML_EM_AARCH64) {
\t\tfprintf(stderr, "[inplace-dylib] invalid ELF header at %p\\n", image);
\t\treturn 126;
\t}
\tconst auto *programs = reinterpret_cast<const uml_elf64_phdr *>(bytes + header->phoff);
\tconst size_t page_size = static_cast<size_t>(getpagesize());
\tuintptr_t minimum = UINTPTR_MAX;
\tuintptr_t maximum = 0;
\tstd::vector<LoadedSegment> segments;
\tsegments.reserve(header->phnum);
\tconst uml_elf64_dyn *dynamic = nullptr;
\tsize_t dynamic_count = 0;

\tfor (uint16_t i = 0; i < header->phnum; ++i) {
\t\tconst auto &p = programs[i];
\t\tif (p.type == UML_PT_LOAD) {
\t\t\tuintptr_t seg_begin = 0, seg_end = 0, page_end = 0;
\t\t\tif (!signed_runtime_address(signed_bias, p.vaddr, seg_begin) ||
\t\t\t    !checked_add(seg_begin, p.memsz, seg_end) ||
\t\t\t    !align_up(seg_end, page_size, page_end)) {
\t\t\t\tfprintf(stderr, "[inplace-dylib] invalid PT_LOAD %u\\n", i);
\t\t\t\treturn 126;
\t\t\t}
\t\t\tminimum = std::min(minimum, align_down(seg_begin, page_size));
\t\t\tmaximum = std::max(maximum, page_end);
\t\t\tsegments.push_back({seg_begin, seg_end, p.flags});
\t\t} else if (p.type == UML_PT_DYNAMIC) {
\t\t\tuintptr_t dyn_addr = 0;
\t\t\tif (!signed_runtime_address(signed_bias, p.vaddr, dyn_addr)) {
\t\t\t\tfprintf(stderr, "[inplace-dylib] invalid PT_DYNAMIC\\n");
\t\t\t\treturn 126;
\t\t\t}
\t\t\tdynamic = reinterpret_cast<const uml_elf64_dyn *>(dyn_addr);
\t\t\tdynamic_count = p.filesz / sizeof(uml_elf64_dyn);
\t\t}
\t}
\tif (window_end != 0 && (minimum < window_start || maximum > window_end)) {
\t\tfprintf(stderr, "[inplace-dylib] image %#lx..%#lx outside window %#lx..%#lx\\n",
\t\t\t(unsigned long)minimum, (unsigned long)maximum,
\t\t\t(unsigned long)window_start, (unsigned long)window_end);
\t\treturn 126;
\t}
\tuintptr_t entry_address = 0;
\tif (!signed_runtime_address(signed_bias, header->entry, entry_address)) {
\t\tfprintf(stderr, "[inplace-dylib] invalid entry\\n");
\t\treturn 126;
\t}

\t// Identify any post-data executable PT_LOAD ranges (e.g. .exit.text) so function pointers
\t// referencing them are safely redirected to a benign `ret` inside __TEXT.
\tuint64_t first_rw_va = UINT64_MAX;
\tfor (uint16_t i = 0; i < header->phnum; ++i) {
\t\tif (programs[i].type == UML_PT_LOAD && (programs[i].flags & UML_PF_W))
\t\t\tfirst_rw_va = std::min(first_rw_va, programs[i].vaddr);
\t}
\tstd::vector<std::pair<uint64_t, uint64_t>> tail_exec_ranges;
\tfor (uint16_t i = 0; i < header->phnum; ++i) {
\t\tif (programs[i].type == UML_PT_LOAD && (programs[i].flags & UML_PF_X) &&
\t\t    programs[i].vaddr >= first_rw_va) {
\t\t\ttail_exec_ranges.push_back({programs[i].vaddr, programs[i].vaddr + programs[i].memsz});
\t\t}
\t}
\tuintptr_t benign_ret = 0;
\tif (!tail_exec_ranges.empty()) {
\t\tconst auto *insns = reinterpret_cast<const uint32_t *>(base + 0x200000ULL);
\t\tfor (size_t k = 0; k < 4096; ++k) {
\t\t\tif (insns[k] == 0xd65f03c0U) {
\t\t\t\tbenign_ret = reinterpret_cast<uintptr_t>(&insns[k]);
\t\t\t\tbreak;
\t\t\t}
\t\t}
\t}

\tsize_t total_rela = 0, total_jmprel = 0;
\tif (dynamic != nullptr) {
\t\tuint64_t symtab_va = 0, strtab_va = 0, rela_va = 0, jmprel_va = 0;
\t\tuint64_t relasz = 0, pltrelsz = 0;
\t\tfor (size_t i = 0; i < dynamic_count; ++i) {
\t\t\tif (dynamic[i].tag == UML_DT_NULL) break;
\t\t\tswitch (dynamic[i].tag) {
\t\t\tcase UML_DT_SYMTAB: symtab_va = dynamic[i].un.pointer; break;
\t\t\tcase UML_DT_STRTAB: strtab_va = dynamic[i].un.pointer; break;
\t\t\tcase UML_DT_RELA:   rela_va = dynamic[i].un.pointer; break;
\t\t\tcase UML_DT_RELASZ: relasz = dynamic[i].un.value; break;
\t\t\tcase UML_DT_JMPREL: jmprel_va = dynamic[i].un.pointer; break;
\t\t\tcase UML_DT_PLTRELSZ: pltrelsz = dynamic[i].un.value; break;
\t\t\tdefault: break;
\t\t\t}
\t\t}
\t\tuintptr_t symtab_addr = 0, strtab_addr = 0;
\t\tif (!signed_runtime_address(signed_bias, symtab_va, symtab_addr) ||
\t\t    !signed_runtime_address(signed_bias, strtab_va, strtab_addr)) {
\t\t\tfprintf(stderr, "[inplace-dylib] bad symtab/strtab\\n");
\t\t\treturn 126;
\t\t}
\t\tconst auto *symtab = reinterpret_cast<const uml_elf64_sym *>(symtab_addr);
\t\tconst char *strtab = reinterpret_cast<const char *>(strtab_addr);
\t\tconst size_t sym_avail = loaded_bytes_available(segments, symtab_addr);
\t\tconst size_t sym_count = sym_avail / sizeof(uml_elf64_sym);

\t\tauto apply_list = [&](uint64_t list_va, uint64_t list_sz, size_t &cnt_out) -> int {
\t\t\tif (list_sz == 0) return 0;
\t\t\tuintptr_t list_addr = 0;
\t\t\tif (!signed_runtime_address(signed_bias, list_va, list_addr)) return -1;
\t\t\tconst auto *rels = reinterpret_cast<const uml_elf64_rela *>(list_addr);
\t\t\tconst size_t n = list_sz / sizeof(uml_elf64_rela);
\t\t\tcnt_out = n;
\t\t\tfor (size_t i = 0; i < n; ++i) {
\t\t\t\tconst auto &r = rels[i];
\t\t\t\tconst uint32_t rtype = UML_ELF64_R_TYPE(r.info);
\t\t\t\tconst uint32_t rsym = UML_ELF64_R_SYM(r.info);
\t\t\t\tuintptr_t dst_addr = 0;
\t\t\t\tif (!signed_runtime_address(signed_bias, r.offset, dst_addr)) {
\t\t\t\t\tfprintf(stderr, "[inplace-dylib] bad reloc dst %#llx\\n", (unsigned long long)r.offset);
\t\t\t\t\treturn -1;
\t\t\t\t}
\t\t\t\tauto *dst = reinterpret_cast<uintptr_t *>(dst_addr);
\t\t\t\tif (rtype == UML_R_AARCH64_RELATIVE) {
\t\t\t\t\tif (benign_ret != 0 && r.addend > 0) {
\t\t\t\t\t\tconst uint64_t uadd = static_cast<uint64_t>(r.addend);
\t\t\t\t\t\tbool in_tail = false;
\t\t\t\t\t\tfor (const auto &rng : tail_exec_ranges) {
\t\t\t\t\t\t\tif (uadd >= rng.first && uadd < rng.second) {
\t\t\t\t\t\t\t\tin_tail = true;
\t\t\t\t\t\t\t\tbreak;
\t\t\t\t\t\t\t}
\t\t\t\t\t\t}
\t\t\t\t\t\tif (in_tail) {
\t\t\t\t\t\t\t*dst = benign_ret;
\t\t\t\t\t\t\tcontinue;
\t\t\t\t\t\t}
\t\t\t\t\t}
\t\t\t\t\tconst int64_t target = r.addend + signed_bias;
\t\t\t\t\t*dst = static_cast<uintptr_t>(target);
\t\t\t\t\tcontinue;
\t\t\t\t}
\t\t\t\tif (rtype != UML_R_AARCH64_ABS64 &&
\t\t\t\t    rtype != UML_R_AARCH64_GLOB_DAT &&
\t\t\t\t    rtype != UML_R_AARCH64_JUMP_SLOT) {
\t\t\t\t\tfprintf(stderr, "[inplace-dylib] unsupported reloc %u\\n", rtype);
\t\t\t\t\treturn -1;
\t\t\t\t}
\t\t\t\tif (rsym >= sym_count) {
\t\t\t\t\tfprintf(stderr, "[inplace-dylib] bad sym idx %u\\n", rsym);
\t\t\t\t\treturn -1;
\t\t\t\t}
\t\t\t\tconst auto &sym = symtab[rsym];
\t\t\t\tuintptr_t val = 0;
\t\t\t\tif (sym.shndx != UML_SHN_UNDEF) {
\t\t\t\t\tif (!signed_runtime_address(signed_bias, sym.value, val)) return -1;
\t\t\t\t} else {
\t\t\t\t\tconst char *name = strtab + sym.name;
\t\t\t\t\tvoid *resolved = resolve_symbol(name);
\t\t\t\t\tif (resolved == nullptr && UML_ELF64_ST_BIND(sym.info) != UML_STB_WEAK) {
\t\t\t\t\t\tfprintf(stderr, "[inplace-dylib] unresolved Darwin symbol: %s\\n", name);
\t\t\t\t\t\treturn -1;
\t\t\t\t\t}
\t\t\t\t\tval = reinterpret_cast<uintptr_t>(resolved);
\t\t\t\t}
\t\t\t\tif (!checked_add_signed(val, r.addend, val)) return -1;
\t\t\t\t*dst = val;
\t\t\t}
\t\t\treturn 0;
\t\t};
\t\tif (apply_list(rela_va, relasz, total_rela) != 0 ||
\t\t    apply_list(jmprel_va, pltrelsz, total_jmprel) != 0)
\t\t\treturn 126;
\t}

\tif (reject_writable_executable_regions(minimum, maximum) != 0)
\t\treturn 126;

\tfprintf(stderr, "[inplace-dylib] relocated %zu RELA + %zu JMPREL in-place (ZERO vm_remap!); entering Linux at %#lx (base=%#lx signed_bias=%#llx)\\n",
\t\ttotal_rela, total_jmprel,
\t\t(unsigned long)entry_address, (unsigned long)base, (long long)signed_bias);
\tfflush(stderr);

\tconst auto entry = reinterpret_cast<int (*)(int, char **, char **)>(entry_address);
\tconst ::uml::runtime::KernelSignalScope kernel_signals{minimum, maximum};
\tif (entering != nullptr)
\t\tentering(context);
\treturn entry(argc, argv, envp);
}

} // anonymous
"""
        s = must_replace(s, 'extern "C" int uml_elf_run(', inplace_code + '\nextern "C" int uml_elf_run(', "elf_loader.cpp marker")
        old_call = """\ttry {
\t\treturn run_elf(image, image_size, load_bias, window_start,"""
        new_call = """\ttry {
\t\tif (g_inplace_dylib_base != 0 &&
\t\t    reinterpret_cast<uintptr_t>(image) == g_inplace_dylib_base &&
\t\t    image_size == g_inplace_dylib_span)
\t\t\treturn run_elf_inplace_dylib(image, image_size, window_start,
\t\t\t\twindow_end, argc, argv, envp, entering, context);
\t\treturn run_elf(image, image_size, load_bias, window_start,"""
        return must_replace(s, old_call, new_call, "elf_loader.cpp call")

    patch_file(os.path.join(root, "darwin/emulator/loader/elf_loader.cpp"), patch_elf_loader)
    print("Applied Kernarium zero-vm_remap iOS dylib patches cleanly.")


if __name__ == "__main__":
    main()
