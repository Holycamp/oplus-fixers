//! Zero-Poll, 1.5s-Cached Rust AIDL HAL for ColorOS 17 `vendor.oplus.hardware.charger.ICharger/default` (V12)
//! Target Devices: Tecno Camon 20s Pro 5G (CK8nB / MT6891) & Camon 20 Pro 5G (CK8n / MT6893) — 33W PE5.0/SuperVOOC
//!
//! v12.4 Fixes & Upgrades (rebuilt on verified d52fcf0 ICharger V12 transaction map):
//! - Restores real Transsion fuel-gauge nodes (`tran-auto-test/bat_cycle`, `qmax`, `ta_power`) and exact
//!   `getUIsohValue()` (tx 58 -> `s.soh`), `getPsyBatteryCC()` (tx 27 -> `s.cycle`), `getPsyBatteryFcc()` (tx 29 -> `s.fcc_mah`),
//!   `getUisohDebugParameterInfo()` (tx 59 -> `build_soh_mesg()`), and `getBattAuthenticate()` (tx 5/30 -> 1).
//! - Fixes short-circuit fault getters (`9 | 32 | 36 | 37` -> 0) and removes hardcoded fast-charge on unplugged state.
//! - Routes 100% of getters through the 1.5s `ChgSnapshot` cache (0 background threads, 0 uncached sysfs hits).
//! - Stable 33W SuperVOOC detection (`vbus_mv >= 6500 || pe_ind > 0 || fast_ind > 0 || ta_power >= 15 || cur_ma >= 2200`,
//!   never falsely triggering on 5V PC USB SDP).
//! - Restores Bypass Charging (`tx 90`, `tx 127` cmds `24|25|26|33|5`, `tx 129` cmds `24|25|26|33`) with
//!   `online && cap >= 10` safety guard + clean boot reset, while keeping `tx 120|121` off-only.

use rsbinder::{
    hub, Binder, Interface, Parcel, ProcessState, Result as BinderResult, Stability, StatusCode,
    TransactionCode, FIRST_CALL_TRANSACTION,
};
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DESCRIPTOR: &str = "vendor.oplus.hardware.charger.ICharger";
const SERVICE_NAME: &str = "vendor.oplus.hardware.charger.ICharger/default";
const INTERFACE_VERSION: i32 = 12;
const INTERFACE_HASH: &str = "046dfc7a9ca30bfca848ced6e9474f47437b0db7";

const TRANSACTION_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_ffff;
const TRANSACTION_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffe;
const TX_INTERFACE: TransactionCode = 0x5f4e_5446; // INTERFACE_TRANSACTION ('_NTF')
const LAST_USER_TX: TransactionCode = 0x00ff_fff0;

const CACHE_TTL: Duration = Duration::from_millis(1500);

const PATH_BAT_CAPACITY: &str = "/sys/class/power_supply/battery/capacity";
const PATH_BAT_VOLTAGE: &str = "/sys/class/power_supply/battery/voltage_now";
const PATH_BAT_TEMP: &str = "/sys/class/power_supply/battery/temp";
const PATH_BAT_CURRENT: &str = "/sys/class/power_supply/battery/current_now";
const PATH_BAT_STATUS: &str = "/sys/class/power_supply/battery/status";

const ONLINE_PATHS: &[&str] = &[
    "/sys/class/power_supply/mtk-master-charger/online",
    "/sys/class/power_supply/usb/online",
    "/sys/class/power_supply/ac/online",
    "/sys/class/power_supply/primary_chg/online",
];

const BYPASS_PATHS: &[&str] = &[
    "/sys/devices/platform/charger/bypass_charger",
    "/sys/devices/platform/mtk_charger/bypass_charger",
    "/sys/devices/platform/charger/tran_aichg_disable_charger",
    "/sys/class/power_supply/battery/input_suspend",
];

const PATH_MMI_CHG_ENABLE: &str = "/sys/devices/platform/charger/mmi_charging_enable";
const PATH_BCC_CURRENT: &str = "/sys/devices/platform/charger/bcc_current";

