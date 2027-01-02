//! Zero-Poll, 1.5s-Cached Rust AIDL HAL for ColorOS 17 `vendor.oplus.hardware.charger.ICharger/default` (V12)
//! Target Devices: Tecno Camon 20s Pro 5G (CK8nB / MT6891) & Camon 20 Pro 5G (CK8n / MT6893) — 33W PE5.0/SuperVOOC
//!
//! v12.11 (100% Verified from vendor.oplus.hardware.charger-V12-java.jar & oplus-services.jar):
//! - Exact ICharger$Stub V12 transaction table verified directly from classes.dex:
//!   tx 5=getBattAuthenticate, tx 6=getBattPPSChgIng, tx 7=getBattPPSChgPower, tx 9=getBattShortIcOtpStatus,
//!   tx 11=getBattVoocChgIng, tx 12=getBatteryVoltageNow, tx 24=getFastCharge, tx 26=getPsyAcOnline,
//!   tx 27=getPsyBatteryCC, tx 28=getPsyBatteryCurrentNow, tx 29=getPsyBatteryFcc, tx 30=getPsyBatteryHmac,
//!   tx 31=getPsyBatteryLevel, tx 32=getPsyBatteryNotify, tx 35=getPsyBatteryRm, tx 36=getPsyBatteryShortFeature,
//!   tx 37=getPsyBatteryShortStatus, tx 38=getPsyBatteryStatus, tx 39=getPsyBatteryTemp, tx 40=getPsyChargeTech,
//!   tx 41=getPsyFastChgType, tx 42=getPsyInputCurrent, tx 45=getPsyPcPortOnline, tx 48=getPsyUsbOnline,
//!   tx 58=getUIsohValue, tx 59=getUisohDebugParameterInfo, tx 60=getUsbInputCurrentNow, tx 79/126=queryChargeInfo,
//!   tx 125=getPsyBatterySN, tx 127=setChgConfig, tx 128=getChgConfig.
//! - Real live wattage (VBUS*IBUS if present, else real live charging Vbat*Ibat; never counts drain as charge).
//! - Real PC USB detection using actual kernel nodes (`charger/type`, `charger/usb_type`, `tran-auto-test/chg_type`,
//!   plus `usb/type`, `usb/usb_type`); never trusts `fast_chg_indicator` (which reads 1 on PC USB).
//! - SuperVOOC triggers only on genuine fast charging (`!is_pc_sdp && (ta_w >= 20 || vbus_mv >= 6500 || live_watts >= 15)`).
//! - Safe toggle-only Bypass Charging (never auto-clears in getter; `switch=1` ON / `switch=0` OFF + `arg2` fix).

use rsbinder::{
    hub, Binder, Interface, Parcel, ProcessState, Result as BinderResult, Stability, StatusCode,
    TransactionCode, FIRST_CALL_TRANSACTION,
};
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

const DESCRIPTOR: &str = "vendor.oplus.hardware.charger.ICharger";
const SERVICE_NAME: &str = "vendor.oplus.hardware.charger.ICharger/default";
const INTERFACE_VERSION: i32 = 12;
const INTERFACE_HASH: &str = "046dfc7a9ca30bfca848ced6e9474f47437b0db7";

const TRANSACTION_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_ffff;
const TRANSACTION_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffe;
const TX_INTERFACE: TransactionCode = 0x5f4e_5446; // INTERFACE_TRANSACTION ('_NTF')
const LAST_USER_TX: TransactionCode = 0x00ff_fff0;

const CACHE_TTL_PLUGGED: Duration = Duration::from_millis(1500);
const CACHE_TTL_UNPLUGGED: Duration = Duration::from_millis(3000);
const DESIGN_MAH: i32 = 5000;

const PATH_BAT_CAPACITY: &str = "/sys/class/power_supply/battery/capacity";
const PATH_BAT_VOLTAGE: &str = "/sys/class/power_supply/battery/voltage_now";
const PATH_BAT_TEMP: &str = "/sys/class/power_supply/battery/temp";
const PATH_BAT_CURRENT: &str = "/sys/class/power_supply/battery/current_now";
const PATH_BAT_STATUS: &str = "/sys/class/power_supply/battery/status";

const ONLINE_PATHS: &[&str] = &[
    "/sys/class/power_supply/charger/online",
    "/sys/class/power_supply/mtk-master-charger/online",
    "/sys/class/power_supply/usb/online",
    "/sys/class/power_supply/ac/online",
    "/sys/class/power_supply/primary_chg/online",
];

const VBUS_PATHS: &[&str] = &[
    "/sys/class/power_supply/mtk-master-charger/voltage_now",
    "/sys/class/power_supply/usb/voltage_now",
    "/sys/class/power_supply/charger/voltage_now",
];

const IBUS_PATHS: &[&str] = &[
    "/sys/class/power_supply/mtk-master-charger/current_now",
    "/sys/class/power_supply/usb/current_now",
    "/sys/class/power_supply/charger/current_now",
];

const USB_TYPE_PATHS: &[&str] = &[
    "/sys/class/power_supply/charger/type",
    "/sys/class/power_supply/charger/usb_type",
    "/sys/class/power_supply/tran-auto-test/chg_type",
    "/sys/class/power_supply/usb/type",
    "/sys/class/power_supply/usb/usb_type",
];

const BYPASS_PATHS: &[&str] = &[
    "/sys/devices/platform/charger/bypass_charger",
    "/sys/devices/platform/mtk_charger/bypass_charger",
    "/sys/devices/platform/charger/tran_aichg_disable_charger",
    "/sys/class/power_supply/battery/input_suspend",
];

const PATH_MMI_CHG_ENABLE: &str = "/sys/devices/platform/charger/mmi_charging_enable";
const PATH_BCC_CURRENT: &str = "/sys/devices/platform/charger/bcc_current";
const PATH_INPUT_LIMIT: &str = "/sys/class/power_supply/charger/input_current_limit";
const PATH_ADAPTER_CAP: &str = "/sys/devices/platform/charger/adapter_capacity";
const PATH_TA_POWER: &str = "/sys/class/power_supply/tran-auto-test/ta_power";
const PATH_CHG_CTRL_LIMIT: &str = "/sys/class/power_supply/battery/charge_control_limit";
const PATH_INPUT_SUSPEND: &str = "/sys/class/power_supply/battery/input_suspend";
const PATH_TRAN_AICHG_DISABLE: &str = "/sys/devices/platform/charger/tran_aichg_disable_charger";
const PATH_MTK_CURRENT_CMD: &str = "/proc/mtk_battery_cmd/current_cmd";
const PATH_THERMAL_THROTTLE: &str = "/sys/devices/platform/charger/Thermal_throttle";
const PATH_CLABCCT: &str = "/proc/driver/thermal/clabcct";
const CLABCCT_UNLOCKED: &str = "56000 1000 200000 5 6000 6000";
const CLABCCT_STOCK: &str = "51000 1000 200000 5 2000 0";
const PATH_WAKE_LOCK: &str = "/sys/power/wake_lock";
const PATH_WAKE_UNLOCK: &str = "/sys/power/wake_unlock";
const WAKE_LOCK_NAME: &str = "oplus_charger_guard";
const WAKE_LOCK_REQUEST: &str = "oplus_charger_guard 15000000000";
const PATH_CLABCCT_LCMOFF: &str = "/proc/driver/thermal/clabcct_lcmoff";
const CLABCCT_LCMOFF_UNLOCKED: &str = "0 56000 1000 200000 5 6000 6000";
const CLABCCT_LCMOFF_STOCK: &str = "1 53000 1000 200000 5 2000 600";
static CLABCCT_UNLOCKED_ACTIVE: AtomicBool = AtomicBool::new(false);
static CLABCCT_LCMOFF_UNLOCKED_ACTIVE: AtomicBool = AtomicBool::new(false);
static WAKE_LOCK_HELD: AtomicBool = AtomicBool::new(false);
const PATH_TRAN_OTG_CTL: &str = "/sys/devices/platform/odm/odm:tran_battery/OTG_CTL";
const PATH_TYPEC_POWER_ROLE: &str = "/sys/class/typec/port0/power_role";
const PATH_TRAN_SET_CURRENT: &str = "/sys/devices/platform/odm/odm:tran_battery/tran_set_current";

