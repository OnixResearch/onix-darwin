# SPDX-License-Identifier: Apache-2.0
# Repo-wide one-way code-quality ratchets:
#   - `AGENTS.md` Engineering & Code-Quality Invariants preserved
#   - `nix/packages/onix-iosd.nix` <= 120 lines
#   - Remaining `tools/**/*.py` AST-valid with zero bare `except:` clauses
#   - Workspace-wide Rust (`crates/*/src/*.rs`) <= 1600 lines & zero `#[allow(...)]` suppressions
#   - Strict FCIS purity proof for `crates/onix-iosd/src/core.rs` (`#![forbid(unsafe_code)]`,
#     zero fs/net/process/env/clock/thread/libc I/O; unit suite verified by `cargo test` in build)
{ pkgs, self, system, packages }:

{
  code-quality-ratchet-check = pkgs.runCommand "onix-darwin-code-quality-ratchet-check"
    {
      nativeBuildInputs = [ pkgs.python3 ];
    }
    ''
      set -euo pipefail
      python3 - "${self}" <<"PY"
import ast
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])

# ---------------------------------------------------------------------------
# 1. Repo-wide one-way quality ratchets
# ---------------------------------------------------------------------------
agents_md = root / "AGENTS.md"
assert agents_md.is_file(), "AGENTS.md missing"
agents_txt = agents_md.read_text(encoding="utf-8")
assert "## Engineering & Code-Quality Invariants" in agents_txt, (
    "AGENTS.md must contain '## Engineering & Code-Quality Invariants'"
)

iosd_nix = root / "nix" / "packages" / "onix-iosd.nix"
assert iosd_nix.is_file(), "nix/packages/onix-iosd.nix missing"
iosd_nix_lines = iosd_nix.read_text(encoding="utf-8").splitlines()
assert len(iosd_nix_lines) <= 120, (
    f"One-way ratchet violation: nix/packages/onix-iosd.nix has {len(iosd_nix_lines)} lines (max 120)"
)

# AST-scan any remaining tools/**/*.py for valid Python 3 syntax and zero bare except: clauses
py_files = sorted((root / "tools").rglob("*.py"))
bare_except_violations = []
for py_path in py_files:
    rel = py_path.relative_to(root)
    src = py_path.read_text(encoding="utf-8")
    tree = ast.parse(src, filename=str(rel))
    for node in ast.walk(tree):
        if isinstance(node, ast.ExceptHandler) and node.type is None:
            bare_except_violations.append(f"{rel}:{node.lineno}: bare 'except:' clause")

assert not bare_except_violations, (
    "Bare except violations:\n" + "\n".join(bare_except_violations)
)

# Legacy Python tools/onix-iosd/ must remain deleted after Rust port
assert not (root / "tools" / "onix-iosd").exists(), (
    "RATCHET VIOLATION: legacy tools/onix-iosd/ must remain deleted after Rust port"
)

# ---------------------------------------------------------------------------
# 2. Workspace-wide Rust modular file-size & zero-#[allow(...)] ratchet
# ---------------------------------------------------------------------------
MAX_RS_LINES = 1600
allow_re = re.compile(r"#\s*!?\s*\[\s*allow\s*\(")
rs_files = sorted((root / "crates").glob("*/src/**/*.rs"))
assert rs_files, "Expected Rust files under crates/*/src/"
for rs_path in rs_files:
    rel = rs_path.relative_to(root)
    txt = rs_path.read_text(encoding="utf-8")
    lines = txt.splitlines()
    assert not allow_re.search(txt), f"SUPPRESSION VIOLATION: {rel} contains #[allow(...)]"
    assert len(lines) <= MAX_RS_LINES, (
        f"FILE-SIZE RATCHET VIOLATION: {rel} has {len(lines)} lines (max {MAX_RS_LINES})"
    )

# ---------------------------------------------------------------------------
# 3. Functional Core purity proof for `crates/onix-iosd/src/core.rs`
# ---------------------------------------------------------------------------
core_path = root / "crates" / "onix-iosd" / "src" / "core.rs"
assert core_path.is_file(), "Missing crates/onix-iosd/src/core.rs"
core_src = core_path.read_text(encoding="utf-8")
assert "#![forbid(unsafe_code)]" in core_src or "forbid(unsafe_code)" in core_src, (
    "crates/onix-iosd/src/core.rs must declare forbid(unsafe_code)"
)

# Strip comments before scanning for forbidden I/O/ambient symbols
stripped = re.sub(r"//.*", "", core_src)
stripped = re.sub(r"/\*.*?\*/", "", stripped, flags=re.S)

FORBIDDEN_CORE_PATTERNS = [
    (r"\bstd::fs\b", "std::fs"),
    (r"\bstd::net\b", "std::net"),
    (r"\bstd::os::unix::net\b", "std::os::unix::net"),
    (r"\bstd::process\b", "std::process"),
    (r"\bstd::env\b", "std::env"),
    (r"\bstd::time\b", "std::time"),
    (r"\bstd::thread\b", "std::thread"),
    (r"\blibc::", "libc"),
    (r"\bFile::open\b", "File::open"),
    (r"\bCommand::new\b", "Command::new"),
    (r"\bUnixStream\b", "UnixStream"),
    (r"\bUnixListener\b", "UnixListener"),
]
purity_violations = []
for pat, label in FORBIDDEN_CORE_PATTERNS:
    if re.search(pat, stripped):
        purity_violations.append(f"crates/onix-iosd/src/core.rs: forbidden ambient/I/O reference '{label}'")

