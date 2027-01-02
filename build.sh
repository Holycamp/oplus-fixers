#!/usr/bin/env bash
# Unified builder for all 7 CK8nB/CK8n ColorOS 17 HALs + Option B decimal hook (zero Python).
# Usage: ./build.sh [all|charger-v12|dpf-hal|face-hal|perf-hal|touch-hal|urcc-hal|antidizzy-subhal]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SERVICES="$ROOT/ck8nb-vendor-services"
DIST="$ROOT/dist"
REPORTS="$ROOT/build-reports"
TARGET="${1:-all}"

NDK="${ANDROID_NDK_LATEST_HOME:-${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME or ANDROID_NDK_LATEST_HOME}}"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
READELF="$TC/llvm-readelf"
STRIP="$TC/llvm-strip"

export CC_aarch64_linux_android="$TC/aarch64-linux-android34-clang"
export AR_aarch64_linux_android="$TC/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TC/aarch64-linux-android34-clang"

build_rust_hal() {
    local dir="$1" crate_bin="$2" out_name="$3"
    echo "==> Building $dir -> vendor/bin/hw/$out_name"
    local lock_flag=()
    if [[ -f "$SERVICES/$dir/Cargo.lock" ]]; then
        lock_flag=(--locked)
    else
        echo "WARNING: $dir/Cargo.lock is missing — generating lockfile & running unlocked build (NOT reproducible until committed)" >&2
        cargo generate-lockfile --manifest-path "$SERVICES/$dir/Cargo.toml"
        cp "$SERVICES/$dir/Cargo.lock" "$REPORTS/${dir}.Cargo.lock"
    fi
    cargo build --release "${lock_flag[@]}" --manifest-path "$SERVICES/$dir/Cargo.toml" --target aarch64-linux-android
    mkdir -p "$DIST/vendor/bin/hw"
    cp "$SERVICES/$dir/target/aarch64-linux-android/release/$crate_bin" "$DIST/vendor/bin/hw/$out_name"
    chmod 0755 "$DIST/vendor/bin/hw/$out_name"
    if [[ -d "$SERVICES/$dir/vendor" ]]; then
        cp -r "$SERVICES/$dir/vendor/." "$DIST/vendor/"
    fi
}

