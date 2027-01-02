@echo off
setlocal
REM Emergency recovery script for Option B (restores original /system/bin/app_process64)
REM Usage:
REM   1) Kitchen restore:  restore_app_process64.bat "F:\MIO-KITCHEN-win\cos17port\isolated_system"
REM   2) TWRP/ADB restore: restore_app_process64.bat --adb-recovery

if "%~1"=="" (
    echo Usage:
    echo   restore_app_process64.bat ^<path_to_unpacked_system_dir^>
    echo   restore_app_process64.bat --adb-recovery
    exit /b 1
)

if /I "%~1"=="--adb-recovery" (
    echo Restoring /system_root/system/bin/app_process64.orig via ADB recovery...
    adb shell "if [ -f /system_root/system/bin/app_process64.orig ]; then cp -a /system_root/system/bin/app_process64.orig /system_root/system/bin/app_process64 && rm -f /system_root/system/lib64/liboplus_decimal_hook.so && sync && echo RESTORED_OK; else echo ERROR_NO_ORIG_BACKUP; exit 1; fi"
    exit /b %ERRORLEVEL%
)

python "%~dp0patch_app_process64.py" restore --system-dir "%~1"
exit /b %ERRORLEVEL%
