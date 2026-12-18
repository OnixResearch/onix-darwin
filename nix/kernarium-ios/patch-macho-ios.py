#!/usr/bin/env python3
"""Rewrite LC_BUILD_VERSION in a 64-bit arm64 Mach-O binary to iOS 18.0 (platform=2).

Used inside the Nix sandbox so zero proprietary Apple tools (such as vtool) are required.
"""

import struct
import sys

MH_MAGIC_64 = 0xFEEDFACF
LC_BUILD_VERSION = 0x32
PLATFORM_IOS = 2
IOS_18_0 = 0x00120000


def main():
    if len(sys.argv) != 3:
        raise SystemExit(f"usage: {sys.argv[0]} <input-macho> <output-macho>")
    src, dst = sys.argv[1], sys.argv[2]
    data = bytearray(open(src, "rb").read())
    magic, _cputype, _cpusubtype, _filetype, ncmds, _sizeofcmds, _flags, _res = struct.unpack_from(
        "<IIIIIIII", data, 0
    )
    if magic != MH_MAGIC_64:
        raise SystemExit(f"error: {src} is not a 64-bit little-endian Mach-O (magic={hex(magic)})")

    off = 32
    patched = 0
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", data, off)
        if cmd == LC_BUILD_VERSION:
            struct.pack_into("<III", data, off + 8, PLATFORM_IOS, IOS_18_0, IOS_18_0)
            patched += 1
        off += cmdsize

    if patched != 1:
        raise SystemExit(f"error: expected 1 LC_BUILD_VERSION in {src}, found {patched}")

    with open(dst, "wb") as fh:
        fh.write(data)


if __name__ == "__main__":
    main()
