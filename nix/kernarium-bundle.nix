# Kernarium 4 KiB EROFS OnixOS guest payload builder (`imxieyi/Kernarium`).
#
# Builds a reproducible, sandboxed 4 KiB-block EROFS Linux guest rootfs image
# (`rootfs.erofs`), Kernarium `manifest.json` (schema_version = 4), and
# `onix-kernarium-payload.json` (`onix-kernarium-payload-v1`) pinned to
# Kernarium's Darwin UML bridge ABI v29 (`0x3d09b8eeee7ea3c2`).
#
# No sudo, no Xcode, and no Apple proprietary binaries are required to produce
# the Linux payload bundle; signing and IPA packaging remain an explicit
# downstream macOS/Xcode or sideload handoff step.
#
# r[impl apple-interop.kernarium-lowering]
{ lib }:

let
  kernariumMod = import ./kernarium.nix { inherit lib; };

  pinnedKernariumRev = "66be6aed2249be376ee43760ae4b54e72cc95b9e";
  kernariumAbiVersion = 29;
  kernariumAbiFingerprint = "3d09b8eeee7ea3c2";

  defaultBusyboxForArch =
    { pkgs, guestArch }:
    if guestArch == "aarch64" then
      if pkgs.stdenv.hostPlatform.isAarch64 then
        pkgs.pkgsStatic.busybox
      else
        pkgs.pkgsCross.aarch64-multiplatform.pkgsStatic.busybox
    else if guestArch == "x86_64" then
      if pkgs.stdenv.hostPlatform.isx86_64 then
        pkgs.pkgsStatic.busybox
      else
        pkgs.pkgsCross.gnu64.pkgsStatic.busybox
    else
      null;

  mkKernariumBundle =
    { pkgs
    , machineName
    , machineDef
    , extraFiles ? { }
    , includeStaticInit ? true
    , guestBusybox ? null
    ,
    }:
    let
      effectiveMachineDef = machineDef // {
        kernarium = (machineDef.kernarium or { }) // {
          abi_fingerprint = (machineDef.kernarium or { }).abi_fingerprint or kernariumAbiFingerprint;
        };
      };
      payload = kernariumMod.buildKernariumPayload {
        inherit machineName;
        machineDef = effectiveMachineDef;
      };
      resolvedBusybox =
        if !includeStaticInit then
          null
        else if guestBusybox != null then
          guestBusybox
        else
          defaultBusyboxForArch {
            inherit pkgs;
            guestArch = payload.manifest.guest_arch;
          };
      payloadJson = pkgs.writeText "${machineName}-onix-kernarium-payload.json" (
        builtins.toJSON (
          payload.manifest
          // {
            kernarium_abi_version = kernariumAbiVersion;
            kernarium_upstream_rev = pinnedKernariumRev;
            bootable_static_init = resolvedBusybox != null;
          }
        )
      );
      busyboxInstallCommands =
        if resolvedBusybox == null then
          ""
        else
          ''
            install -D -m 0755 "${resolvedBusybox}/bin/busybox" "$staging/bin/busybox"
            for applet in sh ash ls cat head tail grep mount umount uname ps ip ifconfig route arp udhcpc ping wget nc nslookup httpd echo env mkdir rmdir cp mv rm ln chmod sleep poweroff reboot dmesg; do
              ln -sfn busybox "$staging/bin/$applet"
            done
            cat > "$staging/etc/udhcpc.script" <<'DHCPEOF'
            #!/bin/sh
            case "$1" in
              deconfig)
                ip addr flush dev "$interface" 2>/dev/null || true
                ip link set dev "$interface" up
                ;;
              bound|renew)
                ip link set dev "$interface" up
                ip addr flush dev "$interface" 2>/dev/null || true
                ip addr add "$ip/$mask" dev "$interface"
                if [ -n "''${router:-}" ]; then
                  ip route replace default via "$router" dev "$interface"
                fi
                if [ -n "''${dns:-}" ]; then
                  : > /tmp/resolv.conf
                  for ns in $dns; do
                    echo "nameserver $ns" >> /tmp/resolv.conf
                  done
                fi
                ;;
            esac
            DHCPEOF
            chmod 0755 "$staging/etc/udhcpc.script"
            cat > "$staging/sbin/init" <<'INITEOF'
            #!/bin/sh
            set -eu
            mount -t proc proc /proc 2>/dev/null || true
            mount -t sysfs sysfs /sys 2>/dev/null || true
            mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
            cat /etc/onixos-release
            exec /bin/sh
            INITEOF
            chmod 0755 "$staging/sbin/init"
          '';
      extraFileCommands = lib.concatStringsSep "\n" (
        lib.mapAttrsToList
          (
            relPath: content:
            let
              safeRel = lib.removePrefix "/" relPath;
              srcFile = pkgs.writeText "kernarium-extra-file" content;
            in
            ''
              install -D -m 0644 "${srcFile}" "$staging/${safeRel}"
            ''
          )
          extraFiles
      );
    in
    pkgs.runCommand "onix-kernarium-bundle-${machineName}"
      {
        nativeBuildInputs = [
          pkgs.erofs-utils
          pkgs.coreutils
          pkgs.jq
        ];
        passthru = {
          inherit payload kernariumAbiVersion kernariumAbiFingerprint pinnedKernariumRev resolvedBusybox;
        };
      }
      ''
        set -euo pipefail
        staging="$(mktemp -d)"
        mkdir -p "$staging/etc" "$staging/var/lib/dbus" "$staging/bin" "$staging/usr/bin" "$staging/sbin" "$staging/proc" "$staging/sys" "$staging/dev" "$staging/run" "$staging/tmp"

        # Match Kernarium tools/rootfs/producer.sh machine-id convention:
        # empty /etc/machine-id and /var/lib/dbus/machine-id symlinked to it.
        : > "$staging/etc/machine-id"
        ln -sfn /etc/machine-id "$staging/var/lib/dbus/machine-id"
        # Allow udhcpc on read-only EROFS to publish DNS servers to musl/glibc resolvers.
        ln -sfn /tmp/resolv.conf "$staging/etc/resolv.conf"

        cat > "$staging/etc/onixos-release" <<'EOF'
        NAME="OnixOS Kernarium Guest"
        MACHINE="${machineName}"
        GUEST_KIND="${payload.manifest.guest_kind}"
        GUEST_ARCH="${payload.manifest.guest_arch}"
        GUEST_PAGE_SIZE_KIB="${toString payload.manifest.guest_page_size_kib}"
        KERNARIUM_ABI_VERSION="${toString kernariumAbiVersion}"
        KERNARIUM_ABI_FINGERPRINT="${payload.manifest.abi_fingerprint}"
        EOF

        install -m 0644 "${payloadJson}" "$staging/etc/onix-kernarium-payload.json"

        ${busyboxInstallCommands}
        ${extraFileCommands}

        mkdir -p "$out"
        # Build deterministic 4 KiB-block EROFS image (no root/sudo needed).
        mkfs.erofs -b 4096 -T 0 --force-uid=0 --force-gid=0 "$out/rootfs.erofs" "$staging"

        sha="$(sha256sum "$out/rootfs.erofs" | awk '{print $1}')"
        size="$(stat -c '%s' "$out/rootfs.erofs")"

        # Emit Kernarium tools/rootfs/manifest.json (schema_version = 4).
        jq -n \
          --arg image "rootfs.erofs" \
          --arg sha256 "$sha" \
          --argjson size "$size" \
          '{
            schema_version: 4,
            image: $image,
            sha256: $sha256,
            size: $size
          }' > "$out/manifest.json"

        install -m 0644 "${payloadJson}" "$out/onix-kernarium-payload.json"
        rm -rf "$staging"
      '';


  mkKernariumHandoffVerifier =
    { pkgs }:
    pkgs.writeShellScriptBin "onix-kernarium-handoff" ''
      set -euo pipefail
      BUNDLE=""
      ANDARIUM=""
      STAGE=""
      while [ "$#" -gt 0 ]; do
        case "$1" in
          --bundle) BUNDLE="$2"; shift 2 ;;
          --andarium-release) ANDARIUM="$2"; shift 2 ;;
          --stage-dir) STAGE="$2"; shift 2 ;;
          *) echo "Usage: onix-kernarium-handoff (--bundle <dir> | --andarium-release <dir>) [--stage-dir <dir>]" >&2; exit 2 ;;
        esac
      done
      if [ -n "$BUNDLE" ] && [ -n "$ANDARIUM" ]; then
        echo "error: specify either --bundle or --andarium-release, not both" >&2
        exit 2
      fi
      if [ -z "$BUNDLE" ] && [ -z "$ANDARIUM" ]; then
        echo "error: --bundle <dir> or --andarium-release <dir> is required" >&2
        exit 2
      fi
      "${pkgs.python3}/bin/python3" - "$BUNDLE" "$ANDARIUM" "$STAGE" <<"PYEOF"
