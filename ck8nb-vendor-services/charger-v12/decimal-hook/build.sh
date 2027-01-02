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

# 1. Compile in-memory Java bridge DEX
mkdir -p build_dex generated third_party
javac --release 11 -d build_dex bridge/Bridge.java
"$D8_BIN" --min-api 29 --output build_dex build_dex/oplus/decimal/bridge/Bridge.class

python3 - << 'PY'
data = open("build_dex/classes.dex", "rb").read()
with open("generated/bridge_dex.h", "w") as f:
    f.write("#pragma once
#include <cstddef>
namespace oplus_decimal {
")
    f.write("static const unsigned char kBridgeDex[] = {
")
    for i in range(0, len(data), 16):
        f.write("  " + ", ".join(f"0x{b:02x}" for b in data[i:i+16]) + ",
")
    f.write(f"}};
static constexpr std::size_t kBridgeDexLen = {len(data)};
")
    f.write("} // namespace oplus_decimal
")
print(f"Generated bridge_dex.h ({len(data)} bytes)")
PY

# 2. Fetch prebuilt Android arm64-v8a static prefabs from Maven Central (zero Mach-O ASM / C++20 module issues)
DOBBY_AAR="third_party/dobby-1.2.aar"
if [[ ! -f "$DOBBY_AAR" ]]; then
    curl -fsSL -o "$DOBBY_AAR"         "https://repo1.maven.org/maven2/io/github/vvb2060/ndk/dobby/1.2/dobby-1.2.aar"
fi
rm -rf third_party/dobby && mkdir -p third_party/dobby
unzip -qo "$DOBBY_AAR" -d third_party/dobby

LSPLANT_AAR="third_party/lsplant-standalone.aar"
if [[ ! -f "$LSPLANT_AAR" ]]; then
    curl -fsSL -o "$LSPLANT_AAR"         "https://repo1.maven.org/maven2/io/github/canny1913/lsplant/lsplant-standalone/6.4-aliucord.5/lsplant-standalone-6.4-aliucord.5.aar"     || curl -fsSL -o "$LSPLANT_AAR"         "https://repo1.maven.org/maven2/org/lsposed/lsplant/lsplant-standalone/6.4/lsplant-standalone-6.4.aar"
fi
rm -rf third_party/lsplant && mkdir -p third_party/lsplant
unzip -qo "$LSPLANT_AAR" -d third_party/lsplant

DOBBY_LIB="$(find "$SCRIPT_DIR/third_party/dobby" -path '*arm64-v8a*' -name 'libdobby*.a' | head -n 1)"
DOBBY_INC="$(dirname "$(find "$SCRIPT_DIR/third_party/dobby" -name 'dobby.h' | head -n 1)")"
LSPLANT_LIB="$(find "$SCRIPT_DIR/third_party/lsplant" -path '*arm64-v8a*' -name 'liblsplant*.a' | head -n 1)"
if [[ -z "$LSPLANT_LIB" ]]; then
    LSPLANT_LIB="$(find "$SCRIPT_DIR/third_party/lsplant" -path '*arm64-v8a*' -name 'liblsplant*.so' | head -n 1)"
fi
LSPLANT_INC="$(dirname "$(find "$SCRIPT_DIR/third_party/lsplant" -name 'lsplant.hpp' | head -n 1)")"

echo "DOBBY_LIB=$DOBBY_LIB"
echo "DOBBY_INC=$DOBBY_INC"
echo "LSPLANT_LIB=$LSPLANT_LIB"
echo "LSPLANT_INC=$LSPLANT_INC"
test -f "$DOBBY_LIB" && test -d "$DOBBY_INC"
test -f "$LSPLANT_LIB" && test -d "$LSPLANT_INC"

# 3. Build liboplus_decimal_hook.so (arm64-v8a, static C++ runtime, 16KB page aligned)
rm -rf build-arm64
cmake -B build-arm64 -G Ninja     -DCMAKE_TOOLCHAIN_FILE="$NDK_ROOT/build/cmake/android.toolchain.cmake"     -DANDROID_ABI=arm64-v8a     -DANDROID_PLATFORM=android-34     -DANDROID_STL=c++_static     -DCMAKE_BUILD_TYPE=Release     -DCMAKE_CXX_FLAGS="-I${SCRIPT_DIR}/generated"     -DDOBBY_LIB="$DOBBY_LIB"     -DDOBBY_INCLUDE_DIR="$DOBBY_INC"     -DLSPLANT_LIB="$LSPLANT_LIB"     -DLSPLANT_INCLUDE_DIR="$LSPLANT_INC"

cmake --build build-arm64 --target oplus_decimal_hook -j"$(nproc)"
"$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip" --strip-unneeded build-arm64/liboplus_decimal_hook.so
"$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf" -h -d build-arm64/liboplus_decimal_hook.so
sha256sum build-arm64/liboplus_decimal_hook.so > build-arm64/liboplus_decimal_hook.so.sha256
echo "Built: $SCRIPT_DIR/build-arm64/liboplus_decimal_hook.so"