build_decimal_hook() {
    local dh="$SERVICES/charger-v12/decimal-hook"
    echo "==> Building Option B decimal-hook -> system/system/lib64/"
    local d8_bin
    d8_bin="$(find "${ANDROID_SDK_ROOT:-/usr/local/lib/android/sdk}/build-tools" -name d8 2>/dev/null | sort -V | tail -n 1 || true)"
    [[ -n "$d8_bin" ]] || { echo "ERROR: Android SDK d8 not found" >&2; exit 1; }

    (
        cd "$dh"
        mkdir -p build_dex generated third_party
        javac --release 11 -d build_dex bridge/Bridge.java
        "$d8_bin" --min-api 29 --output build_dex build_dex/oplus/decimal/bridge/Bridge.class

        local dex_len
        dex_len="$(wc -c < build_dex/classes.dex | tr -d ' ')"
        {
            printf '#pragma once\n#include <cstddef>\nnamespace oplus_decimal {\nstatic const unsigned char kBridgeDex[] = {\n'
            od -An -tx1 -v build_dex/classes.dex | awk '{for(i=1;i<=NF;i++) printf "  0x%s,", $i; printf "\n"}'
            printf '};\nstatic constexpr std::size_t kBridgeDexLen = %s;\n} // namespace oplus_decimal\n' "$dex_len"
        } > generated/bridge_dex.h

        local DOBBY_SHA256="251f48ae21686d7f69276c50644ca345f450e45110057437f7d76bb14cddf3a1"
        local LSPLANT_SHA256="5ffc352d937968397db86cabf074039c305014863a130015eaa70b056b080406"
        [[ -f third_party/dobby-1.2.aar ]] || curl -fsSL -o third_party/dobby-1.2.aar \
            "https://repo1.maven.org/maven2/io/github/vvb2060/ndk/dobby/1.2/dobby-1.2.aar"
        echo "$DOBBY_SHA256  third_party/dobby-1.2.aar" | sha256sum -c -
        rm -rf third_party/dobby && mkdir -p third_party/dobby
        unzip -qo third_party/dobby-1.2.aar -d third_party/dobby

        [[ -f third_party/lsplant-standalone-6.4.aar ]] || curl -fsSL -o third_party/lsplant-standalone-6.4.aar \
            "https://repo1.maven.org/maven2/org/lsposed/lsplant/lsplant-standalone/6.4/lsplant-standalone-6.4.aar"
        echo "$LSPLANT_SHA256  third_party/lsplant-standalone-6.4.aar" | sha256sum -c -
        rm -rf third_party/lsplant && mkdir -p third_party/lsplant
        unzip -qo third_party/lsplant-standalone-6.4.aar -d third_party/lsplant

        local dobby_lib dobby_inc lsplant_lib lsplant_inc
        dobby_lib="$(find "$dh/third_party/dobby" -path '*arm64-v8a*' -name 'libdobby*.a' | head -n 1)"
        dobby_inc="$(dirname "$(find "$dh/third_party/dobby" -name 'dobby.h' | head -n 1)")"
        lsplant_lib="$(find "$dh/third_party/lsplant" -path '*arm64-v8a*' -name 'liblsplant*.so' | head -n 1)"
        lsplant_inc="$(dirname "$(find "$dh/third_party/lsplant" -name 'lsplant.hpp' | head -n 1)")"
        test -f "$dobby_lib" && test -d "$dobby_inc" && test -f "$lsplant_lib" && test -d "$lsplant_inc"

        rm -rf build-arm64
        cmake -B build-arm64 -G Ninja \
            -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
            -DANDROID_ABI=arm64-v8a \
            -DANDROID_PLATFORM=android-34 \
            -DANDROID_STL=c++_static \
            -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_CXX_FLAGS="-I${dh}/generated" \
            -DDOBBY_LIB="$dobby_lib" \
            -DDOBBY_INCLUDE_DIR="$dobby_inc" \
            -DLSPLANT_LIB="$lsplant_lib" \
            -DLSPLANT_INCLUDE_DIR="$lsplant_inc"

        cmake --build build-arm64 --target oplus_decimal_hook -j"$(nproc)"
        mkdir -p "$REPORTS/debug-symbols"
        cp build-arm64/liboplus_decimal_hook.so "$REPORTS/debug-symbols/liboplus_decimal_hook.so.debug"
        "$STRIP" --strip-unneeded build-arm64/liboplus_decimal_hook.so

        mkdir -p "$DIST/system/system/lib64" "$DIST/selinux"
        cp build-arm64/liboplus_decimal_hook.so "$DIST/system/system/lib64/liboplus_decimal_hook.so"
        cp "$lsplant_lib" "$DIST/system/system/lib64/liblsplant.so"
        chmod 0644 "$DIST/system/system/lib64/liboplus_decimal_hook.so" "$DIST/system/system/lib64/liblsplant.so"
        cp "$SERVICES/charger-v12/selinux/system_file_contexts" "$DIST/selinux/system_file_contexts"
        cp "$SERVICES/charger-v12/selinux/system_fs_config" "$DIST/selinux/system_fs_config"
    )
}

build_antidizzy() {
    echo "==> Building antidizzy-subhal -> vendor/lib64/hw/sensors.mt6893.so"
    mkdir -p "$DIST/vendor/lib64/hw"
    "$TC/aarch64-linux-android31-clang" -O3 -g -Wall -Wextra -Werror -shared -fPIC \
        -Wl,-soname,sensors.mt6893.so \
        -DHAL_MODULE_INFO_SYM=HMI \
        "$SERVICES/antidizzy-subhal/sensors_wrapper.c" \
        -o "$DIST/vendor/lib64/hw/sensors.mt6893.so" \
        -llog -lm -ldl
    mkdir -p "$REPORTS/debug-symbols"
    cp "$DIST/vendor/lib64/hw/sensors.mt6893.so" "$REPORTS/debug-symbols/sensors.mt6893.so.debug"
    "$STRIP" --strip-unneeded "$DIST/vendor/lib64/hw/sensors.mt6893.so"
    chmod 0644 "$DIST/vendor/lib64/hw/sensors.mt6893.so"
}