import hashlib, json, os, shutil, sys

bundle, andarium, stage = sys.argv[1], sys.argv[2], sys.argv[3]

def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

if bundle:
    for f in ("rootfs.erofs", "manifest.json", "onix-kernarium-payload.json"):
        p = os.path.join(bundle, f)
        assert os.path.isfile(p) and not os.path.islink(p), f"missing or unsafe {p}"
    erofs_path = os.path.join(bundle, "rootfs.erofs")
    manifest = json.load(open(os.path.join(bundle, "manifest.json")))
    payload = json.load(open(os.path.join(bundle, "onix-kernarium-payload.json")))

    actual_sha = sha256_file(erofs_path)
    actual_size = os.path.getsize(erofs_path)

    assert manifest.get("schema_version") == 4, f"expected manifest schema_version 4, got {manifest.get('schema_version')}"
    assert manifest.get("image") == "rootfs.erofs", f"unexpected image {manifest.get('image')}"
    assert manifest.get("sha256") == actual_sha, f"sha256 mismatch: {manifest.get('sha256')} != {actual_sha}"
    assert manifest.get("size") == actual_size, f"size mismatch: {manifest.get('size')} != {actual_size}"

    assert payload.get("schema") == "onix-kernarium-payload-v1", "unexpected payload schema"
    assert payload.get("guest_page_size_kib") == 4, "guest_page_size_kib must be 4"
    assert payload.get("kernarium_abi_version") == 29, "kernarium_abi_version must be 29"
    assert payload.get("abi_fingerprint") == "3d09b8eeee7ea3c2", "abi_fingerprint mismatch"
    assert payload.get("distribution", {}).get("method") != "app_store", "app_store distribution is forbidden"
    assert payload.get("non_claims"), "non_claims must be non-empty"

    if stage:
        os.makedirs(stage, exist_ok=True)
        for name in ("rootfs.erofs", "manifest.json", "onix-kernarium-payload.json"):
            shutil.copy2(os.path.join(bundle, name), os.path.join(stage, name))

    summary = {
        "mode": "kernarium_linux_uml",
        "status": "verified",
        "machine": payload.get("machine"),
        "guest_kind": payload.get("guest_kind"),
        "guest_arch": payload.get("guest_arch"),
        "kernarium_abi_version": payload.get("kernarium_abi_version"),
        "abi_fingerprint": payload.get("abi_fingerprint"),
        "rootfs_sha256": actual_sha,
        "rootfs_size_bytes": actual_size,
        "entitlements": payload.get("budget_plan", {}).get("entitlements", []),
        "distribution_method": payload.get("distribution", {}).get("method"),
        "staged_dir": stage if stage else None,
    }
    print(json.dumps(summary, indent=2, sort_keys=True))
