#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

NDK_ROOT="${ANDROID_NDK_LATEST_HOME:-${ANDROID_NDK_HOME:-}}"
if [[ -z "$NDK_ROOT" || ! -d "$NDK_ROOT" ]]; then
    echo "ERROR: Set ANDROID_NDK_HOME or ANDROID_NDK_LATEST_HOME before running build.sh" >&2
    exit 1
fi

D8_BIN="$(find "${ANDROID_SDK_ROOT:-/usr/local/lib/android/sdk}/build-tools" -name d8 2>/dev/null | sort -V | tail -n 1 || true)"
if [[ -z "$D8_BIN" ]]; then
    echo "ERROR: Android SDK d8 not found under ANDROID_SDK_ROOT" >&2
    exit 1
fi

mkdir -p build_dex generated
javac -source 11 -target 11 -d build_dex bridge/Bridge.java
"$D8_BIN" --min-api 29 --output build_dex build_dex/oplus/decimal/bridge/Bridge.class

python3 - << 'PY'
data = open("build_dex/classes.dex", "rb").read()
with open("generated/bridge_dex.h", "w") as f:
    f.write("#pragma once\n#include <cstddef>\nnamespace oplus_decimal {\n")
    f.write("static const unsigned char kBridgeDex[] = {\n")
    for i in range(0, len(data), 16):
        f.write("  " + ", ".join(f"0x{b:02x}" for b in data[i:i+16]) + ",\n")
    f.write(f"}};\nstatic constexpr std::size_t kBridgeDexLen = {len(data)};\n")
    f.write("} // namespace oplus_decimal\n")
print(f"Generated bridge_dex.h ({len(data)} bytes)")
PY

cmake -B build-arm64 -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE="$NDK_ROOT/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI=arm64-v8a \
    -DANDROID_PLATFORM=android-34 \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_FLAGS="-I${SCRIPT_DIR}/generated"

cmake --build build-arm64 --target oplus_decimal_hook -j"$(nproc)"
"$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip" --strip-unneeded build-arm64/liboplus_decimal_hook.so
"$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf" -h -d build-arm64/liboplus_decimal_hook.so
sha256sum build-arm64/liboplus_decimal_hook.so > build-arm64/liboplus_decimal_hook.so.sha256
echo "Built: $SCRIPT_DIR/build-arm64/liboplus_decimal_hook.so"