stage_face_models() {
    local cache_dir="$ROOT/.onnx-cache"
    local YUNET_SHA256="8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4"
    local SFACE_SHA256="0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79"
    local LIVENESS_SHA256="2e0b0bdcdaf2ed0e8ceae7a8588a8b029c0f1bf2b15876eee942b68ce51bbb29"
    mkdir -p "$cache_dir" "$DIST/vendor/etc/face_models"
    [[ -f "$cache_dir/yunet.onnx" ]] || curl -fsSL "https://huggingface.co/opencv/face_detection_yunet/resolve/main/face_detection_yunet_2023mar.onnx" -o "$cache_dir/yunet.onnx"
    [[ -f "$cache_dir/sface.onnx" ]] || curl -fsSL "https://huggingface.co/opencv/face_recognition_sface/resolve/main/face_recognition_sface_2021dec.onnx" -o "$cache_dir/sface.onnx"
    [[ -f "$cache_dir/liveness.onnx" ]] || curl -fsSL "https://github.com/serengil/deepface_models/releases/download/v1.0/2.7_80x80_MiniFASNetV2.onnx" -o "$cache_dir/liveness.onnx"
    echo "$YUNET_SHA256  $cache_dir/yunet.onnx" | sha256sum -c -
    echo "$SFACE_SHA256  $cache_dir/sface.onnx" | sha256sum -c -
    echo "$LIVENESS_SHA256  $cache_dir/liveness.onnx" | sha256sum -c -
    cp "$cache_dir"/*.onnx "$DIST/vendor/etc/face_models/"
    chmod 0644 "$DIST/vendor/etc/face_models/"*.onnx
}

verify_dist() {
    echo "==> Verifying staged package in $DIST"
    # 1. Record exact toolchain & target metadata
    {
        echo "DATE_UTC=$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
        echo "GIT_SHA=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
        echo "TARGET=$TARGET"
        echo "RUSTC=$(rustc --version 2>/dev/null || echo N/A)"
        echo "CARGO=$(cargo --version 2>/dev/null || echo N/A)"
        echo "NDK=$NDK"
        echo "CLANG=$("$TC/aarch64-linux-android34-clang" --version | head -n 1)"
    } > "$REPORTS/TOOLCHAIN_INFO.txt"

    # 2. Zero duplicate RC/XML or stray script files
    test ! -e "$DIST/vendor/etc/init/vendor.charger-v12.rc"
    test ! -e "$DIST/vendor/etc/vintf/manifest/charger_v12.xml"
    ! find "$DIST" -type f \( -name '*.py' -o -name '*.pyc' -o -name '*.bat' \) | grep -q .

    # 3. Verify ELF64 AArch64, permissions, and DT_NEEDED for every binary & shared lib
    : > "$REPORTS/ELF_VALIDATION.txt"
    while IFS= read -r bin; do
        file "$bin" | grep -q "ARM aarch64" || { echo "BAD ARCH: $bin" >&2; exit 1; }
        local rel="${bin#$DIST/}"
        local mode
        mode="$(stat -c '%a' "$bin")"
        if [[ "$rel" == vendor/bin/hw/* && "$mode" != "755" ]]; then
            echo "BAD MODE ($mode, expected 755): $rel" >&2; exit 1
        fi
        if [[ "$rel" == *.so && "$mode" != "644" ]]; then
            echo "BAD MODE ($mode, expected 644): $rel" >&2; exit 1
        fi
        {
            echo "=== $rel (mode=$mode) ==="
            file "$bin"
            "$READELF" -h "$bin" | grep -E 'Class:|Data:|Machine:|Type:' || true
            "$READELF" -d "$bin" | grep -E 'NEEDED|SONAME|INIT_ARRAY' || true
        } | tee -a "$REPORTS/ELF_VALIDATION.txt"
    done < <(find "$DIST" -type f \( -path '*/bin/hw/*' -o -name '*.so' \) | sort)

    # 4. Ensure zero libc++_shared.so dependency & valid SAR SELinux contexts on Option B libs
    if [[ -f "$DIST/system/system/lib64/liboplus_decimal_hook.so" ]]; then
        ! "$READELF" -d "$DIST/system/system/lib64/liboplus_decimal_hook.so" | grep -q "libc++_shared.so"
        ! "$READELF" -d "$DIST/system/system/lib64/liblsplant.so" | grep -q "libc++_shared.so"
        grep -q "/system/system/lib64/liboplus_decimal_hook" "$DIST/selinux/system_file_contexts"
        grep -q "/system/system/lib64/liblsplant" "$DIST/selinux/system_file_contexts"
        grep -q "system_lib_file:s0" "$DIST/selinux/system_file_contexts"
        grep -q "0 0 0644" "$DIST/selinux/system_fs_config"
    fi

    # 5. Hard-require xmllint + structural XML VINTF validation (zero duplicates, RC cross-check)
    command -v xmllint >/dev/null 2>&1 || { echo "ERROR: xmllint is required for VINTF XML validation" >&2; exit 1; }
    while IFS= read -r x; do
        xmllint --noout "$x"
    done < <(find "$DIST/vendor/etc/vintf" -name '*.xml' 2>/dev/null | sort)
    python3 - "$DIST" "$REPORTS/VINTF_PROVIDERS.txt" <<'PYEOF'
import os, re, sys, xml.etree.ElementTree as ET
dist_dir, out_txt = sys.argv[1], sys.argv[2]
vintf_dir = os.path.join(dist_dir, "vendor", "etc", "vintf")
seen = {}
lines = []
if os.path.isdir(vintf_dir):
    for root, _, files in os.walk(vintf_dir):
        for fn in sorted(files):
            if not fn.endswith(".xml"): continue
            path = os.path.join(root, fn)
            tree = ET.parse(path)
            m = tree.getroot()
            if m.tag != "manifest" or m.attrib.get("type") != "device":
                sys.exit(f"ERROR: Invalid VINTF root in {fn}")
            for hal in m.findall("hal"):
                if hal.attrib.get("format") != "aidl":
                    sys.exit(f"ERROR: Expected AIDL hal format in {fn}")
                pkg = (hal.findtext("name") or "").strip()
                ver = (hal.findtext("version") or "").strip()
                fqs = [f.text.strip() for f in hal.findall("fqname") if f.text and f.text.strip()]
                if not pkg or not ver.isdigit() or not fqs:
                    sys.exit(f"ERROR: Incomplete AIDL HAL entry in {fn}")
                for fq in fqs:
                    if "/" not in fq:
                        sys.exit(f"ERROR: Invalid fqname {fq} in {fn}")
                    key = f"{pkg}.{fq}"
                    if key in seen:
                        sys.exit(f"ERROR: Duplicate VINTF provider {key} in {fn} and {seen[key]}")
                    seen[key] = fn
                    lines.append(f"{key} (v{ver}) <- {fn}\n")
init_dir = os.path.join(dist_dir, "vendor", "etc", "init")
if os.path.isdir(init_dir):
    for fn in sorted(os.listdir(init_dir)):
        if not fn.endswith(".rc"): continue
        for line in open(os.path.join(init_dir, fn)):
            m = re.match(r"^\s*interface\s+aidl\s+(\S+)", line)
            if m and m.group(1) not in seen:
                sys.exit(f"ERROR: RC {fn} declares {m.group(1)} missing from staged VINTF")
with open(out_txt, "w") as out:
    out.writelines(sorted(lines))
PYEOF

    # 6. Emit ARTIFACT_MANIFEST.txt & SHA256SUMS.txt into $REPORTS (keeps $DIST 100% clean for 1-paste into MIO-KITCHEN)
    (
        cd "$DIST"
        find . -type f | sed 's|^\./||' | sort > "$REPORTS/ARTIFACT_MANIFEST.txt"
        while IFS= read -r f; do
            sha256sum "$f"
        done < "$REPORTS/ARTIFACT_MANIFEST.txt" > "$REPORTS/SHA256SUMS.txt"
    )
    cat "$REPORTS/SHA256SUMS.txt"
}

rm -rf "$DIST" "$REPORTS"
mkdir -p "$DIST" "$REPORTS"

case "$TARGET" in
    all)
        build_rust_hal charger-v12 vendor-oplus-charger-v12 vendor.oplus.hardware.charger-V12-service
        build_decimal_hook
        build_rust_hal dpf-hal dpf-hal-service vendor.oplus.hardware.displaypanelfeature-service
        build_rust_hal face-hal ck8nb-face-hal android.hardware.biometrics.face-service.default
        stage_face_models
        build_rust_hal perf-hal vendor-oplus-performance-service vendor.oplus.hardware.performance-service
        build_rust_hal touch-hal touch-hal-service vendor.oplus.hardware.touch-service
        build_rust_hal urcc-hal vendor-oplus-urcc-service vendor.oplus.hardware.urcc-service
        build_antidizzy
        ;;
    charger-v12)
        build_rust_hal charger-v12 vendor-oplus-charger-v12 vendor.oplus.hardware.charger-V12-service
        build_decimal_hook
        ;;
    dpf-hal)          build_rust_hal dpf-hal dpf-hal-service vendor.oplus.hardware.displaypanelfeature-service ;;
    face-hal)         build_rust_hal face-hal ck8nb-face-hal android.hardware.biometrics.face-service.default; stage_face_models ;;
    perf-hal)         build_rust_hal perf-hal vendor-oplus-performance-service vendor.oplus.hardware.performance-service ;;
    touch-hal)        build_rust_hal touch-hal touch-hal-service vendor.oplus.hardware.touch-service ;;
    urcc-hal)         build_rust_hal urcc-hal vendor-oplus-urcc-service vendor.oplus.hardware.urcc-service ;;
    antidizzy-subhal) build_antidizzy ;;
    *) echo "Unknown target: $TARGET" >&2; exit 1 ;;
esac

verify_dist