assert not purity_violations, (
    "Functional Core purity violations:\n" + "\n".join(purity_violations)
)

# ---------------------------------------------------------------------------
# 4. Noble .npkg v3 Admission & W^X RX Monotonic TCB Ratchet
# ---------------------------------------------------------------------------
def strip_rust_comments(src: str) -> str:
    s = re.sub(r"/\*.*?\*/", "", src, flags=re.S)
    return re.sub(r"//.*", "", s)

amx_core_path = root / "crates" / "onix-darwin-core" / "src" / "noble_npkg_amx.rs"
assert amx_core_path.is_file(), "Missing crates/onix-darwin-core/src/noble_npkg_amx.rs"
amx_core_code = strip_rust_comments(amx_core_path.read_text(encoding="utf-8"))
assert not re.search(r"\bunsafe\b", amx_core_code), (
    "TCB RATCHET VIOLATION: crates/onix-darwin-core/src/noble_npkg_amx.rs must have 0 unsafe blocks"
)
assert not re.search(r"\blibc::(mmap|mprotect|munmap)\b", amx_core_code), (
    "TCB RATCHET VIOLATION: noble_npkg_amx.rs must remain pure-core with 0 mmap/mprotect syscalls"
)

# Single PROT_EXEC sink workspace-wide: strictly inside crates/onix-noble-qwen3-serve/src/rx_seal.rs
prot_exec_hits = []
banned_legacy_hits = []
BANNED_LEGACY_SYMBOLS = [
    (r"\bseal_rx_from_admitted_npkg_v3\b", "seal_rx_from_admitted_npkg_v3"),
    (r"\bLegacyBundleDir\b", "LegacyBundleDir"),
    (r"--bundle-dir", "--bundle-dir"),
    (r"if\s+!loaded\.fn_catalog\.is_empty\(\)", "if !loaded.fn_catalog.is_empty()"),
]
for rs_path in rs_files:
    rel = str(rs_path.relative_to(root))
    code = strip_rust_comments(rs_path.read_text(encoding="utf-8"))
    for _ in re.finditer(r"\bPROT_EXEC\b", code):
        prot_exec_hits.append(rel)
    for pat, label in BANNED_LEGACY_SYMBOLS:
        if re.search(pat, code):
            banned_legacy_hits.append(f"{rel}: banned legacy symbol/bypass '{label}'")

assert not banned_legacy_hits, (
    "TCB RATCHET VIOLATION (banned legacy bypasses reappeared):\n" + "\n".join(banned_legacy_hits)
)
assert prot_exec_hits == ["crates/onix-noble-qwen3-serve/src/rx_seal.rs"], (
    f"TCB RATCHET VIOLATION: PROT_EXEC must appear in exactly 1 site "
    f"(crates/onix-noble-qwen3-serve/src/rx_seal.rs), found {prot_exec_hits}"
)

rx_seal_path = root / "crates" / "onix-noble-qwen3-serve" / "src" / "rx_seal.rs"
rx_seal_raw = rx_seal_path.read_text(encoding="utf-8")
rx_seal_code = strip_rust_comments(rx_seal_raw)
assert re.search(
    r"pub\s+fn\s+seal_rx\s*\(\s*admitted:\s*&NpkgV3Admitted<'_>,\s*permit:\s*SealPermit,?\s*\)",
    rx_seal_code,
), "TCB RATCHET VIOLATION: rx_seal::NobleAdmittedAmxV2::seal_rx must require (&NpkgV3Admitted, SealPermit)"
assert not re.search(r"pub\s+fn\s+new\s*\(", rx_seal_code), (
    "TCB RATCHET VIOLATION: rx_seal.rs must not expose a bypass constructor pub fn new()"
)
assert not re.search(r"#\[\s*derive\s*\([^)]*\b(Clone|Copy|Default|Deserialize)\b", rx_seal_code), (
    "TCB RATCHET VIOLATION: NobleAdmittedAmxV2 must not derive Clone/Copy/Default/Deserialize"
)
compile_fail_proofs = len(re.findall(r"```compile_fail", rx_seal_raw))
assert compile_fail_proofs >= 3, (
    f"TCB RATCHET VIOLATION: rx_seal.rs must retain >= 3 compile_fail forgery proofs (got {compile_fail_proofs})"
)

admit_path = root / "crates" / "onix-noble-qwen3-serve" / "src" / "admit.rs"
admit_code = strip_rust_comments(admit_path.read_text(encoding="utf-8"))
admit_calls = len(re.findall(r"\bverify_npkg_v3_and_admit\s*\(", admit_code))
assert admit_calls <= 2, (
    f"TCB RATCHET VIOLATION: admit.rs verify_npkg_v3_and_admit call sites={admit_calls} (max 2: 1 waist + 1 tamper self-test)"
)

print(
    f"code-quality-ratchet-check passed "
    f"(onix-iosd.nix={len(iosd_nix_lines)} lines <= 120, "
    f"{len(rs_files)} Rust modules <= {MAX_RS_LINES} lines & 0 #[allow(...)], "
    f"{len(py_files)} remaining tools/**/*.py AST-clean, onix-iosd core.rs purity verified, "
    f"Noble TCB waist verified: PROT_EXEC=1, verify_npkg_v3_and_admit={admit_calls}<=2, "
    f"noble_npkg_amx unsafe=0, compile_fail={compile_fail_proofs}>=3)"
)
PY
      echo "code-quality-ratchet-check passed" > "$out"
    '';
}