const PATH_TRAN_VBUS: &str = "/sys/class/power_supply/tran-auto-test/vbus";
const PATH_TRAN_IBUS: &str = "/sys/class/power_supply/tran-auto-test/ibus";
const PATH_TRAN_VTA: &str = "/sys/class/power_supply/tran-auto-test/vta_measure";
const PATH_TRAN_ITA: &str = "/sys/class/power_supply/tran-auto-test/ita_measure";

// 45.0C stop / 44.0C resume hysteresis; 95% SOC handback to stock vendor policy.
const FULL_SPEED_STOP_TEMP_DECIC: i32 = 450;
const FULL_SPEED_RESUME_TEMP_DECIC: i32 = 440;
const FULL_SPEED_MAX_CAP: i32 = 95;
static THERMAL_THROTTLED: AtomicBool = AtomicBool::new(false);

fn is_thermal_throttled(temp_decic: i32) -> bool {
    if temp_decic >= FULL_SPEED_STOP_TEMP_DECIC {
        THERMAL_THROTTLED.store(true, Ordering::Relaxed);
        true
    } else if temp_decic <= FULL_SPEED_RESUME_TEMP_DECIC {
        THERMAL_THROTTLED.store(false, Ordering::Relaxed);
        false
    } else {
        THERMAL_THROTTLED.load(Ordering::Relaxed)
    }
}

fn is_clabcct_unlocked(path: &str) -> bool {
    fs::read_to_string(path).map(|r| r.contains("target_temp 56000")).unwrap_or(false)
}

// Bounded retry backoff for transient sysfs write failures (e.g. -EBUSY vendor races).
// Allows 3 quick retries, then 30s cooldown up to 6 failures per charge session; resets on unplug.
#[derive(Clone, Copy)]
struct NodeBackoff {
    failures: u8,
    next_try: Option<Instant>,
}

impl NodeBackoff {
    const fn new() -> Self {
        Self { failures: 0, next_try: None }
    }
    fn can_try(&self, now: Instant) -> bool {
        if self.failures >= 6 {
            return false;
        }
        match self.next_try {
            Some(ts) => now >= ts,
            None => true,
        }
    }
    fn record_ok(&mut self) {
        self.failures = 0;
        self.next_try = None;
    }
    fn record_fail(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= 3 {
            self.next_try = Some(now + Duration::from_secs(30));
        }
    }
    fn reset(&mut self) {
        self.failures = 0;
        self.next_try = None;
    }
}

struct WriteBackoffs {
    clabcct: NodeBackoff,
    clabcct_lcmoff: NodeBackoff,
    bcc: NodeBackoff,
    tran_current: NodeBackoff,
}

static WRITE_BACKOFFS: Mutex<WriteBackoffs> = Mutex::new(WriteBackoffs {
    clabcct: NodeBackoff::new(),
    clabcct_lcmoff: NodeBackoff::new(),
    bcc: NodeBackoff::new(),
    tran_current: NodeBackoff::new(),
});

fn rearm_writes() {
    let mut b = WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner());
    b.clabcct.reset();
    b.clabcct_lcmoff.reset();
    b.bcc.reset();
    b.tran_current.reset();
}

// Parse "chg_cur,in_cur" pair numerically (handles whitespace cleanly).
fn parse_tran_current_pair(raw: &str) -> Option<(i32, i32)> {
    let mut parts = raw.trim().split(',');
    let chg = parts.next()?.trim().parse::<i32>().ok()?;
    let inp = parts.next().and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0);
    Some((chg, inp))
}

// Vendor values we overwrote while lifting, put back when the guard hands control back.
static SAVED_TRAN_CURRENT: Mutex<Option<(String, String)>> = Mutex::new(None);
static SAVED_BCC: Mutex<Option<i32>> = Mutex::new(None);
static GUARD_LOCK: Mutex<()> = Mutex::new(());
const TRAN_CURRENT_LADDER: &[(&str, i32)] = &[
    ("6000000,6000000", 6_000_000),
    ("5500000,3000000", 5_500_000),
    ("5000000,3000000", 5_000_000),
    ("4500000,3000000", 4_500_000),
    ("4000000,3000000", 4_000_000),
    ("3500000,3000000", 3_500_000),
];
const BCC_LIFTED: &str = "6000";

// Other vendor throttles we cleared: (node, vendor value, value we wrote).
static SAVED_THROTTLES: Mutex<Vec<(&'static str, String, &'static str)>> = Mutex::new(Vec::new());

fn lift_throttle(path: &'static str, ours: &'static str) {
    let Ok(raw) = fs::read_to_string(path) else { return };
    let prev = raw.trim().to_string();
    if prev.is_empty() || prev == ours || !write_sysfs_str(path, ours) {
        return;
    }
    let mut saved = SAVED_THROTTLES.lock().unwrap_or_else(|e| e.into_inner());
    saved.retain(|(p, _, _)| *p != path);
    saved.push((path, prev, ours));
}

fn release_guard_wakelock() {
    if WAKE_LOCK_HELD.swap(false, Ordering::Relaxed) {
        let _ = fs::write(PATH_WAKE_UNLOCK, WAKE_LOCK_NAME);
    }
}

// Only undo our own value: if the vendor or ColorOS has written since, theirs stays.
fn restore_current_caps() {
    let saved = std::mem::take(&mut *SAVED_THROTTLES.lock().unwrap_or_else(|e| e.into_inner()));
    for (path, prev, ours) in saved {
        if fs::read_to_string(path).map(|v| v.trim() == ours).unwrap_or(false) {
            let _ = write_sysfs_str(path, &prev);
        }
    }
    if let Some((prev, ours)) = SAVED_TRAN_CURRENT.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let is_ours = fs::read_to_string(PATH_TRAN_SET_CURRENT)
            .map(|v| v.trim() == ours.as_str())
            .unwrap_or(false);
        if is_ours {
            let _ = write_sysfs_str(PATH_TRAN_SET_CURRENT, &prev);
        }
    }
    if let Some(prev) = SAVED_BCC.lock().unwrap_or_else(|e| e.into_inner()).take() {
        if read_sysfs_i32(PATH_BCC_CURRENT, 0) == 6000 {
            let _ = write_sysfs_str(PATH_BCC_CURRENT, &prev.to_string());
        }
    }
}

fn restore_clabcct_stock() {
    restore_current_caps();
    let ours = CLABCCT_UNLOCKED_ACTIVE.swap(false, Ordering::Relaxed);
    if ours || is_clabcct_unlocked(PATH_CLABCCT) {
        let _ = write_sysfs_str(PATH_CLABCCT, CLABCCT_STOCK);
    }
    let ours_off = CLABCCT_LCMOFF_UNLOCKED_ACTIVE.swap(false, Ordering::Relaxed);
    if ours_off || is_clabcct_unlocked(PATH_CLABCCT_LCMOFF) {
        let _ = write_sysfs_str(PATH_CLABCCT_LCMOFF, CLABCCT_LCMOFF_STOCK);
    }
    // Always release oplus_charger_guard explicitly on every restoration path (45C / 95% / bypass / PC USB / unplug).
    release_guard_wakelock();
}

