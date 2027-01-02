# CK8nB / CK8n OPlus Fixers (ColorOS 17 + Stock HiOS 14 Vendor)

Minimal monorepo for all 7 custom Android 17 HALs and the Option B non-root charging decimal hook on Tecno Camon 20s Pro 5G (`CK8nB`, MT6891Z) / Camon 20 Pro 5G (`CK8n`, MT6893) running **Stock Android 14 (HiOS 14) Vendor** on Linux `5.10.275`.

## One Build, One Download
Run GitHub Actions workflow **Build & Verify All CK8nB HALs (v12.28.9)** (or `./build.sh` locally with Android NDK + SDK `d8`) to produce one artifact (`ck8nb-oplus-fixers-v12.28.9-ready-to-paste` (plus `ck8nb-build-reports-v12.28.9` for ELF/SHA-256 logs)) already staged in exact partition paths:

```text
vendor/
  bin/hw/
    vendor.oplus.hardware.charger-V12-service
    vendor.oplus.hardware.displaypanelfeature-service
    android.hardware.biometrics.face-service.default
    vendor.oplus.hardware.performance-service
    vendor.oplus.hardware.touch-service
    vendor.oplus.hardware.urcc-service
  lib64/hw/
    sensors.mt6893.so                  (rename stock sensors.mt6893.so -> sensors.mt6893.real.so first)
  etc/init/                            (1 .rc per HAL, 0 duplicates)
  etc/vintf/manifest/                  (1 .xml per HAL, 0 duplicates)
  etc/face_models/                     (yunet.onnx, sface.onnx, liveness.onnx)
  usr/keylayout/mtk-tpd.kl

system/
  system/lib64/
    liboplus_decimal_hook.so           (0644, u:object_r:system_lib_file:s0)
    liblsplant.so                      (0644, u:object_r:system_lib_file:s0)

selinux/
  system_file_contexts                 (append to kitchen config/system_file_contexts)
  system_fs_config                     (append to kitchen config/system_fs_config)
```

## Included HALs
1. **`charger-v12`** (`v12.28.9`) — Event-driven `NETLINK_KOBJECT_UEVENT` charger HAL + Option B `liboplus_decimal_hook.so` / `liblsplant.so` (`com.android.systemui`-only LSPlant hook).
2. **`dpf-hal`** (`v0.9.42`) — DisplayPanelFeature + DisplayColorFeature + MixLut3D (FOD + AOD).
3. **`face-hal`** (`v0.4.4`) — AIDL `IFace` V2 with ONNX YuNet + SFace + MiniFASNetV2.
4. **`perf-hal`** (`v2.4.3`) — `IPerformance` V5 (no forced CPU clock ceilings).
5. **`touch-hal`** (`v1.0.10`) — `IOplusTouch` V2 (DT2W + screen-off gestures).
6. **`urcc-hal`** (`v3.1.1`) — `IUrcc` V1 (GPU % telemetry, `/sys/` & `/proc/` scoped).
7. **`antidizzy-subhal`** — Pure-C `sensors.mt6893.so` HMI wrapper for ColorOS 17 Motion Assist (`33171091` / `33171092`).

## Install Notes (MIO-KITCHEN)
1. Copy `vendor/` and `system/` from the downloaded ZIP directly into your kitchen project folder.
2. Append `selinux/system_file_contexts` to `config/system_file_contexts` and `selinux/system_fs_config` to `config/system_fs_config` so both `/system/lib64/*.so` libraries are labeled `u:object_r:system_lib_file:s0` (`0644`) instead of `unlabeled`.
3. Ensure `system/system/bin/app_process64` has `DT_NEEDED: liboplus_decimal_hook.so` (Option B).
4. For `antidizzy-subhal`, rename stock `vendor/lib64/hw/sensors.mt6893.so` to `sensors.mt6893.real.so` before copying the wrapper.