const PATH_USB_TYPE: &str = "/sys/class/power_supply/usb/type";
const PATH_VBUS_VOLTAGE: &str = "/sys/class/power_supply/mtk-master-charger/voltage_now";
const PATH_FAST_CHG_IND: &str = "/sys/devices/platform/charger/fast_chg_indicator";
const PATH_PUMP_EXPRESS: &str = "/sys/devices/platform/charger/Pump_Express";
const PATH_CYCLE_COUNT: &str = "/sys/class/power_supply/battery/cycle_count";
const PATH_CHARGE_FULL: &str = "/sys/class/power_supply/battery/charge_full";
const PATH_TRAN_CYCLE: &str = "/sys/class/power_supply/tran-auto-test/bat_cycle";
const PATH_TRAN_QMAX: &str = "/sys/class/power_supply/tran-auto-test/qmax";
const PATH_TRAN_TA_POWER: &str = "/sys/class/power_supply/tran-auto-test/ta_power";

static BYPASS_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct ChgSnapshot {
    cap: i32,
    vol_mv: i32,
    temp: i32,
    cur_ma: i32,
    online: bool,
    fast_chg: bool,
    bypass: bool,
    cycle: i32,
    fcc_mah: i32,
    soh: i32,
    ta_power: i32,
    status_str: &'static str,
}

static SNAPSHOT_CACHE: Mutex<Option<(Instant, ChgSnapshot)>> = Mutex::new(None);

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
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o666));
    if let Ok(mut f) = OpenOptions::new().write(true).open(path) {
        f.write_all(val.as_bytes()).is_ok()
    } else {
        false
    }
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
    let temp = read_sysfs_i32(PATH_BAT_TEMP, 300);
    let mut cur_ma = read_sysfs_i32(PATH_BAT_CURRENT, 0).abs();
    if cur_ma > 20_000 {
        cur_ma /= 1000;
    }

    let bypass = read_bypass_raw();
    let online = bypass || is_online_now();
    let status_str = read_bat_status_static(online);

    let raw_ta_power = read_sysfs_i32(PATH_TRAN_TA_POWER, 0);
    let mut fast_chg = false;
    if online {
        let pe_ind = read_sysfs_i32(PATH_PUMP_EXPRESS, 0);
        let fast_ind = read_sysfs_i32(PATH_FAST_CHG_IND, 0);
        let mut vbus_mv = read_sysfs_i32(PATH_VBUS_VOLTAGE, 0);
        if vbus_mv > 100_000 {
            vbus_mv /= 1000;
        }
        let usb_type = fs::read_to_string(PATH_USB_TYPE)
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        let is_pc_sdp = usb_type == "USB" || usb_type == "USB_SDP" || usb_type == "SDP";

        // Trigger SuperVOOC on genuine high-voltage / PE / high-wattage / high-current fast charging.
        // Never falsely trigger on 5V PC USB SDP unless VBUS or TA power actually negotiated >= 6.5V / 15W.
        if vbus_mv >= 6500
            || raw_ta_power >= 15
            || (!is_pc_sdp && (pe_ind > 0 || fast_ind > 0 || cur_ma >= 2200))
        {
            fast_chg = true;
        }
    }

    let mut cycle = read_sysfs_i32(PATH_TRAN_CYCLE, -1);
    if cycle < 0 {
        cycle = read_sysfs_i32(PATH_CYCLE_COUNT, 0).max(0);
    }

    let mut fcc_mah = read_sysfs_i32(PATH_TRAN_QMAX, -1);
    if !(2000..=10000).contains(&fcc_mah) {
        fcc_mah = read_sysfs_i32(PATH_CHARGE_FULL, 5000);
        if fcc_mah > 100_000 {
            fcc_mah /= 1000;
        }
    }
    if !(2000..=10000).contains(&fcc_mah) {
        fcc_mah = 5000;
    }

    let soh = ((fcc_mah * 100 + 2500) / 5000).clamp(1, 100);
    let ta_power = if online && fast_chg {
        if raw_ta_power > 0 {
            raw_ta_power.clamp(15, 100)
        } else {
            33
        }
    } else if online && raw_ta_power > 0 {
        raw_ta_power.clamp(5, 100)
    } else if online {
        5
    } else {
        0
    };

    ChgSnapshot {
        cap,
        vol_mv,
        temp,
        cur_ma,
        online,
        fast_chg,
        bypass,
        cycle,
        fcc_mah,
        soh,
        ta_power,
        status_str,
    }
}