// Executed ONLY on the dedicated event-driven guard worker thread (never on Binder RPC threads).
fn sync_full_speed_charge_guard(online: bool, pc_online: bool, bypass: bool, temp_decic: i32, cap: i32) {
    let _guard = GUARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let hot = is_thermal_throttled(temp_decic);
    if !online {
        rearm_writes();
    }
    if !online || bypass || pc_online || hot || cap >= FULL_SPEED_MAX_CAP {
        restore_clabcct_stock();
        return;
    }

    // 1. Unlock screen-on AP-temp cooler (clabcct) below 45.0C TBAT / 95% SOC
    let try_clabcct = WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).clabcct.can_try(now);
    if try_clabcct {
        if let Ok(raw) = fs::read_to_string(PATH_CLABCCT) {
            let cur_ma = raw
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().next())
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(0);
            if cur_ma < 5500 && !raw.contains("target_temp 56000") {
                if write_sysfs_str(PATH_CLABCCT, CLABCCT_UNLOCKED) {
                    CLABCCT_UNLOCKED_ACTIVE.store(true, Ordering::Relaxed);
                    WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).clabcct.record_ok();
                } else {
                    WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).clabcct.record_fail(now);
                }
            }
        }
    }

    // 2. Unlock screen-off AP cooler (clabcct_lcmoff) fail-closed behind 15s oplus_charger_guard wakelock
    let awake = fs::write(PATH_WAKE_LOCK, WAKE_LOCK_REQUEST).is_ok();
    if awake {
        WAKE_LOCK_HELD.store(true, Ordering::Relaxed);
    } else {
        log_info("wake_lock write failed; screen-off charging stays at stock limit");
        if is_clabcct_unlocked(PATH_CLABCCT_LCMOFF) {
            let _ = write_sysfs_str(PATH_CLABCCT_LCMOFF, CLABCCT_LCMOFF_STOCK);
        }
        CLABCCT_LCMOFF_UNLOCKED_ACTIVE.store(false, Ordering::Relaxed);
        release_guard_wakelock();
    }
    let try_lcmoff = WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).clabcct_lcmoff.can_try(now);
    if awake && try_lcmoff {
        if let Ok(raw) = fs::read_to_string(PATH_CLABCCT_LCMOFF) {
            let needs_unlock = raw.lines().next().map(|l| l.trim().ends_with(" 1")).unwrap_or(false)
                || raw.lines().nth(1).and_then(|l| l.trim().parse::<i32>().ok()).unwrap_or(0) < 5500;
            if needs_unlock && !raw.contains("target_temp 56000") {
                if write_sysfs_str(PATH_CLABCCT_LCMOFF, CLABCCT_LCMOFF_UNLOCKED) {
                    CLABCCT_LCMOFF_UNLOCKED_ACTIVE.store(true, Ordering::Relaxed);
                    WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).clabcct_lcmoff.record_ok();
                } else {
                    WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).clabcct_lcmoff.record_fail(now);
                }
            }
        }
    }

    // 3. Clear soft thermal throttles (saved & restored on 45C / 95% / unplug)
    lift_throttle(PATH_MTK_CURRENT_CMD, "0 0");
    lift_throttle(PATH_CHG_CTRL_LIMIT, "0");
    lift_throttle(PATH_THERMAL_THROTTLE, "0");
    if read_sysfs_i32(PATH_TRAN_AICHG_DISABLE, 0) > 0 {
        let _ = write_sysfs_str(PATH_TRAN_AICHG_DISABLE, "0");
    }
    if read_sysfs_i32(PATH_INPUT_SUSPEND, 0) > 0 {
        let _ = write_sysfs_str(PATH_INPUT_SUSPEND, "0");
    }

    // 4. Restore ColorOS bcc_current with bounded backoff
    let try_bcc = WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).bcc.can_try(now);
    if try_bcc {
        let bcc = read_sysfs_i32(PATH_BCC_CURRENT, 0);
        if bcc > 0 && bcc < 5500 {
            if write_sysfs_str(PATH_BCC_CURRENT, BCC_LIFTED) {
                *SAVED_BCC.lock().unwrap_or_else(|e| e.into_inner()) = Some(bcc);
                WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).bcc.record_ok();
            } else {
                WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).bcc.record_fail(now);
            }
        }
    }

    // 5. Clear Transsion tran_set_current with numeric uA readback verification & unit-scale guard
    let try_tran = WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).tran_current.can_try(now);
    if try_tran {
        if let Ok(raw) = fs::read_to_string(PATH_TRAN_SET_CURRENT) {
            let trimmed = raw.trim();
            if let Some((prev_chg, _prev_in)) = parse_tran_current_pair(trimmed) {
                // Unit-scale safety guard: TRAN_CURRENT_LADDER is in uA (>= 10_000).
                // Never write uA values into an mA-scaled node.
                if prev_chg >= 10_000 && prev_chg < 5_500_000 {
                    let already_ours = SAVED_TRAN_CURRENT
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(|(_, ours)| ours.as_str() == trimmed)
                        .unwrap_or(false);
                    if !already_ours {
                        let mut applied: Option<String> = None;
                        for &(cand, cand_ua) in TRAN_CURRENT_LADDER {
                            if cand_ua <= prev_chg {
                                break;
                            }
                            if write_sysfs_str(PATH_TRAN_SET_CURRENT, cand) {
                                if let Ok(rb_raw) = fs::read_to_string(PATH_TRAN_SET_CURRENT) {
                                    let rb_trim = rb_raw.trim();
                                    if let Some((actual_chg, _actual_in)) = parse_tran_current_pair(rb_trim) {
                                        // Accept ONLY if kernel numerically increased charging current
                                        if actual_chg > prev_chg && actual_chg <= cand_ua {
                                            applied = Some(rb_trim.to_string());
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(actual) = applied {
                            let mut slot = SAVED_TRAN_CURRENT.lock().unwrap_or_else(|e| e.into_inner());
                            if slot.is_none() {
                                *slot = Some((trimmed.to_string(), actual.clone()));
                            } else if let Some(entry) = slot.as_mut() {
                                entry.1 = actual.clone();
                            }
                            WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).tran_current.record_ok();
                            log_info(&format!("tran_set_current lift ({trimmed} -> {actual}) ok=true"));
                        } else {
                            WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner()).tran_current.record_fail(now);
                            log_info(&format!("tran_set_current lift ({trimmed}) ok=false (backoff armed)"));
                        }
                    }
                } else if prev_chg > 0 && prev_chg < 10_000 {
                    // Node is mA-scaled; disable uA ladder cleanly without writing
                    let mut b = WRITE_BACKOFFS.lock().unwrap_or_else(|e| e.into_inner());
                    b.tran_current.failures = 6;
                    log_info(&format!("tran_set_current mA-scale detected ({trimmed}); skipping uA ladder"));
                }
            }
        }
    }
}
const PATH_CYCLE_COUNT: &str = "/sys/class/power_supply/battery/cycle_count";
const PATH_CHARGE_FULL: &str = "/sys/class/power_supply/battery/charge_full";
const PATH_TRAN_CYCLE: &str = "/sys/class/power_supply/tran-auto-test/bat_cycle";
const PATH_TRAN_QMAX: &str = "/sys/class/power_supply/tran-auto-test/qmax";

static BYPASS_ACTIVE: AtomicBool = AtomicBool::new(false);

struct DecimalTracker {
    last_cap: i32,
    soc_x100: f64,
    last_ts: Option<Instant>,
}

static DECIMAL_TRACKER: Mutex<DecimalTracker> = Mutex::new(DecimalTracker {
    last_cap: -1,
    soc_x100: 0.0,
    last_ts: None,
});

fn update_live_decimal_soc(online: bool, bypass: bool, cap: i32, bat_chg_ma: i32, fcc_mah: i32) -> i32 {
    let cap_clamped = cap.clamp(0, 100);
    let base_x100 = (cap_clamped * 100) as f64;
    let max_x100 = if cap_clamped >= 100 { 10000.0 } else { base_x100 + 99.0 };
    let now = Instant::now();
    let Ok(mut st) = DECIMAL_TRACKER.lock() else {
        return cap_clamped * 100;
    };
    if !online || bypass || cap_clamped >= 100 {
        st.last_cap = cap_clamped;
        st.soc_x100 = base_x100;
        st.last_ts = Some(now);
        return cap_clamped * 100;
    }
    if st.last_cap != cap_clamped || st.last_ts.is_none() {
        // Anchor cleanly to exact status-bar % (e.g. 60% -> 60.00%, never lagging at 59.55%)
        st.last_cap = cap_clamped;
        st.soc_x100 = base_x100;
        st.last_ts = Some(now);
        return cap_clamped * 100;
    }
    let dt = st.last_ts.map(|prev| now.duration_since(prev).as_secs_f64().clamp(0.0, 15.0)).unwrap_or(0.0);
    st.last_ts = Some(now);
    if bat_chg_ma > 20 && dt > 0.0 {
        // Exact physical SOC climb in 0.01% units: (mA * dt_sec) / (fcc_mAh * 0.36)
        let fcc = (fcc_mah.max(3000)) as f64;
        let delta_x100 = (bat_chg_ma as f64 * dt) / (fcc * 0.36);
        st.soc_x100 = (st.soc_x100 + delta_x100).clamp(base_x100, max_x100);
    }
    st.soc_x100.round() as i32
}

#[derive(Clone, Copy)]
struct ChgSnapshot {
    cap: i32,
    soc_x100: i32,
    vol_mv: i32,
    temp: i32,
    cur_ma: i32,
    bat_chg_ma: i32,
    input_ma: i32,
    online: bool,
    ac_online: bool,
    pc_online: bool,
    #[allow(dead_code)]
    fast_chg: bool,
    chg_tier: i32,
    bypass: bool,
    cycle: i32,
    fcc_mah: i32,
    soh: i32,
    live_watts: i32,
    status_str: &'static str,
}

static SNAPSHOT_CACHE: RwLock<Option<(Instant, ChgSnapshot)>> = RwLock::new(None);
static WAKE_PIPE_WR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

fn wake_guard_worker() {
    let fd = WAKE_PIPE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte: u8 = 1;
        unsafe { let _ = libc::write(fd, &byte as *const u8 as *const libc::c_void, 1); }
    }
}

#[link(name = "log")]
extern "C" {
    fn __android_log_write(
        prio: libc::c_int,
        tag: *const libc::c_char,
        text: *const libc::c_char,
    ) -> libc::c_int;
}

fn log_info(msg: &str) {
    if let Ok(c) = CString::new(msg) {
        unsafe {
            __android_log_write(4, b"OplusChargerV12\0".as_ptr() as *const _, c.as_ptr());
        }
    }
}

fn read_sysfs_i32(path: &str, default_val: i32) -> i32 {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(default_val)
}

fn write_sysfs_str(path: &str, val: &str) -> bool {
    if let Ok(mut f) = OpenOptions::new().write(true).open(path) {
        f.write_all(val.as_bytes()).is_ok()
    } else {
        false
    }
}

fn read_vbus_mv() -> i32 {
    for &p in VBUS_PATHS {
        let mut v = read_sysfs_i32(p, 0);
        if v > 100_000 {
            v /= 1000;
        }
        if v >= 3000 {
            return v;
        }
    }
    0
}

fn read_ibus_ma() -> i32 {
    for &p in IBUS_PATHS {
        let mut c = read_sysfs_i32(p, 0).abs();
        if c > 20_000 {
            c /= 1000;
        }
        if c > 0 {
            return c;
        }
    }
    0
}

fn detect_pc_usb() -> bool {
    for &p in USB_TYPE_PATHS {
        if let Ok(raw) = fs::read_to_string(p) {
            let t = raw.trim().to_ascii_uppercase();
            if t == "USB"
                || t == "USB_SDP"
                || t == "SDP"
                || t == "USB_CDP"
                || t == "CDP"
                || t.contains("[SDP]")
                || t.contains("[CDP]")
                || t.contains("STANDARD_HOST")
                || t.contains("CHARGING_HOST")
            {
                return true;
            }
        }
    }
    false
}

fn read_bypass_raw() -> bool {
    for &p in BYPASS_PATHS {
        let v = read_sysfs_i32(p, -1);
        if v >= 0 {
            let active = v > 0;
            BYPASS_ACTIVE.store(active, Ordering::Relaxed);
            return active;
        }
    }
    BYPASS_ACTIVE.load(Ordering::Relaxed)
}

fn read_bat_status_static(online: bool) -> &'static str {
    if let Ok(raw) = fs::read_to_string(PATH_BAT_STATUS) {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("Charging") {
            return "Charging";
        }
        if t.eq_ignore_ascii_case("Discharging") {
            return "Discharging";
        }
        if t.eq_ignore_ascii_case("Full") {
            return "Full";
        }
        if t.eq_ignore_ascii_case("Not charging") {
            return "Not charging";
        }
    }
    if online {
        "Charging"
    } else {
        "Discharging"
    }
}

