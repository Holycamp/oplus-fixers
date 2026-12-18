//! Zero-Poll, 1.5s-Cached Rust AIDL HAL for ColorOS 17 `vendor.oplus.hardware.charger.ICharger/default` (V12)
//! Target Device: Tecno Camon 20s Pro 5G (CK8nB / Dimensity 8020 MT6891 / 33W SuperVOOC)
//!
//! Power & Thermal Improvements over `tran-chg-worker` polling HAL:
//! - ZERO background polling threads (0 wakeups/sec while idle; eliminates 94/sec unplugged wakeups & mt635x-auxadc storms).
//! - 1.5-second TTL snapshot cache on `/sys/class/power_supply/*` reads (instant invalidation on bypass/config writes).
//! - Proper `rsbinder 0.13` VINTF registration + `INTERFACE_TRANSACTION` (0 `associateClass` errors).
//! - v2.2.0: real battery health/cycles/FCC from tran-auto-test (qmax, bat_cycle); real adapter watts from
//!   tran-auto-test/ta_power; SuperVOOC icon only for a real >=20 W adapter (never SDP/PC USB);
//!   bypass turns ON only from the user's toggle (setChgConfig cmd 24/25 carrying "switch=1").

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
    "/sys/class/power_supply/charger/online",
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

const DESIGN_MAH: i32 = 5000;

static BYPASS_ACTIVE: AtomicBool = AtomicBool::new(false);

