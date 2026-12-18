# Linux-hosted XNU (`AFK-surf/xnulinux`) Nix package builders and support bundle.
#
# Preserves upstream's strict license separation:
# - `fki.ko` (`fki-ko/`): GPL-2.0-only out-of-tree Linux kernel module
# - `xnu.ko` (`xnu-ko/`): APSL-2.0 out-of-tree Linux kernel module (calls only fki_*)
# - `xnudrmd` (`gpu/xnu-drm/`): GPL-2.0-only Linux GPU bridge daemon (Venus / virglrenderer)
# - `xnulinux-tools` (`scripts/kclink`, `scripts/apple-kc`, `tools/hosted`): GPL-2.0-only
#
# Zero Apple binaries are fetched, packaged, or redistributed by any builder here.
#
# r[impl apple-interop.xnulinux-lowering]
{ lib }:

let
  pinnedXnulinuxRev = "c50bbb93d49bfa9dd0edb971c478373b32547631";
  pinnedXnulinuxHash = "sha256-UUoSPAJglO7wgfPZPa/XlPQBpJfEI3ty9gH8H/XkShQ=";

  fetchPinnedXnulinuxSrc =
    pkgs:
    pkgs.fetchFromGitHub {
      owner = "AFK-surf";
      repo = "xnulinux";
      rev = pinnedXnulinuxRev;
      hash = pinnedXnulinuxHash;
    };

  mkXnudrmd =
    { pkgs
    , src ? fetchPinnedXnulinuxSrc pkgs
    , withVirgl ? true
    , metal2vulkan ? null
    , version ? "0-unstable-${builtins.substring 0 7 pinnedXnulinuxRev}"
    ,
    }:
    pkgs.stdenv.mkDerivation {
      pname = "xnulinux-drmd";
      inherit version src;

      sourceRoot = "${src.name}/gpu/xnu-drm";

      nativeBuildInputs = [
        pkgs.pkg-config
      ];

      buildInputs = lib.optionals withVirgl [
        pkgs.virglrenderer
        pkgs.libdrm
      ];

      makeFlags = [
        "VIRGL=${if withVirgl then "1" else "0"}"
      ];

      buildPhase = ''
        runHook preBuild
        make VIRGL=${if withVirgl then "1" else "0"} xnudrmd
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin"
        install -m 0755 xnudrmd "$out/bin/xnudrmd"
        runHook postInstall
      '';

      passthru = {
        upstreamRev = pinnedXnulinuxRev;
        inherit withVirgl;
        # Metadata/compatibility export only; zero GPL-3/LGPL-3 binary linkage into GPL-2.0-only xnudrmd.
        inherit metal2vulkan;
      };

      meta = {
        description = "Linux DRM/Venus GPU bridge daemon for xnulinux (virtio-gpu and virglrenderer)";
        homepage = "https://github.com/AFK-surf/xnulinux";
        license = lib.licenses.gpl2Only;
        platforms = lib.platforms.linux;
        mainProgram = "xnudrmd";
      };
    };

  mkXnulinuxTools =
    { pkgs
    , src ? fetchPinnedXnulinuxSrc pkgs
    , version ? "0-unstable-${builtins.substring 0 7 pinnedXnulinuxRev}"
    ,
    }:
    let
      runtimeBinPath = lib.makeBinPath [
        pkgs.python3
        pkgs.lzfse
        pkgs.coreutils
        pkgs.curl
      ];
    in
    pkgs.stdenvNoCC.mkDerivation {
      pname = "xnulinux-tools";
      inherit version src;

      nativeBuildInputs = [
        pkgs.makeWrapper
        pkgs.python3
      ];

      dontBuild = true;

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin" "$out/share/xnulinux/scripts" "$out/share/xnulinux/tools"
        cp -r scripts/kclink "$out/share/xnulinux/scripts/"
        cp -r scripts/apple-kc "$out/share/xnulinux/scripts/"
        cp -r scripts/free-kc "$out/share/xnulinux/scripts/"
        for s in kc-amfi-platform.py xnulinux-boot.sh xnu-console.sh vm-net-up.sh mk-puredarwin-disk.sh puredarwin-root.sh serial-pty.py; do
          if [ -f "scripts/$s" ]; then
            cp "scripts/$s" "$out/share/xnulinux/scripts/$s"
          fi
        done
        if [ -d tools/hosted ]; then
          cp -r tools/hosted "$out/share/xnulinux/tools/"
        fi

        # Verify Python sources compile cleanly at build time.
        python3 -m py_compile \
          "$out/share/xnulinux/scripts/kclink/kclink.py" \
          "$out/share/xnulinux/scripts/kclink/kextld.py" \
          "$out/share/xnulinux/scripts/kclink/macho.py" \
          "$out/share/xnulinux/scripts/kclink/kccompare.py" \
          "$out/share/xnulinux/scripts/apple-kc/im4p.py" \
          "$out/share/xnulinux/scripts/free-kc/kernel-slots.py" \
          "$out/share/xnulinux/scripts/free-kc/genspec.py" \
          "$out/share/xnulinux/scripts/free-kc/kcc.py" \
          "$out/share/xnulinux/scripts/free-kc/mk-template.py" \
          "$out/share/xnulinux/scripts/serial-pty.py"

        makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/xnulinux-kclink" \
          --add-flags "$out/share/xnulinux/scripts/kclink/kclink.py" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/xnulinux-im4p" \
          --add-flags "$out/share/xnulinux/scripts/apple-kc/im4p.py" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.bash}/bin/bash" "$out/bin/xnulinux-link-kc" \
          --add-flags "$out/share/xnulinux/scripts/apple-kc/link.sh" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/xnulinux-free-kc-slots" \
          --add-flags "$out/share/xnulinux/scripts/free-kc/kernel-slots.py" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/xnulinux-free-kc-genspec" \
          --add-flags "$out/share/xnulinux/scripts/free-kc/genspec.py" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/xnulinux-free-kc-kcc" \
          --add-flags "$out/share/xnulinux/scripts/free-kc/kcc.py" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/xnulinux-free-kc-template" \
          --add-flags "$out/share/xnulinux/scripts/free-kc/mk-template.py" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.bash}/bin/bash" "$out/bin/xnulinux-mk-puredarwin-disk" \
          --add-flags "$out/share/xnulinux/scripts/mk-puredarwin-disk.sh" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.bash}/bin/bash" "$out/bin/xnulinux-puredarwin-root" \
          --add-flags "$out/share/xnulinux/scripts/puredarwin-root.sh" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.bash}/bin/bash" "$out/bin/xnulinux-boot" \
          --add-flags "$out/share/xnulinux/scripts/xnulinux-boot.sh" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.bash}/bin/bash" "$out/bin/xnulinux-console" \
          --add-flags "$out/share/xnulinux/scripts/xnu-console.sh" \
          --prefix PATH : "${runtimeBinPath}"

        makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/xnulinux-serial-pty" \
          --add-flags "$out/share/xnulinux/scripts/serial-pty.py" \
          --prefix PATH : "${runtimeBinPath}"
        runHook postInstall
      '';

      passthru = {
        upstreamRev = pinnedXnulinuxRev;
      };

      meta = {
        description = "Open-source kernel collection linker and host tooling for xnulinux (zero Apple binaries)";
        homepage = "https://github.com/AFK-surf/xnulinux";
        license = lib.licenses.gpl2Only;
        platforms = lib.platforms.linux;
      };
    };

  mkXnulinuxFkiModule =
    { pkgs
    , kernel
    , src ? fetchPinnedXnulinuxSrc pkgs
    , version ? "0-unstable-${builtins.substring 0 7 pinnedXnulinuxRev}"
    ,
    }:
    pkgs.stdenv.mkDerivation {
      pname = "xnulinux-fki-ko";
      version = "${version}-${kernel.version}";
      inherit src;

      sourceRoot = "${src.name}/fki-ko";

      nativeBuildInputs = kernel.moduleBuildDependencies;

      buildPhase = ''
        runHook preBuild
        make -C "${kernel.dev}/lib/modules/${kernel.modDirVersion}/build" \
          ARCH=${pkgs.stdenv.hostPlatform.linuxArch} \
          M="$PWD" modules
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/lib/modules/${kernel.modDirVersion}/extra" "$out/include"
        install -m 0644 fki.ko "$out/lib/modules/${kernel.modDirVersion}/extra/fki.ko"
        install -m 0644 fki.h "$out/include/fki.h"
        if [ -f Module.symvers ]; then
          install -m 0644 Module.symvers "$out/Module.symvers"
        fi
        runHook postInstall
      '';

      meta = {
        description = "Foreign Kernel Interface (fki.ko) GPL-2.0-only kernel module for xnulinux";
        homepage = "https://github.com/AFK-surf/xnulinux";
        license = lib.licenses.gpl2Only;
        platforms = [ "aarch64-linux" ];
      };
    };

  mkXnulinuxXnuModule =
    { pkgs
    , kernel
    , fkiModule
    , src ? fetchPinnedXnulinuxSrc pkgs
    , version ? "0-unstable-${builtins.substring 0 7 pinnedXnulinuxRev}"
    ,
    }:
    pkgs.stdenv.mkDerivation {
      pname = "xnulinux-xnu-ko";
      version = "${version}-${kernel.version}";
      inherit src;

      nativeBuildInputs = kernel.moduleBuildDependencies;

      buildPhase = ''
        runHook preBuild
        make -C "${kernel.dev}/lib/modules/${kernel.modDirVersion}/build" \
          ARCH=${pkgs.stdenv.hostPlatform.linuxArch} \
          M="$PWD/xnu-ko" \
          KBUILD_EXTRA_SYMBOLS="${fkiModule}/Module.symvers" \
          EXTRA_CFLAGS="-I${fkiModule}/include -I$PWD/xnu-patches/include" \
          modules
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/lib/modules/${kernel.modDirVersion}/extra"
        install -m 0644 xnu-ko/xnu.ko "$out/lib/modules/${kernel.modDirVersion}/extra/xnu.ko"
        runHook postInstall
      '';

      meta = {
        description = "APSL-2.0 XNU loader kernel module (xnu.ko) for xnulinux; interfaces with Linux solely via fki_*";
        homepage = "https://github.com/AFK-surf/xnulinux";
        license = lib.licenses.apsl20 or lib.licenses.apple-psl20;
        platforms = [ "aarch64-linux" ];
      };
    };

  mkXnulinuxUserspaceTests =
    { pkgs
    , src ? fetchPinnedXnulinuxSrc pkgs
    ,
    }:
    pkgs.runCommand "onix-xnulinux-userspace-asan-tests"
      {
        nativeBuildInputs = [
          pkgs.gcc
          pkgs.bash
          pkgs.gnused
          pkgs.coreutils
        ];
        hardeningDisable = [ "fortify" ];
      }
      ''
        set -euo pipefail
        work="$(mktemp -d)"
        cp -r "${src}" "$work/xnulinux"
        chmod -R u+w "$work/xnulinux"

        export ASAN_OPTIONS="detect_leaks=0"
        echo "=== Running xnulinux xnu-ko Mach-O & ADT loader tests (ASan + UBSan) ==="
        W="$work/xnu-build" CC=gcc bash "$work/xnulinux/xnu-ko/test/run.sh"

        echo "=== Running xnulinux fki-ko byte channel tests (ASan + UBSan) ==="
        W="$work/chan-build" CC=gcc bash "$work/xnulinux/fki-ko/test/chan/run.sh"

        mkdir -p "$out"
        echo "xnu-ko loader + fki-ko chan ASan/UBSan tests passed" > "$out/result.txt"
      '';

  mkXnulinuxSupportBundle =
    { pkgs
    , kernel ? null
    , src ? fetchPinnedXnulinuxSrc pkgs
    , withVirgl ? true
    , metal2vulkan ? null
    ,
    }:
    let
      fki = if kernel != null then mkXnulinuxFkiModule { inherit pkgs kernel src; } else null;
      xnu = if kernel != null && fki != null then mkXnulinuxXnuModule { inherit pkgs kernel src; fkiModule = fki; } else null;
    in
    {
      schema = "onix-xnulinux-support-bundle-v1";
      upstreamRev = pinnedXnulinuxRev;
      drmd = mkXnudrmd { inherit pkgs src withVirgl metal2vulkan; };
      tools = mkXnulinuxTools { inherit pkgs src; };
      fkiModule = fki;
      xnuModule = xnu;
      inherit metal2vulkan;
    };

  # Pure-Python upstream verification of PureDarwin free-kc slot allocation,
  # Mach-O/kext/kernel-collection linker (kclink), and host dev tools.
  # Runs identically on Linux and macOS with zero proprietary Apple binaries.
  mkXnulinuxKernelCollectionTests =
    { pkgs
    , src ? fetchPinnedXnulinuxSrc pkgs
    ,
    }:
    pkgs.runCommand "onix-xnulinux-kclink-tests"
      {
        nativeBuildInputs = [ pkgs.python3 ];
      }
      ''
        set -euo pipefail
        work="$(mktemp -d)"
        cp -r "${src}/scripts" "$work/"
        cp -r "${src}/tests" "$work/"
        cp -r "${src}/tools" "$work/"
        chmod -R u+w "$work"
        cd "$work"

        echo "=== free-kc kernel slots ==="
        python3 tests/free-kc/test_kernel_slots.py -v

        echo "=== kclink Mach-O & collection suites ==="
        for t in tests/kclink/test_*.py; do
          echo "--- $t ---"
          python3 "$t"
        done

        echo "=== tools suites ==="
        for t in tests/tools/test_*.py; do
          echo "--- $t ---"
          python3 "$t"
        done

        rm -rf "$work"
        echo "xnulinux free-kc + kclink + tools Python tests passed" > "$out"
      '';

  # Out-of-tree aarch64-linux Kbuild test modules (ifacetest.ko, hctest.ko) and
  # userspace test peers (hcserve, hcxlate, chanpeer) for live KVM VM proofs.
  mkXnulinuxKernelTestModules =
    { pkgs
    , kernel
    , fkiModule
    , src ? fetchPinnedXnulinuxSrc pkgs
    , version ? "0-unstable-${builtins.substring 0 7 pinnedXnulinuxRev}"
    ,
    }:
    pkgs.stdenv.mkDerivation {
      pname = "xnulinux-kmod-tests";
      inherit version src;

      nativeBuildInputs = kernel.moduleBuildDependencies;
      hardeningDisable = [ "pic" "format" ];

      buildPhase = ''
        runHook preBuild
        mkdir -p build/iface/fki-ko build/hostcall/fki-ko
        cp fki-ko/fki.h build/iface/fki-ko/
        cp fki-ko/test/iface/main.c fki-ko/test/iface/asm.S fki-ko/test/iface/Makefile build/iface/
        cp fki-ko/fki.h build/hostcall/fki-ko/
        cp fki-ko/test/hostcall/hctest.c fki-ko/test/hostcall/Makefile build/hostcall/

        make -C "${kernel.dev}/lib/modules/${kernel.modDirVersion}/build" \
          ARCH=${pkgs.stdenv.hostPlatform.linuxArch} \
          M="$(pwd)/build/iface" \
          KBUILD_EXTRA_SYMBOLS="${fkiModule}/Module.symvers" \
          modules

        make -C "${kernel.dev}/lib/modules/${kernel.modDirVersion}/build" \
          ARCH=${pkgs.stdenv.hostPlatform.linuxArch} \
          M="$(pwd)/build/hostcall" \
          KBUILD_EXTRA_SYMBOLS="${fkiModule}/Module.symvers" \
          modules

        $CC -O2 -Wall -o build/hcserve fki-ko/test/hostcall/hcserve.c -lpthread
        $CC -O2 -Wall -o build/hcxlate fki-ko/test/hostcall/hcxlate.c -lpthread
        $CC -O2 -Wall -o build/chanpeer fki-ko/test/iface/chanpeer.c -lpthread
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/lib/modules" "$out/bin"
        install -m 0644 build/iface/ifacetest.ko "$out/lib/modules/ifacetest.ko"
        install -m 0644 build/hostcall/hctest.ko "$out/lib/modules/hctest.ko"
        install -m 0755 build/hcserve "$out/bin/fki-hcserve"
        install -m 0755 build/hcxlate "$out/bin/fki-hcxlate"
        install -m 0755 build/chanpeer "$out/bin/fki-chanpeer"
        runHook postInstall
      '';

      meta = {
        description = "Out-of-tree FKI live kernel test modules (ifacetest.ko, hctest.ko) for aarch64-linux VM proofs";
        homepage = "https://github.com/AFK-surf/xnulinux";
        license = lib.licenses.gpl2Only;
        platforms = [ "aarch64-linux" ];
      };
    };

in
{
  inherit
    pinnedXnulinuxRev
    pinnedXnulinuxHash
    fetchPinnedXnulinuxSrc
    mkXnudrmd
    mkXnulinuxTools
    mkXnulinuxFkiModule
    mkXnulinuxXnuModule
    mkXnulinuxUserspaceTests
    mkXnulinuxKernelCollectionTests
    mkXnulinuxKernelTestModules
    mkXnulinuxSupportBundle
    ;
}
