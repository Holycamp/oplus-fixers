#!/bin/bash
# Cross-compile charger-v12 (v12.28.1) + Option B decimal-hook (liboplus_decimal_hook.so) for aarch64 Android.
set -euo pipefail
cd "$(dirname "$0")"
NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:?set ANDROID_NDK_HOME}}"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$TC/aarch64-linux-android30-clang"
export AR_aarch64_linux_android="$TC/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TC/aarch64-linux-android30-clang"

cargo build --release --target aarch64-linux-android
mkdir -p out
cp target/aarch64-linux-android/release/vendor-oplus-charger-v12 out/vendor.oplus.hardware.charger-V12-service
file out/vendor.oplus.hardware.charger-V12-service

if [ -f decimal-hook/build.sh ]; then
    bash decimal-hook/build.sh
    cp decimal-hook/build-arm64/liboplus_decimal_hook.so out/liboplus_decimal_hook.so
    file out/liboplus_decimal_hook.so
fi
