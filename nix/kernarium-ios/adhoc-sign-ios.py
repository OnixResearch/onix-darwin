#!/usr/bin/env python3
"""Ad-hoc sign a 64-bit arm64 Mach-O binary with Apple CoreEntitlements DER (slot 7).

iOS 15+ / 26+ AMFI rejects binaries that carry XML entitlements (slot 5) without
a matching DER entitlements blob (slot 7, magic 0xfade7172). Open-source sigtool
omits slot 7, so this pure-Python signer emits an Apple-compatible v20400 SHA-256
ad-hoc SuperBlob containing CodeDirectory (slot 0), empty Requirements (slot 2),
XML entitlements (slot 5), DER entitlements (slot 7), and empty CMS wrapper (0x10000).
"""

import argparse
import hashlib
import os
import plistlib
import struct

MH_MAGIC_64 = 0xFEEDFACF
LC_SEGMENT_64 = 0x19
LC_CODE_SIGNATURE = 0x1D

CSMAGIC_EMBEDDED_SIGNATURE = 0xFADE0CC0
CSMAGIC_CODEDIRECTORY = 0xFADE0C02
CSMAGIC_REQUIREMENTS = 0xFADE0C01
CSMAGIC_EMBEDDED_ENTITLEMENTS = 0xFADE7171
CSMAGIC_EMBEDDED_DER_ENTITLEMENTS = 0xFADE7172
CSMAGIC_BLOBWRAPPER = 0xFADE0B01

CSSLOT_CODEDIRECTORY = 0
CSSLOT_REQUIREMENTS = 2
CSSLOT_ENTITLEMENTS = 5
CSSLOT_DER_ENTITLEMENTS = 7
CSSLOT_SIGNATURESLOT = 0x10000

PAGE_SHIFT = 14
PAGE_SIZE = 1 << PAGE_SHIFT