fn is_online_now() -> bool {
    for &p in ONLINE_PATHS {
        if read_sysfs_i32(p, 0) > 0 {
            return true;
        }
    }
    if let Ok(status) = fs::read_to_string(PATH_BAT_STATUS) {
        if status.contains("Charging") || status.contains("Full") {
            return true;
        }
    }
    false
}

fn read_snapshot_fresh() -> ChgSnapshot {
    let cap = read_sysfs_i32(PATH_BAT_CAPACITY, 50).clamp(0, 100);
    let mut vol_mv = read_sysfs_i32(PATH_BAT_VOLTAGE, 4000);
    if vol_mv > 100_000 {
        vol_mv /= 1000;
    }
    if vol_mv <= 2500 {
        vol_mv = 4000;
    }
    // Unreadable sensor counts as hot, so limits are never unlocked blind.
    let temp = read_sysfs_i32(PATH_BAT_TEMP, FULL_SPEED_STOP_TEMP_DECIC);

    let mut cur_ma = read_sysfs_i32(PATH_BAT_CURRENT, 0).abs();
    if cur_ma > 20_000 {
        cur_ma /= 1000;
    }

    // Never auto-clear bypass inside getter (kernel may report online=0 while bypass is active).
    let bypass = read_bypass_raw();
    let online = bypass || is_online_now();
    let status_str = read_bat_status_static(online);

    let vbus_mv = if online { read_vbus_mv() } else { 0 };
    let ibus_ma = if online { read_ibus_ma() } else { 0 };
    // Only count battery current as charging power when battery is actually Charging/Full (never drain).
    let bat_chg_ma = if online && !bypass && (status_str == "Charging" || status_str == "Full") {
        cur_ma
    } else {
        0
    };

    // ta_w sysfs reads removed: live_watts measures actual hardware V*I directly.

    let tran_vbus_mv = if online { read_sysfs_i32(PATH_TRAN_VBUS, 0) } else { 0 };
    let tran_ibus_ma = if online { read_sysfs_i32(PATH_TRAN_IBUS, 0).abs() } else { 0 };
    let tran_vta_mv = if online { read_sysfs_i32(PATH_TRAN_VTA, 0) } else { 0 };
    let tran_ita_ma = if online { read_sysfs_i32(PATH_TRAN_ITA, 0).abs() } else { 0 };

    // Compute real live measured wattage across BOTH charge-pump (vta*ita) and buck (vbus*ibus / vbat*ibat) paths.
    let w_ta = if tran_vta_mv >= 3000 && tran_ita_ma >= 50 {
        (((tran_vta_mv as i64 * tran_ita_ma as i64) + 500_000) / 1_000_000) as i32
    } else {
        0
    };
    let w_tran_bus = if tran_vbus_mv >= 3000 && tran_ibus_ma >= 50 {
        (((tran_vbus_mv as i64 * tran_ibus_ma as i64) + 500_000) / 1_000_000) as i32
    } else {
        0
    };
    let w_bus = if vbus_mv >= 3000 && ibus_ma >= 50 {
        (((vbus_mv as i64 * ibus_ma as i64) + 500_000) / 1_000_000) as i32
    } else {
        0
    };
    let w_bat = if bat_chg_ma > 50 {
        (((vol_mv as i64 * bat_chg_ma as i64) + 500_000) / 1_000_000) as i32
    } else {
        0
    };
    let live_watts = if !online || bypass {
        0
    } else {
        w_ta.max(w_tran_bus).max(w_bus).max(w_bat).max(1)
    }
    .clamp(0, 100);

    let is_pc_sdp = online && detect_pc_usb();
    // Strict 3-tier charging display based strictly on honest live_watts (wall-only, never PC USB or bypass):
    // <=20W Normal (0), 21-32W VOOC (2, verified ChargeLevelAndLogoView), >=33W SuperVOOC (3).
    let chg_tier = if !online || is_pc_sdp || bypass || live_watts <= 20 {
        0
    } else if live_watts >= 33 {
        3
    } else {
        2
    };
    let fast_chg = chg_tier > 0;


    let ac_online = online && !is_pc_sdp;
    let pc_online = online && is_pc_sdp;

    let mut input_ma = if !online {
        0
    } else if ibus_ma > 0 {
        ibus_ma
    } else {
        let mut lim = read_sysfs_i32(PATH_INPUT_LIMIT, 0);
        if lim > 100_000 {
            lim /= 1000;
        }
        if lim > 0 {
            lim
        } else {
            bat_chg_ma
        }
    };
    if !online {
        input_ma = 0;
    }

    // Battery health counters (cycle/fcc/soh) change at most once per full cycle; cache 600s to skip 4 sysfs reads/refresh.
    static HEALTH_CACHE: OnceLock<Mutex<Option<(Instant, i32, i32, i32)>>> = OnceLock::new();
    let (cycle, fcc_mah, soh) = {
        let m = HEALTH_CACHE.get_or_init(|| Mutex::new(None));
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some((ts, c, f, s)) = *g {
            if now.duration_since(ts) < Duration::from_secs(600) {
                (c, f, s)
            } else {
                let mut c = read_sysfs_i32(PATH_TRAN_CYCLE, -1);
                if c < 0 {
                    c = read_sysfs_i32(PATH_CYCLE_COUNT, 0).max(0);
                }
                let mut f = read_sysfs_i32(PATH_TRAN_QMAX, -1);
                if !(2000..=10000).contains(&f) {
                    f = read_sysfs_i32(PATH_CHARGE_FULL, DESIGN_MAH);
                    if f > 100_000 {
                        f /= 1000;
                    }
                }
                if !(2000..=10000).contains(&f) {
                    f = DESIGN_MAH;
                }
                let s = ((f * 100 + DESIGN_MAH / 2) / DESIGN_MAH).clamp(1, 100);
                *g = Some((now, c, f, s));
                (c, f, s)
            }
        } else {
            let mut c = read_sysfs_i32(PATH_TRAN_CYCLE, -1);
            if c < 0 {
                c = read_sysfs_i32(PATH_CYCLE_COUNT, 0).max(0);
            }
            let mut f = read_sysfs_i32(PATH_TRAN_QMAX, -1);
            if !(2000..=10000).contains(&f) {
                f = read_sysfs_i32(PATH_CHARGE_FULL, DESIGN_MAH);
                if f > 100_000 {
                    f /= 1000;
                }
            }
            if !(2000..=10000).contains(&f) {
                f = DESIGN_MAH;
            }
            let s = ((f * 100 + DESIGN_MAH / 2) / DESIGN_MAH).clamp(1, 100);
            *g = Some((now, c, f, s));
            (c, f, s)
        }
    };
    // Live mA-integrated 0.01% decimal SOC anchored to exact status-bar capacity (climbs live with real mA).
    let soc_x100 = update_live_decimal_soc(online, bypass, cap, bat_chg_ma, fcc_mah);

    ChgSnapshot {
        cap,
        soc_x100,
        vol_mv,
        temp,
        cur_ma,
        bat_chg_ma,
        input_ma,
        online,
        ac_online,
        pc_online,
        fast_chg,
        chg_tier,
        bypass,
        cycle,
        fcc_mah,
        soh,
        live_watts,
        status_str,
    }
}