const PATH_ADAPTER_CAP: &str = "/sys/devices/platform/charger/adapter_capacity";
const PATH_TA_POWER: &str = "/sys/class/power_supply/tran-auto-test/ta_power";
const PATH_TRAN_CYCLE: &str = "/sys/class/power_supply/tran-auto-test/bat_cycle";
const PATH_TRAN_QMAX: &str = "/sys/class/power_supply/tran-auto-test/qmax";
const PATH_INPUT_LIMIT: &str = "/sys/class/power_supply/charger/input_current_limit";
const PATH_CYCLE_COUNT: &str = "/sys/class/power_supply/battery/cycle_count";
const PATH_CHARGE_FULL: &str = "/sys/class/power_supply/battery/charge_full";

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
    watts: i32,
    input_ma: i32,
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
    let mut online = bypass;
    if !online {
        for &p in ONLINE_PATHS {
            if read_sysfs_i32(p, 0) > 0 {
                online = true;
                break;
            }
        }
    }
    if !online {
        if let Ok(status) = fs::read_to_string(PATH_BAT_STATUS) {
            if status.contains("Charging") {
                online = true;
            }
        }
    }
    // Real adapter power in W (33 on the 33W charger, 2 on PC USB SDP). Only meaningful while online.
    let ta_w = if online {
        read_sysfs_i32(PATH_TA_POWER, 0).max(read_sysfs_i32(PATH_ADAPTER_CAP, 0)).clamp(0, 100)
    } else {
        0
    };
    // SuperVOOC only for a real high-power adapter. fast_chg_indicator reads 1 even on SDP, so it is not used.
    let fast_chg = online && ta_w >= 20;
    let watts = if !online {
        0
    } else if ta_w > 0 {
        ta_w
    } else {
        5
    };
    let mut input_ma = read_sysfs_i32(PATH_INPUT_LIMIT, 0);
    if input_ma > 100_000 {
        input_ma /= 1000;
    }
    if !online {
        input_ma = 0;
    } else if input_ma <= 0 {
        input_ma = 500;
    }
    // Real fuel-gauge values (battery/cycle_count and charge_full are fake on this kernel).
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
    let soh = ((fcc_mah * 100 + DESIGN_MAH / 2) / DESIGN_MAH).clamp(1, 100);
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
        watts,
        input_ma,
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
        if cap < 10 {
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

fn is_charger_online() -> bool {
    get_snapshot().online
}

fn get_voltage_mv() -> i32 {
    get_snapshot().vol_mv
}

fn get_current_ma() -> i32 {
    get_snapshot().cur_ma
}

fn parse_enable_str(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.contains("0,1")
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
    let power = s.watts;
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
    let pps_pwr = s.watts;
    let usb_in = s.input_ma;
    let ac_on = if s.fast_chg { 1 } else { 0 };

    format!(
        "bcc_exp_status=0\nbattery_capacity={}\nbattery_voltage_now={}\nbattery_voltage_min=0\nbattery_temp={}\nbattery_current_now={}\nbattery_charge_now={}\nbattery_sub_current=0\nusb_fast_chg_type={}\nbattery_voocchg_ing={}\nbattery_ppschg_ing={}\nbattery_ppschg_power={}\nusb_input_current_now={}\nbattery_short_ic_otp_status=0\nbattery_authenticate=1\nbattery_bqfs_status=0\ngauge_ibat_deviation=0\nbattery_charge_technology=3\nparallel_chg_mos_status=0\nwireless_current_now=0\nwireless_rx_version=0\nwireless_tx_version=\nwireless_idt_adc_test=0\nwireless_enable_tx=4\nbattery_status=1\nwireless_voltage_now=0\nwireless_real_type=\nwireless_charger_type=0\nwireless_charge_pump_en=\nwireless_deviated=\nbattery_temp_not_plug=0\nbattery_voltage_max_not_plug=0\nbattery_voltage_min_not_plug=0\ndual_chan_support=0\ndual_chan_vbat_status=0\ndual_chan_buck_status=0\ndual_chan_temp_range_status=0\nchargerAcOnline={}\n\nbob_status=0\nbob_status_reg=0\nttf_info=0,0\nbsl_data=\neis_data=\nbattery_type_str=Li-ion\nbatt_chemID=0\nbattery_uisoh={}\nbattery_uisoh_is_100={}\nbattery_realsoh={}\n",
        s.cap, s.vol_mv, s.temp, s.cur_ma, rm, fast_type, vooc_ing, pps_ing, pps_pwr, usb_in, ac_on, s.soh, if s.soh >= 100 { 1 } else { 0 }, s.soh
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
            // --- String-returning transactions (exact 26 codes in ICharger V12) ---
            8 | 13 | 15 | 17 | 23 | 50 | 51 | 52 | 53 | 56 | 67 | 73 | 109 | 110 | 113 | 114 => {
                reply_ok_str(reply, "")
            }
            38 => {
                let snap = get_snapshot();
                let s = if snap.fast_chg {
                    "Fast"
                } else if snap.online {
                    "Normal"
                } else {
                    "Unknown"
                };
                reply_ok_str(reply, s)
            }
            55 => reply_ok_str(reply, "0"),
            59 => reply_ok_str(reply, "mtk_gauge"),
            76 => {
                // UI Decimal SOC: "0,0" when offline, "5000+0" when charging
                let s = if is_charger_online() { "5000+0" } else { "0,0" };
                reply_ok_str(reply, s)
            }
            79 => reply_ok_str(reply, "Li-ion"),
            108 => reply_ok_str(reply, "unsupported"),
            125 | 126 => reply_ok_str(reply, &build_exchange_mesg()),
            128 => {
                // getChgConfig(int cmd, String arg1, int arg2) -> String
                let cmd: i32 = data.read().unwrap_or(0);
                let arg1: String = data.read().unwrap_or_default();
                let _arg2: i32 = data.read().unwrap_or(0);
                let snap = get_snapshot();
                let online = snap.online;
                let fast = snap.fast_chg;

                if arg1.contains("Update") || cmd == 30 {
                    return reply_ok_str(reply, &build_json_update());
                }
                let out = match cmd {
                    0 => if online { "1" } else { "0" },
                    1 | 2 | 3 | 4 => if fast { "68" } else if online { "10" } else { "0" },
                    5 => if fast { "34" } else if online { "5" } else { "0" },
                    6 | 40 => "1",
                    31 => "0", // 0 = chargerInfoUpdateSupported (OplusBatteryService calls getDataFromHalByUpdate; 1 triggers "unknown error"!)
                    14 => "0,0,0",
                    20 => return reply_ok_str(reply, &snap.watts.to_string()),
                    21 => return reply_ok_str(reply, &build_soh_mesg()),
                    24 | 25 | 26 | 33 => if get_bypass_state() { "1" } else { "0" },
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

            // --- Critical Battery Health / Authentication Getters (Prevent "Battery Error") ---
            5 | 30 => {
                // mmi_charging_enable: 1 when normal charging enabled, 0 when bypass active
                let v = if get_bypass_state() { 0 } else { 1 };
                reply_ok_i32(reply, v)
            }
            6 | 9 | 11 | 24 | 26 | 37 => {
                // battery_authenticate = 1, battery_status = 1, uisoh_is_100 = 1, fast_chg_support = 1
                reply_ok_i32(reply, 1)
            }
            35 => {
                // battery_fcc in mAh (real qmax from the fuel gauge)
                reply_ok_i32(reply, get_snapshot().fcc_mah)
            }
            48 | 68 => {
                // battery_uisoh / battery_realsoh (real %, qmax / 5000 mAh)
                reply_ok_i32(reply, get_snapshot().soh)
            }

            // --- Dynamic Power / Telemetry Getters ---
            7 | 63 => {
                let snap = get_snapshot();
                let bcc = if snap.fast_chg { 68 } else if snap.online { 10 } else { 0 };
                reply_ok_i32(reply, bcc)
            }
            12 => {
                let onl = if is_charger_online() { 1 } else { 0 };
                reply_ok_i32(reply, onl)
            }
            27 => {
                let snap = get_snapshot();
                let usb_ma = snap.input_ma;
                reply_ok_i32(reply, usb_ma)
            }
            28 => reply_ok_i32(reply, get_current_ma()),
            29 => {
                let snap = get_snapshot();
                reply_ok_i32(reply, (snap.cap * snap.fcc_mah) / 100)
            }
            31 | 64 => {
                let snap = get_snapshot();
                let pwr = snap.watts;
                reply_ok_i32(reply, pwr)
            }
            39 | 40 | 41 => reply_ok_i32(reply, read_sysfs_i32(PATH_BAT_TEMP, 300)),
            42 | 60 => reply_ok_i32(reply, read_sysfs_i32(PATH_BAT_CAPACITY, 50)),
            45 => reply_ok_i32(reply, get_voltage_mv()),
            47 | 66 => {
                let vooc = if get_snapshot().fast_chg { 1 } else { 0 };
                reply_ok_i32(reply, vooc)
            }
            58 => {
                let byp = if get_bypass_state() { 1 } else { 0 };
                reply_ok_i32(reply, byp)
            }
            75 => {
                // usb_fast_chg_type: 3 = SuperVOOC
                let t = if get_snapshot().fast_chg { 3 } else { 0 };
                reply_ok_i32(reply, t)
            }

            // --- Bypass Charging & Config Setters ---
            78 => {
                // setChargeStopThreshold(int level) - never auto-enable bypass here
                let _level: i32 = data.read().unwrap_or(0);
                reply_ok_i32(reply, 0)
            }
            120 | 121 => {
                // Never an on-switch: ColorOS fires these on boot/plug-in/Game Space. Turning OFF is always allowed.
                let val: String = data.read().unwrap_or_default();
                log_info(&format!("tx {method_id} bypass request ignored (val={val})"));
                if !parse_enable_str(&val) {
                    set_bypass_state(false);
                }
                reply_ok_i32(reply, 0)
            }
            127 => {
                // setChgConfig(int cmd, String arg1, int arg2) -> int
                let cmd: i32 = data.read().unwrap_or(0);
                let arg1: String = data.read().unwrap_or_default();
                let arg2: i32 = data.read().unwrap_or(0);
                let enable = parse_enable_str(&arg1) || arg2 > 0;

                match cmd {
                    24 | 25 => {
                        // The user's Settings toggle sends extra="1+switch=1"; anything else is automatic.
                        let user_on = arg1.contains("switch=1");
                        let user_off = arg1.contains("switch=0") || !enable;
                        log_info(&format!("tx 127 setChgConfig(cmd={cmd}, arg1={arg1}, arg2={arg2}) user_on={user_on}"));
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
                let cmd: i32 = data.read().unwrap_or(0);
                let arg1: String = data.read().unwrap_or_default();
                let enable_flag: i32 = data.read().unwrap_or(0);
                let enable = parse_enable_str(&arg1) || enable_flag != 0;
                if matches!(cmd, 24 | 25) {
                    log_info(&format!("tx 129 setChgSwitch(cmd={cmd}, arg1={arg1}, flag={enable_flag}) on ignored (enable={enable})"));
                    if !enable {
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
    log_info("OplusChargerV12 2.2.0 (Zero-Poll + real SoH/watts + toggle-only bypass) starting");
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