def der_len(n: int) -> bytes:
    if n < 0x80:
        return bytes([n])
    enc = n.to_bytes((n.bit_length() + 7) // 8, "big")
    return bytes([0x80 | len(enc)]) + enc


def der_tlv(tag: int, body: bytes) -> bytes:
    return bytes([tag]) + der_len(len(body)) + body


def encode_der_value(val) -> bytes:
    if isinstance(val, bool):
        return der_tlv(0x01, b"\xff" if val else b"\x00")
    if isinstance(val, int):
        if val == 0:
            b = b"\x00"
        else:
            b = val.to_bytes((val.bit_length() + 8) // 8, "big", signed=True)
        return der_tlv(0x02, b)
    if isinstance(val, str):
        return der_tlv(0x0C, val.encode("utf-8"))
    if isinstance(val, list):
        return der_tlv(0x30, b"".join(encode_der_value(v) for v in val))
    if isinstance(val, dict):
        items = b"".join(
            der_tlv(0x30, der_tlv(0x0C, k.encode("utf-8")) + encode_der_value(val[k]))
            for k in sorted(val.keys())
        )
        return der_tlv(0xB0, items)
    raise TypeError(f"unsupported entitlement value type: {type(val).__name__}")


def encode_core_entitlements_der(plist_dict: dict) -> bytes:
    # Application[16] { INTEGER 1, Context[16] { SEQUENCE { UTF8String key, val } ... } }
    body = der_tlv(0x02, b"\x01") + encode_der_value(plist_dict)
    return der_tlv(0x70, body)


def align_up(v: int, a: int) -> int:
    return (v + a - 1) & ~(a - 1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary", help="Path to 64-bit arm64 Mach-O binary (must already have LC_CODE_SIGNATURE)")
    ap.add_argument("--entitlements", required=True, help="XML entitlements plist path")
    ap.add_argument("--identifier", default=None, help="CodeDirectory identifier (defaults to basename)")
    args = ap.parse_args()

    ident = (args.identifier or os.path.basename(args.binary)).encode("utf-8") + b"\x00"
    xml_bytes = open(args.entitlements, "rb").read()
    plist_dict = plistlib.loads(xml_bytes)
    der_bytes = encode_core_entitlements_der(plist_dict)

    data = bytearray(open(args.binary, "rb").read())
    magic, _cpu, _sub, _ft, ncmds, _sizeofcmds, _flags, _res = struct.unpack_from("<IIIIIIII", data, 0)
    if magic != MH_MAGIC_64:
        raise SystemExit(f"error: {args.binary} is not a 64-bit little-endian Mach-O")

    off = 32
    linkedit_off = None
    codesig_cmd_off = None
    exec_seg_base = 0
    exec_seg_limit = 0
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", data, off)
        if cmd == LC_SEGMENT_64:
            segname = data[off + 8 : off + 24].split(b"\x00", 1)[0]
            if segname == b"__TEXT":
                _vmaddr, _vmsize, fileoff, filesize = struct.unpack_from("<QQQQ", data, off + 24)
                exec_seg_base = fileoff
                exec_seg_limit = filesize
            elif segname == b"__LINKEDIT":
                linkedit_off = off
        elif cmd == LC_CODE_SIGNATURE:
            codesig_cmd_off = off
        off += cmdsize

    if linkedit_off is None or codesig_cmd_off is None:
        raise SystemExit("error: binary must contain __LINKEDIT and LC_CODE_SIGNATURE (pre-sign with sigtool first)")

    sig_off, _old_sig_sz = struct.unpack_from("<II", data, codesig_cmd_off + 8)
    code_limit = sig_off
    # Truncate old signature payload back to code_limit
    del data[code_limit:]

    # Build auxiliary blobs
    req_blob = struct.pack(">III", CSMAGIC_REQUIREMENTS, 12, 0)
    xml_blob = struct.pack(">II", CSMAGIC_EMBEDDED_ENTITLEMENTS, 8 + len(xml_bytes)) + xml_bytes
    der_blob = struct.pack(">II", CSMAGIC_EMBEDDED_DER_ENTITLEMENTS, 8 + len(der_bytes)) + der_bytes
    cms_blob = struct.pack(">II", CSMAGIC_BLOBWRAPPER, 8)

    # Compute CodeDirectory layout (v20400, SHA-256, adhoc, nSpecialSlots=7)
    n_special = 7
    n_code = (code_limit + PAGE_SIZE - 1) // PAGE_SIZE
    cd_hdr_size = 88  # v20400: 11*4 + 4 + 4 + 4 + 4 + 8 + 8 + 8 + 8 = 88 bytes
    ident_off = cd_hdr_size
    hash_off = ident_off + len(ident) + n_special * 32
    cd_size = hash_off + n_code * 32

    # Compute final SuperBlob size so we can update LC_CODE_SIGNATURE and __LINKEDIT BEFORE hashing pages!
    slots = [
        (CSSLOT_CODEDIRECTORY, cd_size),
        (CSSLOT_REQUIREMENTS, len(req_blob)),
        (CSSLOT_ENTITLEMENTS, len(xml_blob)),
        (CSSLOT_DER_ENTITLEMENTS, len(der_blob)),
        (CSSLOT_SIGNATURESLOT, len(cms_blob)),
    ]
    sb_hdr_size = 12 + 8 * len(slots)
    total_sb_size = sb_hdr_size + sum(sz for _, sz in slots)
    padded_sig_size = align_up(total_sb_size, 16)

    # Update LC_CODE_SIGNATURE datasize and __LINKEDIT filesize/vmsize BEFORE hashing
    struct.pack_into("<II", data, codesig_cmd_off + 8, code_limit, padded_sig_size)
    le_vmaddr, le_vmsize, le_fileoff, _le_filesz = struct.unpack_from("<QQQQ", data, linkedit_off + 24)
    new_le_filesz = (code_limit + padded_sig_size) - le_fileoff
    new_le_vmsize = max(le_vmsize, align_up(new_le_filesz, PAGE_SIZE))
    struct.pack_into("<QQQQ", data, linkedit_off + 24, le_vmaddr, new_le_vmsize, le_fileoff, new_le_filesz)

    # Special hashes (-7 .. -1)
    zero32 = b"\x00" * 32
    special_hashes = [
        hashlib.sha256(der_blob).digest(),  # -7: CSSLOT_DER_ENTITLEMENTS
        zero32,                              # -6
        hashlib.sha256(xml_blob).digest(),  # -5: CSSLOT_ENTITLEMENTS
        zero32,                              # -4
        zero32,                              # -3
        hashlib.sha256(req_blob).digest(),  # -2: CSSLOT_REQUIREMENTS
        zero32,                              # -1: Info.plist (not bound)
    ]
    code_hashes = [
        hashlib.sha256(data[i * PAGE_SIZE : min((i + 1) * PAGE_SIZE, code_limit)]).digest()
        for i in range(n_code)
    ]

    cd_hdr = struct.pack(
        ">IIIIIIIIIBBBBIIIIQQQQ",
        CSMAGIC_CODEDIRECTORY,
        cd_size,
        0x20400,           # version
        0x00000002,        # CS_ADHOC
        hash_off,
        ident_off,
        n_special,
        n_code,
        code_limit,
        32,                # hashSize (SHA-256)
        2,                 # hashType (SHA-256)
        0,                 # platform
        PAGE_SHIFT,        # pageSize log2 (14 -> 16 KiB)
        0,                 # spare2
        0,                 # scatterOffset
        0,                 # teamOffset
        0,                 # spare3
        0,                 # codeLimit64
        exec_seg_base,     # execSegBase
        exec_seg_limit,    # execSegLimit
        1,                 # execSegFlags (CS_EXECSEG_MAIN_BINARY)
    )
    assert len(cd_hdr) == cd_hdr_size
    cd_blob = cd_hdr + ident + b"".join(special_hashes) + b"".join(code_hashes)
    assert len(cd_blob) == cd_size

    # Assemble SuperBlob
    blobs = [
        (CSSLOT_CODEDIRECTORY, cd_blob),
        (CSSLOT_REQUIREMENTS, req_blob),
        (CSSLOT_ENTITLEMENTS, xml_blob),
        (CSSLOT_DER_ENTITLEMENTS, der_blob),
        (CSSLOT_SIGNATURESLOT, cms_blob),
    ]
    sb = bytearray(struct.pack(">III", CSMAGIC_EMBEDDED_SIGNATURE, total_sb_size, len(blobs)))
    cur_off = sb_hdr_size
    for slot_id, blob in blobs:
        sb += struct.pack(">II", slot_id, cur_off)
        cur_off += len(blob)
    for _slot_id, blob in blobs:
        sb += blob
    sb += b"\x00" * (padded_sig_size - len(sb))

    data += sb
    with open(args.binary, "wb") as fh:
        fh.write(data)
    cdhash = hashlib.sha256(cd_blob).hexdigest()[:40]
    print(f"Signed {args.binary} (adhoc + XML + DER slot 7): CDHash={cdhash}")


if __name__ == "__main__":
    main()