else:
    required = (
        "release-manifest.json",
        "boot/kernel-command-line.txt",
        "guest/partition-layout.json",
        "guest/system.img",
    )
    for rel in required:
        p = os.path.join(andarium, rel)
        assert os.path.isfile(p) and not os.path.islink(p), f"missing or unsafe Andarium release file: {rel}"

    manifest = json.load(open(os.path.join(andarium, "release-manifest.json")))
    layout = json.load(open(os.path.join(andarium, "guest/partition-layout.json")))
    cmdline = open(os.path.join(andarium, "boot/kernel-command-line.txt")).read().strip()
    assert cmdline.split(), "boot/kernel-command-line.txt must not be empty"

    acceptance = manifest.get("acceptance")
    assert acceptance in ("accepted", "unsigned-proof"), f"unexpected acceptance {acceptance!r}"
    assert str(manifest.get("product_family", "")).startswith("lineage-"), "product_family must start with lineage-"
    kernel = manifest.get("kernel", {})
    assert isinstance(kernel, dict) and kernel.get("page_size") == 4096, "Andarium kernel.page_size must be 4096"

    assert layout.get("schema_version") == 2, f"partition-layout schema_version must be 2, got {layout.get('schema_version')}"
    assert layout.get("sector_size") == 512, "partition-layout sector_size must be 512"
    sys_disk = layout.get("system_disk", {})
    data_disk = layout.get("data_disk", {})
    assert isinstance(sys_disk, dict) and isinstance(data_disk, dict), "missing system_disk or data_disk"
    align = sys_disk.get("alignment_bytes", 0)
    assert isinstance(align, int) and align >= 4096 and align % 4096 == 0, "system_disk.alignment_bytes must be a multiple of 4096"

    sys_parts = {p.get("name"): p for p in sys_disk.get("partitions", []) if isinstance(p, dict)}
    for req_part in ("init_boot", "recovery", "system"):
        assert req_part in sys_parts, f"system_disk missing required partition {req_part}"

    data_parts = [p.get("name") for p in data_disk.get("partitions", []) if isinstance(p, dict)]
    assert data_parts == ["misc", "metadata", "userdata"], f"data_disk partitions must be [misc, metadata, userdata], got {data_parts}"

    img_path = os.path.join(andarium, "guest/system.img")
    actual_size = os.path.getsize(img_path)
    actual_sha = sha256_file(img_path)
    assert actual_size == sys_disk.get("size_bytes"), f"system.img size mismatch: {actual_size} != {sys_disk.get('size_bytes')}"
    assert actual_sha == sys_disk.get("sha256"), f"system.img sha256 mismatch: {actual_sha} != {sys_disk.get('sha256')}"

    if stage:
        for rel in required:
            dst = os.path.join(stage, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copy2(os.path.join(andarium, rel), dst)

    summary = {
        "mode": "andarium_android",
        "status": "verified",
        "release_id": manifest.get("release_id"),
        "acceptance": acceptance,
        "product_family": manifest.get("product_family"),
        "kernel_page_size": kernel.get("page_size"),
        "layout_schema_version": layout.get("schema_version"),
        "system_disk_sha256": actual_sha,
        "system_disk_size_bytes": actual_size,
        "system_partitions": sorted(sys_parts.keys()),
        "data_partitions": data_parts,
        "staged_dir": stage if stage else None,
    }
    print(json.dumps(summary, indent=2, sort_keys=True))
PYEOF
    '';

  # Native Apple Silicon macOS runner (`imxieyi/Kernarium` `libuml_emulator.a` +
  # `libuml_network_provider.a` SLiRP user-mode networking + open-source Linux
  # 6.18.60 ARM64 4 KiB UML kernel) for live cross-OS booting of OnixOS 4 KiB
  # EROFS bundles directly on Apple Silicon XNU.
  #
  # Builds cleanly inside a pure Nix macOS sandbox (`apple-sdk`, `cmake`,
  # `ninja`, `python3`, `pkg-config`, `libslirp`, `glib`) with zero Xcode,
  # zero CommandLineTools, and zero proprietary Apple binaries. Note that
  # `libuml_emulator.a` and `libuml_network_provider.a` are upstream
  # `GPL-2.0-or-later`; the tiny C driver `onix_kernarium_live.c` links against
  # their public `uml/emulator.h` and `uml_slirp_net.h` C ABIs.
  mkKernariumMacosRunner =
    { pkgs
    , rev ? pinnedKernariumRev
    , srcHash ? "sha256-uBPd804qh+JdmPFGhCJpNBq/xsczCSRfIvSYvorrN1U="
    , kernelUrl ? "https://github.com/imxieyi/Kernarium/releases/download/andarium-1.2/android-6.18-arm64-4k-order3-fix-d1.tar.gz"
    , kernelHash ? "sha256-TBk9Q0k4IsbSY+jVaDuxeDs652Gp0GYNNcVRF/Z92KQ="
    ,
    }:
    assert lib.assertMsg (pkgs.stdenv.hostPlatform.isDarwin && pkgs.stdenv.hostPlatform.isAarch64)
      "onix: mkKernariumMacosRunner requires an aarch64-darwin host";
    let
      kernariumSrc = pkgs.fetchFromGitHub {
        owner = "imxieyi";
        repo = "Kernarium";
        inherit rev;
        hash = srcHash;
      };
      kernelTarball = pkgs.fetchurl {
        url = kernelUrl;
        hash = kernelHash;
      };
      kernariumSlirp = pkgs.libslirp.overrideAttrs (old: {
        pname = "libslirp-kernarium";
        patches = (old.patches or [ ]) ++ [
          "${kernariumSrc}/dependencies/patches/libslirp/slirp-reset-the-guest-connections-that-a-host-check-picks.patch"
        ];
      });
      launcherSrc = pkgs.writeText "onix_kernarium_live.c" ''
        /* SPDX-License-Identifier: Apache-2.0 */
        #include <uml/emulator.h>
        #include <uml_slirp_net.h>
        #include <fcntl.h>
        #include <stdio.h>
        #include <stdlib.h>
        #include <string.h>
        #include <sys/mman.h>
        #include <sys/stat.h>
        #include <unistd.h>

        static void usage(const char *prog) {
            fprintf(stderr,
                    "usage: %s [--no-net] [--forward <spec>]... <vmlinux> <rootfs.erofs> [kernel args...]\n"
                    "  --no-net          disable SLiRP user-mode networking\n"
                    "  --forward <spec>  forward host port to guest (e.g. tcp:127.0.0.1:18080-10.0.2.15:8080 or 18080-8080)\n",
                    prog);
        }

        int main(int argc, char **argv) {
            int enable_net = 1;
            const char *forwards[64];
            size_t forward_count = 0;
            int argi = 1;

            while (argi < argc) {
                if (strcmp(argv[argi], "--no-net") == 0) {
                    enable_net = 0;
                    argi++;
                } else if (strcmp(argv[argi], "--forward") == 0) {
                    if (argi + 1 >= argc) {
                        usage(argv[0]);
                        return 2;
                    }
                    if (forward_count >= 64) {
                        fprintf(stderr, "too many --forward specifications (max 64)\n");
                        return 2;
                    }
                    forwards[forward_count++] = argv[argi + 1];
                    argi += 2;
                } else if (strcmp(argv[argi], "--") == 0) {
                    argi++;
                    break;
                } else if (argv[argi][0] == '-') {
                    usage(argv[0]);
                    return 2;
                } else {
                    break;
                }
            }

            if (argc - argi < 2) {
                usage(argv[0]);
                return 2;
            }
            const char *vmlinux_path = argv[argi++];
            const char *rootfs_path = argv[argi++];

            int fd = open(vmlinux_path, O_RDONLY);
            if (fd < 0) { perror("open vmlinux"); return 1; }
            struct stat st;
            if (fstat(fd, &st) != 0) { perror("fstat vmlinux"); close(fd); return 1; }
            void *img = mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
            if (img == MAP_FAILED) { perror("mmap vmlinux"); close(fd); return 1; }

            void *net_ctx = NULL;
            struct uml_emulator_network_callbacks net_ops;
            memset(&net_ops, 0, sizeof(net_ops));
            if (enable_net) {
                net_ctx = uml_slirp_net_create();
                if (!net_ctx) {
                    fprintf(stderr, "uml_slirp_net_create failed\n");
                    munmap(img, (size_t)st.st_size);
                    close(fd);
                    return 1;
                }
                for (size_t i = 0; i < forward_count; i++) {
                    int frc = uml_slirp_net_add_forward(net_ctx, forwards[i]);
                    if (frc != 0) {
                        fprintf(stderr, "uml_slirp_net_add_forward(%s) failed: %d\n", forwards[i], frc);
                        uml_slirp_net_destroy(net_ctx);
                        munmap(img, (size_t)st.st_size);
                        close(fd);
                        return 1;
                    }
                }
                net_ops.struct_size = sizeof(net_ops);
                net_ops.context = net_ctx;
                net_ops.open = uml_slirp_net_open;
                net_ops.irq_fd = uml_slirp_net_irq_fd;
                net_ops.read = uml_slirp_net_read;
                net_ops.write = uml_slirp_net_write;
            }

            struct uml_emulator *emu = NULL;
            struct uml_emulator_config cfg = {
                .abi_version = UML_EMULATOR_ABI_VERSION,
                .struct_size = sizeof(cfg),
                .rootfs_path = rootfs_path,
                .kernel_image = img,
                .kernel_image_size = (size_t)st.st_size,
                .network = enable_net ? &net_ops : NULL,
            };
            int rc = uml_emulator_create(&cfg, &emu);
            if (rc != UML_EMULATOR_OK) {
                fprintf(stderr, "uml_emulator_create failed: %d\n", rc);
                if (net_ctx) uml_slirp_net_destroy(net_ctx);
                munmap(img, (size_t)st.st_size);
                close(fd);
                return 1;
            }

            struct uml_emulator_capabilities caps = { .struct_size = sizeof(caps) };
            uml_emulator_get_capabilities(emu, &caps);
            fprintf(stderr, "Kernarium capabilities: platform=%s abi=%u can_run=%d sandbox_safe=%d net=%s forwards=%zu\n",
                    caps.platform ? caps.platform : "?", caps.abi_version, caps.can_run, caps.sandbox_safe,
                    enable_net ? "slirp" : "off", forward_count);

            int kargc = 1 + (argc - argi);
            const char **kargv = calloc((size_t)(kargc + 1), sizeof(char *));
            if (!kargv) {
                uml_emulator_destroy(emu);
                if (net_ctx) uml_slirp_net_destroy(net_ctx);
                munmap(img, (size_t)st.st_size);
                close(fd);
                return 1;
            }
            kargv[0] = "linux";
            for (int i = argi; i < argc; i++) {
                kargv[1 + (i - argi)] = argv[i];
            }

            int run_rc = uml_emulator_run(emu, kargc, kargv, NULL);
            struct uml_emulator_run_end end = { .struct_size = sizeof(end) };
            uml_emulator_get_run_end(emu, &end);
            fprintf(stderr, "Kernarium run finished: rc=%d end_kind=%d boot_completed=%u init_observed=%u\n",
                    run_rc, (int)end.kind, end.boot_completed, end.init_observed);

            if (net_ctx) {
                uml_slirp_net_counters counters;
                memset(&counters, 0, sizeof(counters));
                if (uml_slirp_net_read_counters(net_ctx, &counters) == 0) {
                    fprintf(stderr,
                            "Kernarium net counters: dhcp_discovers=%llu dhcp_requests=%llu dhcp_acks=%llu dns_answered=%llu dns_denied=%llu dns_failed=%llu tcp_attempts=%llu tcp_established=%llu tcp_unreachable=%llu tcp_reset=%llu\n",
                            (unsigned long long)counters.dhcp_discovers,
                            (unsigned long long)counters.dhcp_requests,
                            (unsigned long long)counters.dhcp_acks,
                            (unsigned long long)counters.dns_answered,
                            (unsigned long long)counters.dns_policy_denied,
                            (unsigned long long)counters.dns_failed,
                            (unsigned long long)counters.tcp_attempts,
                            (unsigned long long)counters.tcp_established,
                            (unsigned long long)counters.tcp_unreachable,
                            (unsigned long long)counters.tcp_reset);
                }
                uml_slirp_net_stop(net_ctx);
                uml_slirp_net_destroy(net_ctx);
            }

            free(kargv);
            uml_emulator_destroy(emu);
            munmap(img, (size_t)st.st_size);
            close(fd);
            return run_rc < 0 ? 1 : 0;
        }
      '';
    in
    pkgs.stdenv.mkDerivation {
      pname = "onix-kernarium-macos-runner";
      version = "0.1.0-abi${toString kernariumAbiVersion}-${builtins.substring 0 7 rev}";
      src = kernariumSrc;

      nativeBuildInputs = [
        pkgs.cmake
        pkgs.ninja
        pkgs.pkg-config
        pkgs.python3
      ];

      buildInputs = [
        kernariumSlirp
        pkgs.glib
      ];

      dontUseCmakeConfigure = true;

      postPatch = ''
        patchShebangs kernel/common/abi
        # Wire nixpkgs libslirp/glib directly instead of upstream's Homebrew/vendored prefix script.
        cat > dependencies/CMakeLists.txt <<'DEPSCMAKE'
        find_package(Threads REQUIRED)
        find_package(PkgConfig REQUIRED)
        pkg_check_modules(SLIRP REQUIRED IMPORTED_TARGET slirp)
        add_library(uml_third_party_slirp INTERFACE)
        target_link_libraries(uml_third_party_slirp INTERFACE PkgConfig::SLIRP resolv)
        add_library(UML::ThirdPartySlirp ALIAS uml_third_party_slirp)
        DEPSCMAKE
      '';

      buildPhase = ''
        runHook preBuild
        cmake -S . -B build -G Ninja \
          -DCMAKE_BUILD_TYPE=Release \
          -DCMAKE_CXX_FLAGS="-Wno-error=missing-designated-field-initializers" \
          -DCMAKE_C_FLAGS="-Wno-error=missing-designated-field-initializers" \
          -DUML_BUILD_CLI=OFF \
          -DUML_BUILD_ANDROID17_CLI=OFF \
          -DUML_BUILD_KERNEL_RUNNER=ON \
          -DUML_BUILD_GPU=OFF \
          -DUML_BUILD_AUDIO=OFF \
          -DUML_BUILD_NETWORK_PROVIDER=ON \
          -DUML_BUILD_UNIT_TESTS=OFF \
          -DUML_BUILD_TOOLING_TESTS=OFF
        cmake --build build --target uml_emulator uml_network_provider -j''${NIX_BUILD_CORES:-4}
        SLIRP_LIBS="$(pkg-config --libs slirp)"
        "$CC" -O2 \
          -Idarwin/api/include \
          -Idarwin/device/network/slirp/include \
          ${launcherSrc} \
          -Wl,-force_load,build/darwin/emulator/libuml_emulator.a \
          build/darwin/device/network/libuml_network_provider.a \
          build/darwin/device/network/libuml_network_dns_rules.a \
          build/darwin/platform/libuml_host_network_path.a \
          $SLIRP_LIBS \
          -lresolv -lc++ -framework Foundation -framework Network -lcompression \
          -o onix-kernarium-live
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin" "$out/share/kernarium"
        install -m 0755 onix-kernarium-live "$out/bin/onix-kernarium-live"
        tar -xzf ${kernelTarball} --strip-components=1 -C "$out/share/kernarium"
        test -f "$out/share/kernarium/kernel/vmlinux"
        cat > "$out/bin/onix-kernarium-run" <<'WRAPEOF'
        #!/bin/sh
        set -eu
        opts=""
        while [ "$#" -gt 0 ]; do
          case "$1" in
            --no-net)
              opts="$opts --no-net"
              shift
              ;;
            --forward)
              if [ "$#" -lt 2 ]; then
                echo "usage: onix-kernarium-run [--no-net] [--forward <spec>]... <rootfs.erofs> [extra kernel args...]" >&2
                exit 2
              fi
              opts="$opts --forward $2"
              shift 2
              ;;
            --)
              shift
              break
              ;;
            -*)
              echo "usage: onix-kernarium-run [--no-net] [--forward <spec>]... <rootfs.erofs> [extra kernel args...]" >&2
              exit 2
              ;;
            *)
              break
              ;;
          esac
        done
        if [ "$#" -lt 1 ]; then
          echo "usage: onix-kernarium-run [--no-net] [--forward <spec>]... <rootfs.erofs> [extra kernel args...]" >&2
          exit 2
        fi
        rootfs="$1"
        shift
        self_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
        # shellcheck disable=SC2086
        exec "$self_dir/bin/onix-kernarium-live" $opts \
          "$self_dir/share/kernarium/kernel/vmlinux" \
          "$rootfs" \
          mem=256M root=/dev/ubda rootfstype=erofs ro con=null ssl=null ssl0=fd:0,fd:1 console=ttyS0 \
          "$@"
        WRAPEOF
        chmod 0755 "$out/bin/onix-kernarium-run"
        runHook postInstall
      '';

      passthru = {
        inherit kernariumAbiVersion kernariumAbiFingerprint;
        kernariumRev = rev;
        slirpNetworking = true;
      };

      meta = {
        description = "Kernarium Apple Silicon macOS runner with SLiRP user-mode networking for live booting OnixOS 4 KiB EROFS Linux guests";
        homepage = "https://github.com/imxieyi/Kernarium";
        license = lib.licenses.gpl2Plus;
        platforms = [ "aarch64-darwin" ];
      };
    };

  # Packages a reproducible, zero-vm_remap Mach-O dylib carrier (`libvmlinux.dylib`)
  # + patched Kernarium runtime (`libuml_emulator.dylib`) + launcher (`onix-kernarium-ios-dylib`)
  # for running OnixOS 4 KiB EROFS Linux 6.18.60 guests under Apple iOS TXM / SPTM
  # (or locally on Apple Silicon macOS via the companion macOS-tagged copies).
  #
  # Builds cleanly inside a pure Nix macOS sandbox (`cmake`, `ninja`, `python3`,
  # `darwin.sigtool`, `ldid`) with zero Xcode, zero CommandLineTools, and zero
  # proprietary Apple binaries.
  mkKernariumIosDylibRunner =
    { pkgs
    , rev ? pinnedKernariumRev
    , srcHash ? "sha256-uBPd804qh+JdmPFGhCJpNBq/xsczCSRfIvSYvorrN1U="
    , kernelUrl ? "https://github.com/imxieyi/Kernarium/releases/download/andarium-1.2/android-6.18-arm64-4k-order3-fix-d1.tar.gz"
    , kernelHash ? "sha256-TBk9Q0k4IsbSY+jVaDuxeDs652Gp0GYNNcVRF/Z92KQ="
    , windowMib ? 2816
    ,
    }:
    assert lib.assertMsg (pkgs.stdenv.hostPlatform.isDarwin && pkgs.stdenv.hostPlatform.isAarch64)
      "onix: mkKernariumIosDylibRunner requires an aarch64-darwin host";
    let
      kernariumSrc = pkgs.fetchFromGitHub {
        owner = "imxieyi";
        repo = "Kernarium";
        inherit rev;
        hash = srcHash;
      };
      kernelTarball = pkgs.fetchurl {
        url = kernelUrl;
        hash = kernelHash;
      };
      packVmlinuxScript = ./kernarium-ios/pack-vmlinux-dylib.py;
      patchMachoIosScript = ./kernarium-ios/patch-macho-ios.py;
      applyPatchesScript = ./kernarium-ios/apply-kernarium-ios-patches.py;
      driverSrc = ./kernarium-ios/onix-kernarium-ios-dylib.c;
      entitlementsPlist = ./kernarium-ios/entitlements.plist;
      adhocSignIosScript = ./kernarium-ios/adhoc-sign-ios.py;
      dylibEntrySrc = pkgs.writeText "onix_uml_dylib_entry.c" ''
        /* Stub macOS-only symbol absent from iOS libSystem.B.dylib (static gadgets never JIT). */
        __attribute__((visibility("default")))
        void pthread_jit_write_protect_np(int enabled) { (void)enabled; }
      '';
    in
    pkgs.stdenv.mkDerivation {
      pname = "onix-kernarium-ios-dylib-runner";
      version = "0.1.0-abi${toString kernariumAbiVersion}-${builtins.substring 0 7 rev}";
      src = kernariumSrc;

      nativeBuildInputs = [
        pkgs.cmake
        pkgs.ninja
        pkgs.python3
        pkgs.darwin.sigtool
        pkgs.ldid
      ];

      dontUseCmakeConfigure = true;

      postPatch = ''
        patchShebangs kernel/common/abi
        python3 ${applyPatchesScript} .
      '';

      buildPhase = ''
        runHook preBuild
        cmake -S . -B build-ios -G Ninja \
          -DCMAKE_BUILD_TYPE=Release \
          -DPython3_EXECUTABLE="${pkgs.python3}/bin/python3" \
          -DCMAKE_CXX_FLAGS="-Wno-error=missing-designated-field-initializers -Wno-unused-parameter -Wno-unused-variable -Wno-unused-but-set-variable" \
          -DCMAKE_C_FLAGS="-Wno-error=missing-designated-field-initializers" \
          -DUML_APPLE_PLATFORM=ios-simulator \
          -DUML_BUILD_CLI=OFF \
          -DUML_BUILD_ANDROID17_CLI=OFF \
          -DUML_BUILD_KERNEL_RUNNER=ON \
          -DUML_BUILD_GPU=OFF \
          -DUML_BUILD_AUDIO=OFF \
          -DUML_BUILD_NETWORK_PROVIDER=OFF \
          -DUML_BUILD_UNIT_TESTS=OFF \
          -DUML_BUILD_TOOLING_TESTS=OFF
        cmake --build build-ios --target uml_emulator -j''${NIX_BUILD_CORES:-4}

        mkdir -p kernel-unpacked
        tar -xzf ${kernelTarball} --strip-components=1 -C kernel-unpacked
        test -f kernel-unpacked/kernel/vmlinux

        # Pack zero-vm_remap Mach-O dylib carriers (iOS 18.0 + macOS 15.0 host-test copy)
        python3 ${packVmlinuxScript} \
          kernel-unpacked/kernel/vmlinux \
          libvmlinux.dylib \
          --platform ios \
          --install-name /bin/libvmlinux.dylib \
          --window-mib ${toString windowMib} \
          --json-out kernel-layout.json

        python3 ${packVmlinuxScript} \
          kernel-unpacked/kernel/vmlinux \
          libvmlinux_mac.dylib \
          --platform macos \
          --install-name "@rpath/libvmlinux_mac.dylib" \
          --window-mib ${toString windowMib}

        # Link libuml_emulator.dylib (macOS host-test copy + iOS-tagged copy)
        "$CC" -O2 -dynamiclib \
          -install_name /bin/libuml_emulator.dylib \
          ${dylibEntrySrc} \
          -Wl,-force_load,build-ios/darwin/emulator/libuml_emulator.a \
          -lc++ -framework Foundation -lcompression \
          -o libuml_emulator_mac.dylib

        cp libuml_emulator_mac.dylib libuml_emulator.dylib
        python3 ${patchMachoIosScript} libuml_emulator.dylib libuml_emulator.dylib
        install_name_tool -change \
          /System/Library/Frameworks/Foundation.framework/Versions/C/Foundation \
          /System/Library/Frameworks/Foundation.framework/Foundation \
          libuml_emulator.dylib

        # Build onix-kernarium-ios-dylib driver (macOS host-test copy + iOS-tagged copy)
        "$CC" -O2 \
          -Idarwin/api/include \
          ${driverSrc} \
          -o onix-kernarium-ios-dylib-mac

        cp onix-kernarium-ios-dylib-mac onix-kernarium-ios-dylib
        python3 ${patchMachoIosScript} onix-kernarium-ios-dylib onix-kernarium-ios-dylib
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin" "$out/share/kernarium-ios/bin" "$out/share/kernarium-ios/mac"
        install -m 0755 ${packVmlinuxScript} "$out/bin/onix-pack-vmlinux-dylib"
        sed -i "1s|^#!.*|#!${pkgs.python3}/bin/python3|" "$out/bin/onix-pack-vmlinux-dylib"

        install -m 0755 onix-kernarium-ios-dylib-mac "$out/bin/onix-kernarium-ios-dylib-mac"
        install -m 0755 libvmlinux_mac.dylib "$out/share/kernarium-ios/mac/libvmlinux_mac.dylib"
        install -m 0755 libuml_emulator_mac.dylib "$out/share/kernarium-ios/mac/libuml_emulator_mac.dylib"

        install -m 0755 libvmlinux.dylib "$out/share/kernarium-ios/bin/libvmlinux.dylib"
        install -m 0755 libuml_emulator.dylib "$out/share/kernarium-ios/bin/libuml_emulator.dylib"
        install -m 0755 onix-kernarium-ios-dylib "$out/share/kernarium-ios/bin/onix-kernarium-ios-dylib"

        install -m 0644 ${entitlementsPlist} "$out/share/kernarium-ios/entitlements.plist"
        install -m 0644 kernel-layout.json "$out/share/kernarium-ios/kernel-layout.json"

        cat > "$out/bin/onix-kernarium-ios-dylib-run" <<'WRAPEOF'
        #!/bin/sh
        set -eu
        if [ "$#" -lt 1 ]; then
          echo "usage: onix-kernarium-ios-dylib-run <rootfs.erofs> [extra kernel args...]" >&2
          exit 2
        fi
        rootfs="$1"
        shift
        self_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
        export ONIX_LIBVMLINUX_PATH="$self_dir/share/kernarium-ios/mac/libvmlinux_mac.dylib"
        export ONIX_LIBUML_PATH="$self_dir/share/kernarium-ios/mac/libuml_emulator_mac.dylib"
        exec "$self_dir/bin/onix-kernarium-ios-dylib-mac" \
          "$rootfs" \
          ncpus=1 mem=256M ssl0=fd:0,fd:1 console=ttyS0 \
          "$@"
        WRAPEOF
        chmod 0755 "$out/bin/onix-kernarium-ios-dylib-run"
        runHook postInstall
      '';

      # Sign AFTER fixupPhase (which runs autoSignDarwinBinariesHook) so iOS entitlements
      # and recorded CDHashes match the final outputs byte-for-byte.
      postFixup = ''
        codesign -f -s - "$out/share/kernarium-ios/mac/libvmlinux_mac.dylib"
        codesign -f -s - "$out/share/kernarium-ios/mac/libuml_emulator_mac.dylib"
        codesign -f -s - "$out/bin/onix-kernarium-ios-dylib-mac"

        codesign -f -s - "$out/share/kernarium-ios/bin/libvmlinux.dylib"
        codesign -f -s - "$out/share/kernarium-ios/bin/libuml_emulator.dylib"
        codesign -f -s - --entitlements "$out/share/kernarium-ios/entitlements.plist" \
          "$out/share/kernarium-ios/bin/onix-kernarium-ios-dylib"
        python3 ${adhocSignIosScript} \
          --entitlements "$out/share/kernarium-ios/entitlements.plist" \
          --identifier "onix-kernarium-ios-dylib" \
          "$out/share/kernarium-ios/bin/onix-kernarium-ios-dylib"

        : > "$out/share/kernarium-ios/cdhashes.txt"
        for f in libvmlinux.dylib libuml_emulator.dylib onix-kernarium-ios-dylib; do
          h="$(ldid -h "$out/share/kernarium-ios/bin/$f" | awk -F= '/^CDHash=/{print $2}')"
          test -n "$h"
          printf '%s %s\n' "$f" "$h" >> "$out/share/kernarium-ios/cdhashes.txt"
        done
      '';

      passthru = {
        inherit kernariumAbiVersion kernariumAbiFingerprint;
        kernariumRev = rev;
        zeroVmRemap = true;
      };

      meta = {
        description = "Zero-vm_remap Mach-O dylib carrier (libvmlinux.dylib) and patched Kernarium runtime for Apple iOS TXM/SPTM execution of OnixOS 4 KiB EROFS Linux guests";
        homepage = "https://github.com/imxieyi/Kernarium";
        license = lib.licenses.gpl2Plus;
        platforms = [ "aarch64-darwin" ];
      };
    };
in
{
  inherit
    pinnedKernariumRev
    kernariumAbiVersion
    kernariumAbiFingerprint
    mkKernariumBundle
    mkKernariumHandoffVerifier
    mkKernariumMacosRunner
    mkKernariumIosDylibRunner
    ;
}