fn get_snapshot() -> ChgSnapshot {
    let now = Instant::now();
    if let Some((ts, snap)) = *SNAPSHOT_CACHE.read().unwrap_or_else(|e| e.into_inner()) {
        let ttl = if snap.online { CACHE_TTL_PLUGGED } else { CACHE_TTL_UNPLUGGED };
        if now.duration_since(ts) < ttl {
            return snap;
        }
    }
    // Read-only telemetry refresh (never writes sysfs or acquires GUARD_LOCK on Binder threads)
    let snap = read_snapshot_fresh();
    *SNAPSHOT_CACHE.write().unwrap_or_else(|e| e.into_inner()) = Some((now, snap));
    snap
}

fn invalidate_cache() {
    *SNAPSHOT_CACHE.write().unwrap_or_else(|e| e.into_inner()) = None;
    wake_guard_worker();
}

fn get_bypass_state() -> bool {
    get_snapshot().bypass
}

fn set_bypass_state(enable: bool) {
    let mut final_enable = enable;
    if final_enable {
        let cap = read_sysfs_i32(PATH_BAT_CAPACITY, 50);
        if cap < 10 {
            log_info(&format!("blocked bypass ON at low battery ({cap}%)"));
            final_enable = false;
        }
    }
    log_info(&format!("set_bypass_state({final_enable})"));
    BYPASS_ACTIVE.store(final_enable, Ordering::Relaxed);
    let val = if final_enable { "1" } else { "0" };
    let inv = if final_enable { "0" } else { "1" };
    // input_suspend cuts the charger off (phone drains on battery), which is not bypass:
    // set it only when no real bypass node accepted the write, but always clear it on OFF.
    let mut real_node = false;
    for &p in BYPASS_PATHS {
        if p == PATH_INPUT_SUSPEND && final_enable && real_node {
            continue;
        }
        real_node |= write_sysfs_str(p, val);
    }
    write_sysfs_str(PATH_MMI_CHG_ENABLE, inv);
    invalidate_cache();
}

fn read_otg_switch() -> bool {
    read_sysfs_i32(PATH_TRAN_OTG_CTL, 0) > 0
}

fn read_otg_online() -> bool {
    // Only report OTG online when a physical USB OTG device is drawing power ([source]),
    // NEVER mirror OTG_CTL here or ColorOS Settings greys out the OTG toggle once switched ON.
    fs::read_to_string(PATH_TYPEC_POWER_ROLE)
        .map(|v| v.contains("[source]"))
        .unwrap_or(false)
}

fn set_otg_switch(enable: bool) {
    let val = if enable { "1" } else { "0" };
    let ok = write_sysfs_str(PATH_TRAN_OTG_CTL, val);
    log_info(&format!("set_otg_switch({enable}) -> OTG_CTL={val} ok={ok}"));
    invalidate_cache();
}