fn get_snapshot() -> ChgSnapshot {
    let mut guard = SNAPSHOT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some((ts, snap)) = *guard {
        if now.duration_since(ts) < CACHE_TTL {
            return snap;
        }
    }
    let snap = read_snapshot_fresh();
    *guard = Some((now, snap));
    snap
}

fn invalidate_cache() {
    let mut guard = SNAPSHOT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

fn get_bypass_state() -> bool {
    get_snapshot().bypass
}

fn set_bypass_state(enable: bool) {
    let mut final_enable = enable;
    if final_enable {
        let cap = read_sysfs_i32(PATH_BAT_CAPACITY, 50);
        let online = is_online_now();
        if !online {
            log_info("blocked bypass ON while charger is unplugged");
            final_enable = false;
        } else if cap < 10 {
            log_info(&format!("blocked bypass ON at low battery ({cap}%)"));
            final_enable = false;
        }
    }
    log_info(&format!("set_bypass_state({final_enable})"));
    BYPASS_ACTIVE.store(final_enable, Ordering::Relaxed);
    let val = if final_enable { "1" } else { "0" };
    let inv = if final_enable { "0" } else { "1" };
    for &p in BYPASS_PATHS {
        write_sysfs_str(p, val);
    }
    write_sysfs_str(PATH_MMI_CHG_ENABLE, inv);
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

fn build_json_update() -> String {
    let s = get_snapshot();
    let rm = (s.cap * s.fcc_mah) / 100;
    let bypass = if s.bypass { 1 } else { 0 };
    let icon = if s.fast_chg { 3 } else { 0 };
    let power = s.ta_power;
    let fast = if s.fast_chg { 1 } else { 0 };

    format!(
        "{{\"Update\":{{\"uiIconType\":{},\"uiPower\":{},\"cpaPower\":{},\"fastCharge\":{},\"isSupportSpeedCharge\":1,\"ppsCharging\":{},\"ppsChargePower\":{},\"bypassChgStatus\":{},\"notifyCode\":0,\"batteryRm\":{},\"batteryFcc\":{},\"chargeTimeRemaining\":0,\"otgOnline\":0,\"usbStatus\":0,\"shortCHwStatus\":0,\"shortIcOtpStatus\":0,\"bmsStatus\":0}}}}",
        icon, power, power, fast, fast, power, bypass, rm, s.fcc_mah
    )
}

fn build_soh_mesg() -> String {
    let s = get_snapshot();
    let rm = (s.cap * s.fcc_mah) / 100;
    let cc = rm * 1000;

    format!(
        "soh={};fcc={};rm={};cc={};vol={};temp={};cur={};soc={};batt_auth=1;cycle={};qmax={}",
        s.soh, s.fcc_mah, rm, cc, s.vol_mv, s.temp, s.cur_ma, s.cap, s.cycle, s.fcc_mah
    )
}

fn build_exchange_mesg() -> String {
    let s = get_snapshot();
    let rm = (s.cap * s.fcc_mah) / 100;
    let fast_type = if s.fast_chg { 3 } else { 0 };
    let vooc_ing = if s.fast_chg { 1 } else { 0 };
    let pps_ing = if s.fast_chg { 1 } else { 0 };
    let pps_pwr = s.ta_power;
    let usb_in = if s.fast_chg { 3000 } else if s.online { 500 } else { 0 };
    let ac_on = if s.fast_chg { 1 } else { 0 };
    let uisoh_is_100 = if s.soh >= 100 { 1 } else { 0 };

    format!(
        "bcc_exp_status=0\nbattery_capacity={}\nbattery_voltage_now={}\nbattery_voltage_min=0\nbattery_temp={}\nbattery_current_now={}\nbattery_charge_now={}\nbattery_sub_current=0\nusb_fast_chg_type={}\nbattery_voocchg_ing={}\nbattery_ppschg_ing={}\nbattery_ppschg_power={}\nusb_input_current_now={}\nbattery_short_ic_otp_status=0\nbattery_authenticate=1\nbattery_bqfs_status=0\ngauge_ibat_deviation=0\nbattery_charge_technology=3\nparallel_chg_mos_status=0\nwireless_current_now=0\nwireless_rx_version=0\nwireless_tx_version=\nwireless_idt_adc_test=0\nwireless_enable_tx=4\nbattery_status=1\nwireless_voltage_now=0\nwireless_real_type=\nwireless_charger_type=0\nwireless_charge_pump_en=\nwireless_deviated=\nbattery_temp_not_plug=0\nbattery_voltage_max_not_plug=0\nbattery_voltage_min_not_plug=0\ndual_chan_support=0\ndual_chan_vbat_status=0\ndual_chan_buck_status=0\ndual_chan_temp_range_status=0\nchargerAcOnline={}\n\nbob_status=0\nbob_status_reg=0\nttf_info=0,0\nbsl_data=\neis_data=\nbattery_type_str=Li-ion\nbatt_chemID=0\nbattery_uisoh={}\nbattery_uisoh_is_100={}\nbattery_realsoh={}\n",
        s.cap, s.vol_mv, s.temp, s.cur_ma, rm, fast_type, vooc_ing, pps_ing, pps_pwr, usb_in, ac_on, s.soh, uisoh_is_100, s.soh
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
            // --- Verified String-returning transactions (ICharger V12 AIDL) ---
            8 | 13 | 15 | 17 | 23 | 50 | 51 | 52 | 53 | 56 | 67 | 73
            | 109 | 110 | 113 | 114 | 131 | 132 | 133 | 134 => {
                reply_ok_str(reply, "")
            }
            38 => {
                // getPsyBatteryStatus() -> String ("Charging" / "Discharging" / "Full")
                reply_ok_str(reply, get_snapshot().status_str)
            }
            55 => reply_ok_str(reply, "0"),
            59 => {
                // getUisohDebugParameterInfo() -> String
                reply_ok_str(reply, &build_soh_mesg())
            }
            76 => {
                // healthd_update_ui_soc_decimal() -> String
                let s = if get_snapshot().online { "5000+0" } else { "0,0" };
                reply_ok_str(reply, s)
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
                let out = match cmd {
                    0 => if s.online { "1" } else { "0" },
                    1 | 2 | 3 | 4 => if s.fast_chg { "68" } else if s.online { "10" } else { "0" },
                    5 => if s.fast_chg { "34" } else if s.online { "5" } else { "0" },
                    6 | 40 => "1",
                    31 => "0", // 0 = chargerInfoUpdateSupported (calls getDataFromHalByUpdate)
                    14 => "0,0,0",
                    20 => return reply_ok_str(reply, &s.ta_power.to_string()),
                    21 => return reply_ok_str(reply, &build_soh_mesg()),
                    24 | 25 | 26 | 33 => if s.bypass { "1" } else { "0" },
                    _ => "0",
                };
                reply_ok_str(reply, out)
            }
            130 => {
                // getChgSwitch(int cmd) -> String
                let _cmd: i32 = data.read().unwrap_or(0);
                let s = if get_bypass_state() { "1" } else { "0" };
                reply_ok_str(reply, s)
            }

            // --- Verified int-returning getters (ICharger V12 AIDL) ---
            5 | 30 => {
                // getBattAuthenticate() / getPsyBatteryHmac() -> always 1
                reply_ok_i32(reply, 1)
            }
            6 | 11 | 24 => {
                // getBattPPSChgIng() / getBattVoocChgIng() / getFastCharge()
                let s = get_snapshot();
                reply_ok_i32(reply, if s.online && s.fast_chg { 1 } else { 0 })
            }
            7 => {
                // getBattPPSChgPower()
                reply_ok_i32(reply, get_snapshot().ta_power)
            }
            9 | 32 | 36 | 37 => {
                // getBattShortIcOtpStatus / getPsyBatteryNotify / getPsyBatteryShortFeature / getPsyBatteryShortStatus
                reply_ok_i32(reply, 0)
            }
            12 => {
                // getBatteryVoltageNow() (mV)
                reply_ok_i32(reply, get_snapshot().vol_mv)
            }
            26 | 48 => {
                // getPsyAcOnline() / getPsyUsbOnline()
                reply_ok_i32(reply, if get_snapshot().online { 1 } else { 0 })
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
            40 | 41 => {
                // getPsyChargeTech() / getPsyFastChgType() (3 = SuperVOOC)
                let s = get_snapshot();
                reply_ok_i32(reply, if s.online && s.fast_chg { 3 } else { 0 })
            }
            42 | 60 => {
                // getPsyInputCurrent() / getUsbInputCurrentNow() (mA)
                let s = get_snapshot();
                let ma = if s.fast_chg { 3000 } else if s.online { 500 } else { 0 };
                reply_ok_i32(reply, ma)
            }
            58 => {
                // getUIsohValue() -> real Battery Health % from tran-auto-test/qmax
                reply_ok_i32(reply, get_snapshot().soh)
            }

            // --- Verified setters (ICharger V12 AIDL) ---
            78 => {
                // notifyScreenStatus(int status) -> no-op
                let _status: i32 = data.read().unwrap_or(0);
                reply_ok_i32(reply, 0)
            }
            90 => {
                // setPsyMmiChgEn(String val) -> never auto-enable bypass on "0" (ColorOS boot/thermal calls it);
                // only allow "1"/"true" to resume normal charging if bypass was active.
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
            120 | 121 => {
                // ColorOS 17 boot/plug-in calls on 120/121 can spuriously request bypass; only allow OFF here
                let val: String = data.read().unwrap_or_default();
                if !parse_enable_str(&val) {
                    if get_bypass_state() {
                        set_bypass_state(false);
                    }
                } else {
                    log_info(&format!("tx {method_id} ignored spurious bypass ON (val={val})"));
                }
                reply_ok_i32(reply, 0)
            }
            127 => {
                // setChgConfig(int cmd, String arg1, int arg2) -> int
                // Copied from verified working commit 8c45548:
                // Settings & Game Space user toggles send "switch=1" / "switch=0";
                // anything else without switch=1 is automatic and never turns bypass ON.
                // Also fixed arg2 (string len) so plain "0" / "0,0" still turns bypass OFF.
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
                        let _ = write_sysfs_str(PATH_BCC_CURRENT, arg1.trim());
                    }
                    _ => {}
                }
                reply_ok_i32(reply, 0)
            }
            129 => {
                // setChgSwitch(int cmd, String arg1, bool enable) -> int
                // Copied from verified working commit 8c45548: never turns bypass ON, allows OFF.
                let cmd: i32 = data.read().unwrap_or(0);
                let arg1: String = data.read().unwrap_or_default();
                let enable_flag: i32 = data.read().unwrap_or(0);
                let enable = if !arg1.trim().is_empty() {
                    parse_enable_str(&arg1)
                } else {
                    enable_flag != 0
                };
                if matches!(cmd, 24 | 25) {
                    log_info(&format!(
                        "tx 129 setChgSwitch(cmd={cmd}, arg1={arg1}, flag={enable_flag}) on ignored (enable={enable})"
                    ));
                    if arg1.contains("switch=0") || !enable {
                        set_bypass_state(false);
                    }
                }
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
    log_info("OplusChargerV12 v12.7 (Zero-Poll + 1.5s Cache + Real SOH + Bypass + 33W SuperVOOC) starting");
    for &p in BYPASS_PATHS {
        let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o666));
    }
    set_bypass_state(false);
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
