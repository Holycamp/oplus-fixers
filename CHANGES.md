# Fixes over the Gemini versions (Dec 14)

HAL sources (ck8nb-vendor-services/):
- perf-hal 2.4.3: removed the PPM CPU frequency ceiling (1.8/1.985/2.127 GHz). Clocks scale on demand.
- urcc-hal: client-supplied paths limited to /sys/ and /proc/, no "..", reads capped at 4 KiB (was arbitrary file read, unbounded).
- charger-v12: setChgSwitch (129) only acts on bypass commands (was: any switch call could enable bypass and stop charging).
- removed stale, uncompiled files: dpf-hal/main.rs, dpf-hal/fod_wake.rs, dpf-hal/src/icon_watch.rs, touch-hal/src/gesture_direct.rs.
- README matches the real layout.

rom_configs/:
- init.oplus.nandswap.sh: check_swapfile now really reports failure ({ rm; return 22; } instead of a subshell return)
  swappiness left at stock 60 (a 100 trial was reverted: another log shows kswapd0 hot with heavy zram use).
- init.ck8nb_rom_efficiency.rc: settings put lines use exec_background so boot is not blocked.

Not changed (needs your data): touch-hal flag 22, boost tables, HANS.