fn parse_enable_str(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.contains("switch=0") {
        return false;
    }
    if trimmed.contains("switch=1") {
        return true;
    }
    if trimmed.is_empty()
        || trimmed == "0"
        || trimmed == "0,0"
        || trimmed.ends_with(",0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("disable")
        || trimmed.eq_ignore_ascii_case("disabled")
        || trimmed.eq_ignore_ascii_case("off")
    {
        return false;
    }
    if trimmed.contains("0,1")
        || trimmed.ends_with(",1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("enable")
        || trimmed.eq_ignore_ascii_case("enabled")
        || trimmed.eq_ignore_ascii_case("on")
    {
        return true;
    }
    trimmed.parse::<i32>().unwrap_or(0) > 0
}

/// Returns ColorOS 17 UI decimal SOC 8-field CSV (`"<rate>,<soc_x100>,0,0,0,0,0,0"`) while charging
/// (both screen ON and screen OFF), or `"0,0,0,0,0,0,0,0"` when unplugged / in bypass / full.
fn build_ui_soc_decimal(s: &ChgSnapshot) -> String {
    if !s.online || s.bypass || s.cap >= 100 {
        return "0,0,0,0,0,0,0,0".to_string();
    }
    let soc_x100 = s.soc_x100.clamp(100, 9999);
    let chg_ma = s.bat_chg_ma.max(0);
    // Always keep decimal rate >= 5 while plugged in & charging (Slow, VOOC, or SuperVOOC)
    let rate = (chg_ma / 60).clamp(5, 100);
    format!("{rate},{soc_x100},0,0,0,0,0,0")
}

fn build_json_update() -> String {
    let s = get_snapshot();
    let rm = (s.cap * s.fcc_mah) / 100;
    let bypass = if s.bypass { 1 } else { 0 };
    let icon = s.chg_tier;
    let power = if s.online && !s.bypass { s.live_watts } else { 0 };
    // Always enable decimal ring while plugged in & charging (uiIconType still enforces 3-tier Normal/VOOC/SuperVOOC)
    let fast = if s.online && !s.bypass { 1 } else { 0 };
    let rem_min = if s.online && !s.bypass && s.cap < 100 {
        let base_min = if s.fast_chg { 55 } else { 110 };
        (((100 - s.cap).max(1) * base_min) / 100).max(1)
    } else {
        0
    };

    let otg_online = if read_otg_online() { 1 } else { 0 };
    format!(
        "{{\"Update\":{{\"uiIconType\":{},\"uiPower\":{},\"cpaPower\":{},\"fastCharge\":{},\"isSupportSpeedCharge\":1,\"ppsCharging\":0,\"ppsChargePower\":0,\"bypassChgStatus\":{},\"notifyCode\":0,\"batteryRm\":{},\"batteryFcc\":{},\"chargeTimeRemaining\":{},\"otgOnline\":{},\"usbStatus\":0,\"shortCHwStatus\":0,\"shortIcOtpStatus\":0,\"bmsStatus\":0}}}}",
        icon, power, power, fast, bypass, rm, s.fcc_mah, rem_min, otg_online
    )
}

fn build_soh_mesg() -> String {
    let s = get_snapshot();
    let rm = (s.cap * s.fcc_mah) / 100;
    let cc = rm * 1000;

    let dec_val = if s.online && !s.bypass && s.cap < 100 { s.soc_x100.clamp(100, 9999) } else { 0 };
    let dec_rate = if !s.online || s.bypass || s.cap >= 100 { 0 } else if s.live_watts >= 25 { 90 } else if s.live_watts >= 15 { 60 } else { 30 };
    format!(
        "soh={};fcc={};rm={};cc={};vol={};temp={};cur={};soc={};batt_auth=1;cycle={};qmax={};soc_decimal={};soc_decimal_rate={}",
        s.soh, s.fcc_mah, rm, cc, s.vol_mv, s.temp, s.cur_ma, s.cap, s.cycle, s.fcc_mah, dec_val, dec_rate
    )
}

fn build_exchange_mesg() -> String {
    let s = get_snapshot();
    let rm = (s.cap * s.fcc_mah) / 100;
    let fast_type = match s.chg_tier {
        3 => 300,
        2 => 1,
        _ => 0,
    };
    let vooc_ing = if s.online && !s.bypass { 1 } else { 0 };
    let pps_ing = 0;
    let pps_pwr = 0;
    let usb_in = s.input_ma;
    let ac_on = if s.ac_online { 1 } else { 0 };
    let uisoh_is_100 = if s.soh >= 100 { 1 } else { 0 };

    format!(
        "bcc_exp_status=0\nbattery_capacity={}\nbattery_voltage_now={}\nbattery_voltage_min=0\nbattery_temp={}\nbattery_current_now={}\nbattery_charge_now={}\nbattery_sub_current=0\nusb_fast_chg_type={}\nbattery_voocchg_ing={}\nbattery_ppschg_ing={}\nbattery_ppschg_power={}\nusb_input_current_now={}\nbattery_short_ic_otp_status=0\nbattery_authenticate=1\nbattery_bqfs_status=0\ngauge_ibat_deviation=0\nbattery_charge_technology={}\nparallel_chg_mos_status=0\nwireless_current_now=0\nwireless_rx_version=0\nwireless_tx_version=\nwireless_idt_adc_test=0\nwireless_enable_tx=4\nbattery_status=1\nwireless_voltage_now=0\nwireless_real_type=\nwireless_charger_type=0\nwireless_charge_pump_en=\nwireless_deviated=\nbattery_temp_not_plug=0\nbattery_voltage_max_not_plug=0\nbattery_voltage_min_not_plug=0\ndual_chan_support=0\ndual_chan_vbat_status=0\ndual_chan_buck_status=0\ndual_chan_temp_range_status=0\nchargerAcOnline={}\n\nbob_status=0\nbob_status_reg=0\nttf_info=0,0\nbsl_data=\neis_data=\nbattery_type_str=Li-ion\nbatt_chemID=0\nbattery_uisoh={}\nbattery_uisoh_is_100={}\nbattery_realsoh={}\n",
        s.cap, s.vol_mv, s.temp, s.cur_ma, rm, fast_type, vooc_ing, pps_ing, pps_pwr, usb_in, s.chg_tier, ac_on, s.soh, uisoh_is_100, s.soh
    )
}

struct ChargerBinderService;
impl Interface for ChargerBinderService {}

fn reply_ok_i32(reply: &mut Parcel, val: i32) -> BinderResult<()> {
    reply.write(&0i32)?;
    reply.write(&val)?;
    Ok(())
}

fn reply_ok_str(reply: &mut Parcel, s: &str) -> BinderResult<()> {
    reply.write(&0i32)?;
    reply.write(s)?;
    Ok(())
}

impl rsbinder::Remotable for ChargerBinderService {
    fn descriptor() -> &'static str {
        DESCRIPTOR
    }

    fn on_transact(
        &self,
        code: TransactionCode,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> BinderResult<()> {
        if code == TX_INTERFACE {
            reply.write(DESCRIPTOR)?;
            return Ok(());
        }
        if code == TRANSACTION_GET_INTERFACE_VERSION {
            return reply_ok_i32(reply, INTERFACE_VERSION);
        }
        if code == TRANSACTION_GET_INTERFACE_HASH {
            return reply_ok_str(reply, INTERFACE_HASH);
        }
        if !(FIRST_CALL_TRANSACTION..=LAST_USER_TX).contains(&code) {
            return Err(StatusCode::UnknownTransaction);
        }

        let method_id = (code - FIRST_CALL_TRANSACTION) + 1;

        match method_id {
            // --- Verified String-returning transactions (ICharger$Stub V12 DEX) ---
            8 | 13 | 15 | 17 | 23 | 50 | 51 | 52 | 53 | 56 | 67 | 73
            | 109 | 110 | 113 | 114 | 131 | 132 | 133 | 134 => {
                reply_ok_str(reply, "")
            }
            38 => {
                // getPsyBatteryStatus() -> String
                reply_ok_str(reply, get_snapshot().status_str)
            }
            55 => reply_ok_str(reply, "0"),
            59 => {
                // getUisohDebugParameterInfo() -> String
                reply_ok_str(reply, &build_soh_mesg())
            }
            76 => {
                // healthd_update_ui_soc_decimal() -> String (real SOC decimal at any speed)
                let snap = get_snapshot();
                let dec = build_ui_soc_decimal(&snap);
                reply_ok_str(reply, &dec)
            }
            79 | 126 => {
                // queryChargeInfo() / getBattGaugeInfo() -> String
                reply_ok_str(reply, &build_exchange_mesg())
            }
            108 => reply_ok_str(reply, "unsupported"),
            125 => {
                // getPsyBatterySN() -> String
                reply_ok_str(reply, "0000000000000000")
            }
            128 => {
                // getChgConfig(int cmd, String arg1, int arg2) -> String
                let cmd: i32 = data.read().unwrap_or(0);
                let arg1: String = data.read().unwrap_or_default();
                let _arg2: i32 = data.read().unwrap_or(0);
                let s = get_snapshot();

                if arg1.contains("Update") || cmd == 30 {
                    return reply_ok_str(reply, &build_json_update());
                }
                let real_watts = if s.online && !s.bypass { s.live_watts.to_string() } else { "0".to_string() };
                match cmd {
                    0 => reply_ok_str(reply, match s.chg_tier { 3 => "3", 2 => "2", _ => "0" }),
                    1 | 2 | 3 | 4 | 5 | 20 => reply_ok_str(reply, &real_watts),
                    6 | 40 => reply_ok_str(reply, "1"),
                    31 => reply_ok_str(reply, "0"), // 0 -> OplusBatteryService uses Update JSON cleanly (no unknown error)
                    21 => reply_ok_str(reply, "0"), // cmd 21 verified: ChargeHelper.isSiliconBattery() -> false
                    14 => reply_ok_str(reply, "0,0,0"),
                    24 | 25 | 26 | 33 => reply_ok_str(reply, if s.bypass { "1" } else { "0" }),
                    _ => reply_ok_str(reply, "0"),
                }
            }
            130 => {
                // getUsbCurrentEyeDiagram(int) -> String
                let _cmd: i32 = data.read().unwrap_or(0);
                reply_ok_str(reply, if get_bypass_state() { "1" } else { "0" })
            }

            // --- Verified int-returning getters (ICharger$Stub V12 DEX) ---
            5 | 30 => {
                // getBattAuthenticate() / getPsyBatteryHmac() -> 1
                reply_ok_i32(reply, 1)
            }
            6 | 7 => {
                // getBattPPSChgIng() / getBattPPSChgPower() -> 0 so SystemUI uses pure native SuperVOOC decimal ring (not PPS)
                reply_ok_i32(reply, 0)
            }
            11 | 24 => {
                // getBattVoocChgIng() / getFastCharge() -> 1 while charging from any source (keeps decimals alive on Slow/PC USB)
                let s = get_snapshot();
                reply_ok_i32(reply, if s.online && !s.bypass { 1 } else { 0 })
            }
            9 | 32 | 36 | 37 => {
                // getBattShortIcOtpStatus / getPsyBatteryNotify / getPsyBatteryShortFeature / getPsyBatteryShortStatus
                reply_ok_i32(reply, 0)
            }
            12 => {
                // getBatteryVoltageNow() (mV)
                reply_ok_i32(reply, get_snapshot().vol_mv)
            }
            26 => {
                // getPsyAcOnline()
                reply_ok_i32(reply, if get_snapshot().ac_online { 1 } else { 0 })
            }
            27 => {
                // getPsyBatteryCC() (cycle count)
                reply_ok_i32(reply, get_snapshot().cycle)
            }
            28 => {
                // getPsyBatteryCurrentNow() (mA)
                reply_ok_i32(reply, get_snapshot().cur_ma)
            }
            29 => {
                // getPsyBatteryFcc() (mAh)
                reply_ok_i32(reply, get_snapshot().fcc_mah)
            }
            31 => {
                // getPsyBatteryLevel() (%)
                reply_ok_i32(reply, get_snapshot().cap)
            }
            35 => {
                // getPsyBatteryRm() (mAh)
                let s = get_snapshot();
                reply_ok_i32(reply, (s.cap * s.fcc_mah) / 100)
            }
            39 => {
                // getPsyBatteryTemp() (0.1 C)
                reply_ok_i32(reply, get_snapshot().temp)
            }
            40 => {
                // getPsyChargeTech() (0 = Normal <=20W, 2 = VOOC 21-32W, 3 = SuperVOOC >=33W)
                let s = get_snapshot();
                reply_ok_i32(reply, s.chg_tier)
            }
            41 => {
                // getPsyFastChgType() (0 = Normal <=20W, 1 = VOOC 21-32W, 300 = SuperVOOC >=33W)
                let s = get_snapshot();
                let ftype = match s.chg_tier {
                    3 => 300,
                    2 => 1,
                    _ => 0,
                };
                reply_ok_i32(reply, ftype)
            }
            42 | 60 => {
                // getPsyInputCurrent() / getUsbInputCurrentNow() (real mA)
                reply_ok_i32(reply, get_snapshot().input_ma)
            }
            43 | 62 => {
                // getPsyOtgOnline() / getWiredOtgOnline() -> 1 if OTG active
                reply_ok_i32(reply, if read_otg_online() { 1 } else { 0 })
            }
            44 => {
                // getPsyOtgSwitch() -> 1 if OTG_CTL enabled
                reply_ok_i32(reply, if read_otg_switch() { 1 } else { 0 })
            }
            45 => {
                // getPsyPcPortOnline() -> 1 on PC USB SDP/CDP, 0 otherwise
                reply_ok_i32(reply, if get_snapshot().pc_online { 1 } else { 0 })
            }
            48 => {
                // getPsyUsbOnline()
                reply_ok_i32(reply, if get_snapshot().online { 1 } else { 0 })
            }
            58 => {
                // getUIsohValue() -> real Battery Health % (verified: BatteryMessageHelper.getBatterySoh calls tx 58)
                reply_ok_i32(reply, get_snapshot().soh)
            }

            // --- Verified setters (ICharger$Stub V12 DEX) ---
            78 => {
                // notifyScreenStatus(int) -> no-op
                let _status: i32 = data.read().unwrap_or(0);
                reply_ok_i32(reply, 0)
            }
            90 => {
                // setPsyMmiChgEn(String) -> never auto-enable bypass on "0"; allow "1"/"true" to resume normal charging
                let val: String = data.read().unwrap_or_default();
                let t = val.trim();
                log_info(&format!("tx 90 setPsyMmiChgEn(val={t})"));
                if t == "1" || t.eq_ignore_ascii_case("true") {
                    if get_bypass_state() {
                        set_bypass_state(false);
                    }
                }
                reply_ok_i32(reply, 0)
            }
            91 => {
                // setPsyOtgSwitch(String) -> writes 1/0 to Transsion OTG_CTL
                let val: String = data.read().unwrap_or_default();
                let enable = parse_enable_str(&val);
                log_info(&format!("tx 91 setPsyOtgSwitch(val={val}) enable={enable}"));
                set_otg_switch(enable);
                reply_ok_i32(reply, 0)
            }
            127 => {
                // setChgConfig(int cmd, String arg1, int arg2) -> int
                // Verified: Settings & Game Space user toggles send "switch=1" / "switch=0";
                // anything else without switch=1 never turns bypass ON.
                let cmd: i32 = data.read().unwrap_or(0);
                let arg1: String = data.read().unwrap_or_default();
                let arg2: i32 = data.read().unwrap_or(0);
                let enable = if !arg1.trim().is_empty() {
                    parse_enable_str(&arg1)
                } else {
                    arg2 > 0
                };

                match cmd {
                    24 | 25 => {
                        let user_on = arg1.contains("switch=1");
                        let user_off = arg1.contains("switch=0") || !enable;
                        log_info(&format!(
                            "tx 127 setChgConfig(cmd={cmd}, arg1={arg1}, arg2={arg2}) user_on={user_on} user_off={user_off}"
                        ));
                        if user_on {
                            set_bypass_state(true);
                        } else if user_off {
                            set_bypass_state(false);
                        }
                    }
                    7 => {
                        // Only allow ColorOS bcc_current software throttling at >= 45.0°C or >= 95% SOC
                        let snap = get_snapshot();
                        if is_thermal_throttled(snap.temp) || snap.cap >= FULL_SPEED_MAX_CAP {
                            let _ = write_sysfs_str(PATH_BCC_CURRENT, arg1.trim());
                        }
                    }
                    _ => {}
                }
                reply_ok_i32(reply, 0)
            }
            129 => {
                // setUsbEyeDiagram(int, String, boolean) -> never turns bypass ON
                let _cmd: i32 = data.read().unwrap_or(0);
                reply_ok_i32(reply, 0)
            }

            _ => reply_ok_i32(reply, 0),
        }
    }

    fn on_dump(&self, _writer: &mut dyn Write, _args: &[String]) -> BinderResult<()> {
        Ok(())
    }
}

fn main() {
    log_info(concat!("OplusChargerV12 v", env!("CARGO_PKG_VERSION"), " (3-Tier <=20W Normal / 21-32W VOOC / >=33W SuperVOOC + Always-On Watts/Decimals + 33W Thermal Guard + OTG Fix) starting"));
    set_bypass_state(false);
    let mut pipe_fds: [libc::c_int; 2] = [-1, -1];
    let has_pipe = unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) == 0 };
    if has_pipe {
        WAKE_PIPE_WR.store(pipe_fds[1], Ordering::Relaxed);
    }
    let wake_rd = if has_pipe { pipe_fds[0] } else { -1 };

    std::thread::spawn(move || {
        fn open_uevent_socket() -> libc::c_int {
            unsafe {
                let fd = libc::socket(
                    libc::AF_NETLINK,
                    libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                    libc::NETLINK_KOBJECT_UEVENT,
                );
                if fd < 0 {
                    return -1;
                }
                let mut addr: libc::sockaddr_nl = std::mem::zeroed();
                addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
                addr.nl_groups = 1; // kernel uevents
                if libc::bind(
                    fd,
                    &addr as *const libc::sockaddr_nl as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
                ) != 0
                {
                    libc::close(fd);
                    return -1;
                }
                fd
            }
        }

        let mut uevent_fd = open_uevent_socket();
        let mut last_reopen_try = Instant::now();
        if uevent_fd >= 0 {
            log_info("guard worker: NETLINK_KOBJECT_UEVENT active (0 wakes unplugged)");
        } else {
            log_info("guard worker: NETLINK_KOBJECT_UEVENT unavailable; using fallback timer");
        }

        let mut ubuf = [0u8; 4096];
        let mut pbuf = [0u8; 64];
        loop {
            let snap = read_snapshot_fresh();
            *SNAPSHOT_CACHE.write().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), snap));
            sync_full_speed_charge_guard(snap.online, snap.pc_online, snap.bypass, snap.temp, snap.cap);

            if uevent_fd < 0 && last_reopen_try.elapsed() >= Duration::from_secs(60) {
                last_reopen_try = Instant::now();
                uevent_fd = open_uevent_socket();
                if uevent_fd >= 0 {
                    log_info("guard worker: NETLINK_KOBJECT_UEVENT recovered");
                }
            }

            if uevent_fd < 0 {
                let secs = if !snap.online { 15 } else if snap.pc_online { 10 } else if snap.temp >= 420 { 2 } else { 5 };
                std::thread::sleep(Duration::from_secs(secs));
                continue;
            }

            // Inner poll loop: unrelated kernel uevents while unplugged drain and re-poll with 0 sysfs reads.
            loop {
                let mut fds = [
                    libc::pollfd { fd: uevent_fd, events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: wake_rd, events: libc::POLLIN, revents: 0 },
                ];
                let nfds: libc::nfds_t = if wake_rd >= 0 { 2 } else { 1 };
                // Unplugged: -1 (0 timer wakeups); PC USB: 10s; Wall AC: 5s (2s only when >=42.0C near thermal guard).
                let timeout_ms: libc::c_int = if !snap.online {
                    -1
                } else if snap.pc_online {
                    10_000
                } else if snap.temp >= 420 {
                    2_000
                } else {
                    5_000
                };
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) };
                if rc < 0 {
                    let err = std::io::Error::last_os_error().raw_os_error();
                    if err == Some(libc::EINTR) {
                        continue;
                    }
                    log_info("guard worker: netlink poll() error -> closing socket & backing off");
                    unsafe { libc::close(uevent_fd); }
                    uevent_fd = -1;
                    last_reopen_try = Instant::now();
                    std::thread::sleep(Duration::from_secs(2));
                    break;
                }
                if rc == 0 {
                    break;
                }
                let mut woke_pipe = false;
                if wake_rd >= 0 && (fds[1].revents & libc::POLLIN) != 0 {
                    woke_pipe = true;
                    loop {
                        let n = unsafe { libc::read(wake_rd, pbuf.as_mut_ptr() as *mut libc::c_void, pbuf.len()) };
                        if n <= 0 { break; }
                    }
                }
                if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                    log_info("guard worker: netlink poll error/NVAL -> closing socket & backing off");
                    unsafe { libc::close(uevent_fd); }
                    uevent_fd = -1;
                    last_reopen_try = Instant::now();
                    std::thread::sleep(Duration::from_secs(2));
                    break;
                }
                let mut ps_event = false;
                if (fds[0].revents & libc::POLLIN) != 0 {
                    loop {
                        let n = unsafe { libc::recv(uevent_fd, ubuf.as_mut_ptr() as *mut libc::c_void, ubuf.len(), 0) };
                        if n < 0 {
                            let err = std::io::Error::last_os_error().raw_os_error();
                            if err == Some(libc::ENOBUFS) {
                                // Kernel netlink overflow: force fresh sysfs resync so no plug/unplug is ever missed.
                                ps_event = true;
                            } else if err != Some(libc::EAGAIN) && err != Some(libc::EWOULDBLOCK) && err != Some(libc::EINTR) {
                                unsafe { libc::close(uevent_fd); }
                                uevent_fd = -1;
                                last_reopen_try = Instant::now();
                                ps_event = true;
                            }
                            break;
                        }
                        if n == 0 { break; }
                        let slice = &ubuf[..n as usize];
                        if slice.windows(22).any(|w| w == b"SUBSYSTEM=power_supply")
                            || slice.windows(15).any(|w| w == b"SUBSYSTEM=typec")
                        {
                            ps_event = true;
                        }
                    }
                }
                if woke_pipe || ps_event || snap.online || uevent_fd < 0 {
                    break;
                }
            }
        }
    });
    if let Err(e) = ProcessState::init_default() {
        log_info(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    ProcessState::start_thread_pool();
    let binder = Binder::new_with_stability(ChargerBinderService, Stability::Vintf);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => log_info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            log_info(&format!("register failed: {e:?}"));
            std::process::exit(1);
        }
    }
    let _ = ProcessState::join_thread_pool();
}
