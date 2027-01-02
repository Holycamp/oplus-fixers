#!/bin/bash
# Cross-compile charger-v12 (v12.28.4) + Option B decimal-hook (liboplus_decimal_hook.so + liblsplant.so)
set -euo pipefail
cd "$(dirname "$0")"
NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:?set ANDROID_NDK_HOME}}"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$TC/aarch64-linux-android30-clang"
export AR_aarch64_linux_android="$TC/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TC/aarch64-linux-android30-clang"

cargo build --release --target aarch64-linux-android
rm -rf out out-system
mkdir -p out
cp target/aarch64-linux-android/release/vendor-oplus-charger-v12 out/vendor.oplus.hardware.charger-V12-service
file out/vendor.oplus.hardware.charger-V12-service

if [ -f decimal-hook/build.sh ]; then
    bash decimal-hook/build.sh
    # Stage Option B libs in proper system/system/lib64/ tree (never dumped into vendor/bin/hw/)
    mkdir -p out-system/system/system/lib64
    cp decimal-hook/build-arm64/liboplus_decimal_hook.so out-system/system/system/lib64/liboplus_decimal_hook.so
    cp decimal-hook/build-arm64/liblsplant.so out-system/system/system/lib64/liblsplant.so
    cp decimal-hook/scripts/patch_app_process64.py out-system/patch_app_process64.py
    file out-system/system/system/lib64/liboplus_decimal_hook.so out-system/system/system/lib64/liblsplant.so
fi
