{ pkgs, self, packages }:

{
  license-firewall = pkgs.runCommand "onix-darwin-license-firewall"
    {
      nativeBuildInputs = [ pkgs.python3 ];
    }
    ''
      set -euo pipefail
      python3 - "${self}" <<"PY"
import os, re, sys

root = sys.argv[1]
blocked_patterns = [
    ("vinitjogani/runway", re.compile(r"github\.com[:/]vinitjogani/runway", re.I)),
    ("oosexgang/xnu-opencore", re.compile(r"github\.com[:/]oosexgang/xnu-opencore", re.I)),
]
scan_exts = (".nix", ".toml", ".lock", ".py", ".sh", ".c", ".swift", ".rs")
violations = []
for dirpath, dirnames, filenames in os.walk(root):
    rel_dir = os.path.relpath(dirpath, root)
    if rel_dir.startswith((".git", "docs", "LICENSES")):
        dirnames[:] = []
        continue
    for fn in filenames:
        if fn in ("README.md", "AGENTS.md", "FIREWALL.md") or fn.endswith(".md"):
            continue
        if not (fn.endswith(scan_exts) or fn == "flake.nix"):
            continue
        p = os.path.join(dirpath, fn)
        rel = os.path.relpath(p, root)
        if rel == "nix/checks/firewall.nix":
            continue
        txt = open(p, "r", encoding="utf-8", errors="ignore").read()
        for name, pat in blocked_patterns:
            if pat.search(txt):
                violations.append(f"{rel}: references unlicensed blocked upstream {name}")

assert not violations, "License firewall violations:\n" + "\n".join(violations)
assert os.path.isfile(os.path.join(root, "LICENSE"))
assert os.path.isfile(os.path.join(root, "LICENSES/FIREWALL.md"))
print("onix-darwin license-firewall check passed.")
PY
      echo "license-firewall passed" > "$out"
    '';

  zero-apple-binaries = pkgs.runCommand "onix-darwin-zero-apple-binaries"
    {
      nativeBuildInputs = [ pkgs.python3 ];
    }
    ''
      set -euo pipefail
      python3 - "${self}" <<"PY"
import os, sys

root = sys.argv[1]
forbidden_exts = (".ipsw", ".dmg", ".ipa", ".im4p", ".im4m", ".im4r", ".trustcache", ".tc")
forbidden_names = {"kc-apple.bin", "kernelcache", "bootkc", "sptm", "txm"}
bad = []
for dirpath, dirnames, filenames in os.walk(root):
    if ".git" in dirnames:
        dirnames.remove(".git")
    for fn in filenames:
        low = fn.lower()
        if low in forbidden_names or any(low.endswith(ext) for ext in forbidden_exts):
            bad.append(os.path.relpath(os.path.join(dirpath, fn), root))
        if low.endswith(".sdk") or "iphoneos" in low and ".sdk" in low:
            bad.append(os.path.relpath(os.path.join(dirpath, fn), root))
assert not bad, "Forbidden Apple binary artifacts found in repo:\n" + "\n".join(bad)
print("onix-darwin zero-apple-binaries check passed.")
PY
      echo "zero-apple-binaries passed" > "$out"
    '';
}
