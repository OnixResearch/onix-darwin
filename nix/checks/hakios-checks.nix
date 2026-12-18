# SPDX-License-Identifier: Apache-2.0
# Pure Nix sandbox smoke checks for HakiOS host tools and `onix-apple-vault`.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
in
lib.optionalAttrs isLinux {
  hakios-apfs-and-vault-smoke =
    let
      apfsTools = packages.hakios-apfs-tools;
      loaderEfi = packages.hakios-loader-efi;
      metalTests = packages.hakios-metal-tests;
      appleVault = packages.onix-apple-vault;
    in
    pkgs.runCommand "onix-darwin-hakios-apfs-and-vault-smoke"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        echo "==> 1. Verify hakios-metal-tests (321 fake-GPU tests)"
        test -x "${metalTests}/bin/hakios-metal-tests"
        "${metalTests}/bin/hakios-metal-tests" >"$tmp/metal.log" 2>&1
        tail -n 5 "$tmp/metal.log"
        grep -q "321 tests, 0 failed checks" "$tmp/metal.log"

        echo "==> 2. Verify hakios-loader-efi PE32+ ARM64 EFI binary"
        test -f "${loaderEfi}/share/hakios/loader.efi"
        efi_desc="$(file "${loaderEfi}/share/hakios/loader.efi")"
        echo "loader.efi: $efi_desc"
        echo "$efi_desc" | grep -qi "PE32+"
        echo "$efi_desc" | grep -qiE "Aarch64|ARM64"
        echo "$efi_desc" | grep -qi "EFI"
        echo "$efi_desc" | grep -qi "application"

        echo "==> 3. Verify onix-apple-vault init & 0700 permissions"
        "${appleVault}/bin/onix-apple-vault" init --vault-dir "$tmp/vault" --json >"$tmp/init.json"
        jq -e '.ok == true and .mode == "0o700"' "$tmp/init.json" >/dev/null
        for sub in ipsw simulators sdks vphone hakios manifests; do
          test -d "$tmp/vault/$sub"
          mode="$(stat -c '%a' "$tmp/vault/$sub")"
          test "$mode" = "700"
        done
        test -f "$tmp/vault/README.md"

        echo "==> 4. Rootless APFS round-trip via onix-apple-vault + hakios-apfs-wtest"
        mkdir -p "$tmp/apfs-src/nested"
        printf 'hello-hakios-apfs\n' > "$tmp/apfs-src/hello.txt"
        printf 'nested-payload-42\n' > "$tmp/apfs-src/nested/data.txt"

        "${appleVault}/bin/onix-apple-vault" apfs-create \
          --src "$tmp/apfs-src" \
          --out "$tmp/test.apfs" \
          --volume Data \
          --slack 512

        "${appleVault}/bin/onix-apple-vault" apfs-ls "$tmp/test.apfs" / | tee "$tmp/apfs-ls.txt"
        grep -q "hello.txt" "$tmp/apfs-ls.txt"
        grep -q "nested" "$tmp/apfs-ls.txt"

        cat_out="$("${appleVault}/bin/onix-apple-vault" apfs-cat "$tmp/test.apfs" /hello.txt)"
        test "$cat_out" = "hello-hakios-apfs"
        nested_out="$("${appleVault}/bin/onix-apple-vault" apfs-cat "$tmp/test.apfs" /nested/data.txt)"
        test "$nested_out" = "nested-payload-42"

        # Exercise APFS write path: mkdirs, files, purge
        "${apfsTools}/bin/hakios-apfs-wtest" mkdirs "$tmp/test.apfs" 8
        "${apfsTools}/bin/hakios-apfs-wtest" files "$tmp/test.apfs" 6 42
        "${apfsTools}/bin/hakios-apfs-wtest" purge "$tmp/test.apfs"

        echo "==> 5. Verify onix-apple-vault verify-manifest (positive & fail-closed negative)"
        printf 'synthetic-byo-placeholder-bytes\n' > "$tmp/vault/ipsw/sample.bin"
        sample_sha="$(sha256sum "$tmp/vault/ipsw/sample.bin" | awk '{print $1}')"

        cat > "$tmp/vault/manifests/good.json" <<EOF
        {
          "schema": "onix-apple-vault-manifest-v1",
          "vault_root": "$tmp/vault",
          "assets": [
            {
              "kind": "ipsw",
              "path": "ipsw/sample.bin",
              "sha256": "$sample_sha"
            }
          ],
          "non_claims": [
            "synthetic smoke fixture only; zero proprietary Apple binaries"
          ]
        }
        EOF

        "${appleVault}/bin/onix-apple-vault" verify-manifest "$tmp/vault/manifests/good.json" --json >"$tmp/verify-good.json"
        jq -e '.ok == true and .checked_hashes == 1 and .asset_count == 1' "$tmp/verify-good.json" >/dev/null

        "${appleVault}/bin/onix-apple-vault" verify-manifest "$tmp/vault/manifests/good.json" --metadata-only --json >"$tmp/verify-meta.json"
        jq -e '.ok == true and .metadata_only == true and .checked_hashes == 0' "$tmp/verify-meta.json" >/dev/null

        cat > "$tmp/vault/manifests/bad-nix-store.json" <<EOF
        {
          "schema": "onix-apple-vault-manifest-v1",
          "assets": [
            {
              "kind": "ipsw",
              "path": "/nix/store/00000000000000000000000000000000-forbidden/sample.ipsw",
              "sha256": "$sample_sha"
            }
          ],
          "non_claims": [
            "negative fixture testing /nix/store/ rejection"
          ]
        }
        EOF

        if "${appleVault}/bin/onix-apple-vault" verify-manifest "$tmp/vault/manifests/bad-nix-store.json" --metadata-only --json >"$tmp/verify-bad-store.json"; then
          echo "ERROR: verify-manifest unexpectedly accepted /nix/store/ path" >&2
          exit 1
        fi
        jq -e '.ok == false and (.errors | length > 0)' "$tmp/verify-bad-store.json" >/dev/null

        cat > "$tmp/vault/manifests/bad-secret.json" <<EOF
        {
          "schema": "onix-apple-vault-manifest-v1",
          "assets": [
            {
              "kind": "ipsw",
              "path": "$tmp/vault/ipsw/password=leak.bin",
              "sha256": "$sample_sha"
            }
          ],
          "non_claims": [
            "negative fixture testing secret marker rejection"
          ]
        }
        EOF

        if "${appleVault}/bin/onix-apple-vault" verify-manifest "$tmp/vault/manifests/bad-secret.json" --metadata-only --json >"$tmp/verify-bad-secret.json"; then
          echo "ERROR: verify-manifest unexpectedly accepted secret marker" >&2
          exit 1
        fi
        jq -e '.ok == false' "$tmp/verify-bad-secret.json" >/dev/null

        echo "==> 6. Verify onix-apple-vault inspect-ipa (synthetic Mach-O 64-bit & encrypted detection)"
        python3 - "$tmp" <<'PY'
        import plistlib, struct, sys, zipfile
        from pathlib import Path

        tmp = Path(sys.argv[1])

        def make_macho64(cputype, cpusubtype, platform_id, cryptid):
            # LC_BUILD_VERSION (0x32), size 24
            lc_build = struct.pack("<IIIIII", 0x32, 24, platform_id, (17 << 16), (17 << 16), 0)
            # LC_ENCRYPTION_INFO_64 (0x2C), size 24
            lc_enc = struct.pack("<IIIIII", 0x2C, 24, 0x4000, 0x1000, cryptid, 0)
            cmds = lc_build + lc_enc
            # mach_header_64: magic, cputype, cpusubtype, filetype(MH_EXECUTE=2), ncmds, sizeofcmds, flags, reserved
            hdr = struct.pack("<IiiIIIII", 0xFEEDFACF, cputype, cpusubtype, 2, 2, len(cmds), 0, 0)
            return hdr + cmds

        def make_ipa(path, macho_bytes):
            plist_bytes = plistlib.dumps({
                "CFBundleIdentifier": "org.onixos.smoke",
                "CFBundleExecutable": "SmokeApp",
                "CFBundleShortVersionString": "1.0",
            })
            with zipfile.ZipFile(path, "w") as zf:
                zf.writestr("Payload/SmokeApp.app/Info.plist", plist_bytes)
                zf.writestr("Payload/SmokeApp.app/SmokeApp", macho_bytes)

        # Synthetic unencrypted arm64 iOS binary
        arm64_clear = make_macho64(0x0100000C, 0, 2, 0)
        make_ipa(tmp / "clear.ipa", arm64_clear)

        # Synthetic FairPlay-encrypted arm64 iOS binary (cryptid = 1)
        arm64_enc = make_macho64(0x0100000C, 0, 2, 1)
        make_ipa(tmp / "encrypted.ipa", arm64_enc)

        # Synthetic FAT universal (arm64 + x86_64) iOS + iOS Simulator binary
        x86_clear = make_macho64(0x01000007, 3, 7, 0)
        off1 = 64
        off2 = off1 + len(arm64_clear)
        fat_hdr = struct.pack(">II", 0xCAFEBABE, 2)
        fat_arch1 = struct.pack(">iiIII", 0x0100000C, 0, off1, len(arm64_clear), 12)
        fat_arch2 = struct.pack(">iiIII", 0x01000007, 3, off2, len(x86_clear), 12)
        pad = b"\x00" * (off1 - (len(fat_hdr) + len(fat_arch1) + len(fat_arch2)))
        make_ipa(tmp / "universal.ipa", fat_hdr + fat_arch1 + fat_arch2 + pad + arm64_clear + x86_clear)
        PY

        "${appleVault}/bin/onix-apple-vault" inspect-ipa "$tmp/clear.ipa" --json >"$tmp/ipa-clear.json"
        jq -e '
          .ok == true
          and .bundle_id == "org.onixos.smoke"
          and .executable == "SmokeApp"
          and .encrypted == false
          and .platform == "ios"
          and (.platforms | index("ios") != null)
          and (.archs | index("arm64") != null)
        ' "$tmp/ipa-clear.json" >/dev/null

        "${appleVault}/bin/onix-apple-vault" inspect-ipa "$tmp/encrypted.ipa" --json >"$tmp/ipa-enc.json"
        jq -e '.ok == true and .encrypted == true and (.warnings | length >= 1)' "$tmp/ipa-enc.json" >/dev/null

        "${appleVault}/bin/onix-apple-vault" inspect-ipa "$tmp/universal.ipa" --json >"$tmp/ipa-univ.json"
        jq -e '
          .ok == true
          and .encrypted == false
          and (.archs | index("arm64") != null)
          and (.archs | index("x86_64") != null)
          and (.platforms | index("ios") != null)
          and (.platforms | index("ios_simulator") != null)
        ' "$tmp/ipa-univ.json" >/dev/null

        echo "hakios-apfs-and-vault-smoke passed" > "$out"
      '';
}
