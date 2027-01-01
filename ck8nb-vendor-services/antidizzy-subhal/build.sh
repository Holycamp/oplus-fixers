#!/bin/bash
# Cross-compile CK8nB Motion Assist + Adaptive Tone sensors.mt6893.so wrapper (aarch64 API 31).
# Runs on free GitHub Actions ubuntu-latest with zero AOSP sync.
set -euo pipefail
cd "$(dirname "$0")"

NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:?set ANDROID_NDK_HOME}}"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
CC="$TC/aarch64-linux-android31-clang"

mkdir -p out
"$CC" -O2 -Wall -Wextra -Werror -shared -fPIC \
    -Wl,-soname,sensors.mt6893.so \
    -DHAL_MODULE_INFO_SYM=HMI \
    sensors_wrapper.c \
    -o out/sensors.mt6893.so \
    -llog -lm -ldl

file out/sensors.mt6893.so
readelf -sW out/sensors.mt6893.so | grep " HMI$"
readelf -d out/sensors.mt6893.so | grep NEEDED
