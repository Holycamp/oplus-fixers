CK8nB Motion Assist (OPlus AntiDizzy) Pure-C Sensors Wrapper
============================================================
Builds on FREE GitHub Actions ubuntu-latest in ~10 seconds (zero AOSP sync).

How it works:
- Wraps stock /vendor/lib64/hw/sensors.mt6893.real.so via standard C HMI.
- Passes all stock MTK sensors through unchanged.
- Injects ColorOS 17 Motion Assist virtual sensors:
    * 33171091 (oplus.sensor.car_scene)  - on-change
    * 33171092 (oplus.sensor.car_motion) - continuous (50 Hz)
- Works with BOTH stock HIDL 2.0 multihal AND future AIDL sensors-service.multihal.

Install into ROM vendor image (MIO-KITCHEN):
1. Rename stock:
     vendor/lib64/hw/sensors.mt6893.so  ->  vendor/lib64/hw/sensors.mt6893.real.so
2. Copy the GitHub artifact:
     dist/vendor/lib64/hw/sensors.mt6893.so  ->  vendor/lib64/hw/sensors.mt6893.so
3. Keep permissions 0644 (u:object_r:vendor_file:s0). Do NOT edit hals.conf.
4. Repack vendor.img & reboot.

Verify on device (cmd.exe):
  adb shell "su -c 'dumpsys sensorservice | grep -i -e car_scene -e car_motion -e cct -e shaking -e 33171091 -e 33171092 -e 33171001 -e 33171085; logcat -d | grep -i -e CK8nB_AntiDizzy -e AntiDizzy | tail -n 20'"
