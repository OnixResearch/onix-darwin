#!/usr/bin/env python3
"""Pack a Linux AArch64 ET_DYN vmlinux into a zero-vm_remap Mach-O arm64 dylib.

Layout (16 KiB page aligned, single executable __TEXT segment for iOS TXM):
  0x00000000 .. 0x4000 + text_split : __TEXT     (R-X) Mach-O header + vmlinux code/ro
  ...        .. 0x4000 + elf_span   : __DATA     (RW-) vmlinux data/got/bss
  ...        .. 0x4000 + window_sz  : __KWINDOW  (---/RW-, filesize=0) UML RAM/aux/shmem aperture
  ...                               : __LINKEDIT (R--)

Zero W+X pages and zero DT_RELA/DT_JMPREL relocations inside __TEXT are verified
before emitting the Mach-O image. UUID is deterministic (SHA-256 of payload).
"""

import argparse
import hashlib
import json
import struct
import sys

PAGE = 0x4000
PT_LOAD = 1
PT_DYNAMIC = 2
PF_X = 1
PF_W = 2
DT_NULL = 0
DT_RELA = 7
DT_RELASZ = 8
DT_PLTRELSZ = 2
DT_JMPREL = 23

PLATFORM_IDS = {
    "macos": (1, 0x000F0000, 0x000F0000),  # macOS 15.0
    "ios": (2, 0x00120000, 0x00120000),    # iOS 18.0
}


def align_down(val, align):
    return val & ~(align - 1)


def align_up(val, align):
    return (val + align - 1) & ~(align - 1)


def seg_cmd(name, vmaddr, vmsize, fileoff, filesize, maxprot, initprot, sections=(), flags=0):
    cmdsize = 72 + 80 * len(sections)
    out = struct.pack(
        "<II16sQQQQIIII",
        0x19,  # LC_SEGMENT_64
        cmdsize,
        name.encode("ascii").ljust(16, b"\x00"),
        vmaddr,
        vmsize,
        fileoff,
        filesize,
        maxprot,
        initprot,
        len(sections),
        flags,
    )
    for sectname, segname, addr, size, offset, align_pow, reloff, nreloc, sflags in sections:
        out += struct.pack(
            "<16s16sQQIIIIIIII",
            sectname.encode("ascii").ljust(16, b"\x00"),
            segname.encode("ascii").ljust(16, b"\x00"),
            addr,
            size,
            offset,
            align_pow,
            reloff,
            nreloc,
            sflags,
            0,
            0,
            0,
        )
    return out


def dylib_cmd(cmd, name, current_version):
    nb = name.encode("ascii") + b"\x00"
    cmdsize = (24 + len(nb) + 7) & ~7
    return struct.pack(
        "<IIIIII", cmd, cmdsize, 24, 2, current_version, 0x00010000
    ) + nb.ljust(cmdsize - 24, b"\x00")


def main():
    ap = argparse.ArgumentParser(description="Pack ELF64 AArch64 vmlinux into a Mach-O arm64 dylib")
    ap.add_argument("vmlinux", help="Input ELF64 ET_DYN AArch64 vmlinux")
    ap.add_argument("output", help="Output Mach-O arm64 dylib path")
    ap.add_argument("--platform", choices=sorted(PLATFORM_IDS), default="ios")
    ap.add_argument("--install-name", default="/bin/libvmlinux.dylib")
    ap.add_argument("--window-mib", type=int, default=2816, help="Total contiguous window size in MiB (default 2816 = 2.75 GiB)")
    ap.add_argument("--json-out", default=None, help="Optional JSON metadata output path")
    args = ap.parse_args()

    with open(args.vmlinux, "rb") as fh:
        raw = fh.read()

    if raw[:4] != b"\x7fELF" or raw[4] != 2 or raw[5] != 1:
        raise SystemExit("error: input is not a 64-bit little-endian ELF image")
    e_type, e_machine = struct.unpack_from("<HH", raw, 16)
    if e_type != 3 or e_machine != 183:
        raise SystemExit(f"error: expected ET_DYN AArch64 ELF (type=3, machine=183), got ({e_type}, {e_machine})")

    e_entry, e_phoff = struct.unpack_from("<QQ", raw, 24)
    e_phentsize, e_phnum = struct.unpack_from("<HH", raw, 54)

    loads = []
    dyn_seg = None
    for i in range(e_phnum):
        p = struct.unpack_from("<IIQQQQQQ", raw, e_phoff + i * e_phentsize)
        p_type, p_flags, p_offset, p_vaddr, _p_paddr, p_filesz, p_memsz, _p_align = p
        if p_type == PT_LOAD and p_memsz > 0:
            loads.append((p_flags, p_offset, p_vaddr, p_filesz, p_memsz))
        elif p_type == PT_DYNAMIC:
            dyn_seg = (p_offset, p_vaddr, p_filesz)

    if not loads:
        raise SystemExit("error: no PT_LOAD segments in vmlinux")

    elf_base = align_down(min(v for _, _, v, _, _ in loads), PAGE)
    elf_span = align_up(max(v + m for _, _, v, _, m in loads) - elf_base, PAGE)

    # First writable segment determines the clean R-X / RW- split.
    rw_starts = [align_down(v - elf_base, PAGE) for fl, _, v, _, _ in loads if fl & PF_W]
    if not rw_starts:
        raise SystemExit("error: no writable PT_LOAD segment found")
    first_rw = min(rw_starts)
    rx_before_rw = [
        align_up(v + m - elf_base, PAGE)
        for fl, _, v, _, m in loads
        if (fl & PF_X) and (v - elf_base) < first_rw
    ]
    if not rx_before_rw:
        raise SystemExit("error: no executable PT_LOAD segment precedes writable data")
    text_split = max(rx_before_rw)
    if text_split > first_rw:
        raise SystemExit(
            f"error: executable range {hex(text_split)} overlaps writable data at {hex(first_rw)}"
        )

    # Record any post-data executable segments (e.g. .exit.text) for diagnostics.
    tail_exec_ranges = []
    for fl, _, v, _, m in loads:
        if (fl & PF_X) and (v - elf_base) >= text_split:
            tail_exec_ranges.append([hex(v), hex(v + m)])

    window_total = args.window_mib * 1024 * 1024
    if window_total <= elf_span:
        raise SystemExit(f"error: window ({hex(window_total)}) must exceed elf_span ({hex(elf_span)})")
    kwindow_vmsize = window_total - elf_span

    vimg = bytearray(elf_span)
    for _fl, p_offset, p_vaddr, p_filesz, p_memsz in loads:
        rel = p_vaddr - elf_base
        assert 0 <= rel and rel + p_memsz <= elf_span
        if p_filesz > 0:
            vimg[rel : rel + p_filesz] = raw[p_offset : p_offset + p_filesz]

    assert vimg[:4] == b"\x7fELF", "ELF header missing at image start"
    entry_rel = e_entry - elf_base
    if not (0 <= entry_rel < text_split):
        raise SystemExit(f"error: entry {hex(e_entry)} outside __TEXT split {hex(text_split)}")

    # Verify zero relocations target __TEXT [0 .. text_split).
    rela_count = 0
    jmprel_count = 0
    if dyn_seg is not None:
        dyn_off, _dyn_va, dyn_sz = dyn_seg
        tags = {}
        for off in range(dyn_off, dyn_off + dyn_sz, 16):
            d_tag, d_val = struct.unpack_from("<qQ", raw, off)
            if d_tag == DT_NULL:
                break
            tags[d_tag] = d_val
        for va_tag, sz_tag, label in (
            (DT_RELA, DT_RELASZ, "DT_RELA"),
            (DT_JMPREL, DT_PLTRELSZ, "DT_JMPREL"),
        ):
            va = tags.get(va_tag, 0)
            sz = tags.get(sz_tag, 0)
            if sz == 0:
                continue
            rel_base = va - elf_base
            n = sz // 24
            if label == "DT_RELA":
                rela_count = n
            else:
                jmprel_count = n
            for idx in range(n):
                r_offset, _r_info, _r_addend = struct.unpack_from("<QQq", vimg, rel_base + idx * 24)
                dst_rel = r_offset - elf_base
                if dst_rel < text_split:
                    raise SystemExit(
                        f"error: {label}[{idx}] targets __TEXT offset {hex(dst_rel)} < {hex(text_split)}"
                    )

    text_vmsize = PAGE + text_split
    data_vmaddr = text_vmsize
    data_vmsize = elf_span - text_split
    kwin_vmaddr = data_vmaddr + data_vmsize
    link_vmaddr = kwin_vmaddr + kwindow_vmsize
    link_fileoff = text_vmsize + data_vmsize
    linkedit_data = b"\x00" * 16

    plat_id, minos, sdk = PLATFORM_IDS[args.platform]
    uuid_digest = hashlib.sha256(
        vimg + f"|{args.platform}|{args.install_name}|{window_total}".encode("ascii")
    ).digest()[:16]

    cmds = [
        seg_cmd(
            "__TEXT", 0x0, text_vmsize, 0x0, text_vmsize, 5, 5,
            [("__text", "__TEXT", PAGE, text_split, PAGE, 14, 0, 0, 0x80000400)],
        ),
        seg_cmd(
            "__DATA", data_vmaddr, data_vmsize, data_vmaddr, data_vmsize, 3, 3,
            [("__data", "__DATA", data_vmaddr, data_vmsize, data_vmaddr, 14, 0, 0, 0x0)],
        ),
        seg_cmd("__KWINDOW", kwin_vmaddr, kwindow_vmsize, 0, 0, 3, 0, []),
        seg_cmd("__LINKEDIT", link_vmaddr, PAGE, link_fileoff, len(linkedit_data), 1, 1, []),
        struct.pack("<II" + "I" * 10, 0x80000022, 48, *([0] * 10)),  # LC_DYLD_INFO_ONLY
        dylib_cmd(0x0D, args.install_name, 0x00010000),  # LC_ID_DYLIB
        dylib_cmd(0x0C, "/usr/lib/libSystem.B.dylib", 0x054C0000),  # LC_LOAD_DYLIB
        struct.pack("<IIIIII", 0x32, 24, plat_id, minos, sdk, 0),  # LC_BUILD_VERSION
        struct.pack("<II", 0x1B, 24) + uuid_digest,  # LC_UUID
        struct.pack("<IIIIII", 0x02, 24, link_fileoff, 0, link_fileoff, len(linkedit_data)),  # LC_SYMTAB
        struct.pack("<II" + "I" * 18, 0x0B, 80, *([0] * 18)),  # LC_DYSYMTAB
    ]

    lc_blob = b"".join(cmds)
    hdr = struct.pack(
        "<IIIIIIII",
        0xFEEDFACF,   # MH_MAGIC_64
        0x0100000C,   # CPU_TYPE_ARM64
        0,            # CPU_SUBTYPE_ARM64_ALL
        6,            # MH_DYLIB
        len(cmds),
        len(lc_blob),
        0x00100085,   # MH_NOUNDEFS | MH_DYLDLINK | MH_TWOLEVEL | MH_NO_REEXPORTED_DYLIBS
        0,
    )
    assert len(hdr) + len(lc_blob) <= PAGE
    page0 = (hdr + lc_blob).ljust(PAGE, b"\x00")

    with open(args.output, "wb") as out:
        out.write(page0)
        out.write(vimg[:text_split])
        out.write(vimg[text_split:])
        out.write(linkedit_data)

    meta = {
        "platform": args.platform,
        "install_name": args.install_name,
        "elf_base": hex(elf_base),
        "entry_rel": hex(entry_rel),
        "text_split": hex(text_split),
        "elf_span": hex(elf_span),
        "window_total": hex(window_total),
        "rela_count": rela_count,
        "jmprel_count": jmprel_count,
        "tail_exec_ranges": tail_exec_ranges,
        "output_bytes": PAGE + len(vimg) + len(linkedit_data),
    }
    if args.json_out:
        with open(args.json_out, "w") as jf:
            json.dump(meta, jf, indent=2, sort_keys=True)
            jf.write("\n")
    print(json.dumps(meta, sort_keys=True))


if __name__ == "__main__":
    main()
