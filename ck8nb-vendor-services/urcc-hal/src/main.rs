//! Clean, zero-CPU-idle Rust AIDL HAL for `vendor.oplus.hardware.urcc.IUrcc/default` (V1).
//! - Serves live Mali GPU utilization for ColorOS CPU Vitalization / Performance Booster
//!   (`0x01020220` GPU_BUSY_PERCENTAGE -> `"<pct>%"`, `0x01020240` GPU_MEASURE_LOADING -> `"<pct>"`)
//!   with a 500ms TTL cache so rapid UI refreshes never thrash sysfs.
//! - Handles `INTERFACE_TRANSACTION` (`0x5f4e_5446`) cleanly (0 `associateClass` errors).
//! - All other transactions return clean AIDL `STATUS_OK` + 0 without interfering with MTK `libPowerHal`.

use rsbinder::{
    hub, Binder, Interface, Parcel, ProcessState, Result as BinderResult, Stability, StatusCode,
    TransactionCode, FIRST_CALL_TRANSACTION,
};
use std::ffi::CString;
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DESCRIPTOR: &str = "vendor.oplus.hardware.urcc.IUrcc";
const SERVICE_NAME: &str = "vendor.oplus.hardware.urcc.IUrcc/default";
const INTERFACE_VERSION: i32 = 1;
const INTERFACE_HASH: &str = "cae43655eaf0af39cbb6d273c5e2206eebe33a10";

const TX_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_ffff; // FIRST_CALL_TRANSACTION + 16777214
const TX_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffe;    // FIRST_CALL_TRANSACTION + 16777213
const TX_INTERFACE: TransactionCode = 0x5f4e_5446; // INTERFACE_TRANSACTION ('_NTF')
const LAST_USER_TX: TransactionCode = 0x00ff_fff0;

const RES_GPU_BUSY_PERCENTAGE: i32 = 0x0102_0220;
const RES_GPU_MEASURE_LOADING: i32 = 0x0102_0240;

static CACHED_GPU_PCT: Mutex<Option<(Instant, u32)>> = Mutex::new(None);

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
            __android_log_write(4, b"OplusUrccHal\0".as_ptr() as *const _, c.as_ptr());
        }
    }
}

fn read_live_gpu_pct() -> u32 {
    {
        let guard = CACHED_GPU_PCT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ts, pct)) = *guard {
            if ts.elapsed() < Duration::from_millis(500) {
                return pct;
            }
        }
    }

    let mut pct: Option<u32> = None;

    // 1. MediaTek GED gpu_utilization: "<active> <3d> <idle>" (first integer is active %)
    if let Ok(s) = std::fs::read_to_string("/sys/kernel/ged/hal/gpu_utilization") {
        if let Some(first) = s.split_whitespace().next().and_then(|w| w.parse::<u32>().ok()) {
            pct = Some(first.min(100));
        }
    }

    // 2. Fallback: /sys/module/ged/parameters/gpu_loading
    if pct.is_none() {
        if let Ok(s) = std::fs::read_to_string("/sys/module/ged/parameters/gpu_loading") {
            if let Ok(v) = s.trim().parse::<u32>() {
                pct = Some(v.min(100));
            }
        }
    }

    // 3. Fallback: /proc/mtk_mali/utilization ("ACTIVE=XX")
    if pct.is_none() {
        if let Ok(s) = std::fs::read_to_string("/proc/mtk_mali/utilization") {
            for tok in s.split(|c: char| c.is_whitespace() || c == '=' || c == '%') {
                if let Ok(v) = tok.parse::<u32>() {
                    if v <= 100 {
                        pct = Some(v);
                        break;
                    }
                }
            }
        }
    }

    // 4. Fallback: Mali devfreq cur_freq / max_freq
    let val = pct.unwrap_or_else(|| {
        let cur = std::fs::read_to_string("/sys/class/devfreq/13000000.mali/cur_freq")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(350_000_000);
        let max = std::fs::read_to_string("/sys/class/devfreq/13000000.mali/max_freq")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(886_000_000)
            .max(1);
        ((cur * 100) / max).clamp(1, 99) as u32
    });

    *CACHED_GPU_PCT.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), val));
    val
}

struct UrccService;
impl Interface for UrccService {}

impl rsbinder::Remotable for UrccService {
    fn descriptor() -> &'static str {
        DESCRIPTOR
    }

    fn on_transact(
        &self,
        code: TransactionCode,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> BinderResult<()> {
        match code {
            TX_GET_INTERFACE_VERSION => {
                reply.write(&0i32)?;
                reply.write(&INTERFACE_VERSION)?;
                Ok(())
            }
            TX_GET_INTERFACE_HASH => {
                reply.write(&0i32)?;
                reply.write(&INTERFACE_HASH)?;
                Ok(())
            }
            TX_INTERFACE => {
                reply.write(DESCRIPTOR)?;
                Ok(())
            }
            c if (FIRST_CALL_TRANSACTION..=LAST_USER_TX).contains(&c) => {
                // rsbinder already strips the interface token before on_transact();
                // scan all 4-byte-aligned words directly to catch int32[] { 0x01020220 / 0x01020240 }.
                let mut found_pct_fmt = false;
                let mut found_num_fmt = false;
                for _ in 0..64 {
                    match data.read::<i32>() {
                        Ok(w) if w == RES_GPU_BUSY_PERCENTAGE => {
                            found_pct_fmt = true;
                            break;
                        }
                        Ok(w) if w == RES_GPU_MEASURE_LOADING => {
                            found_num_fmt = true;
                            break;
                        }
                        Ok(_) => continue,
                        Err(_) => break,
                    }
                }
                if found_pct_fmt {
                    let pct = read_live_gpu_pct();
                    let s = format!("{pct}%");
                    reply.write(&0i32)?;
                    reply.write(&s)?;
                    return Ok(());
                } else if found_num_fmt {
                    let s = format!("{}", read_live_gpu_pct());
                    reply.write(&0i32)?;
                    reply.write(&s)?;
                    return Ok(());
                }
                reply.write(&0i32)?;
                reply.write(&0i32)?;
                Ok(())
            }
            _ => Err(StatusCode::UnknownTransaction),
        }
    }

    fn on_dump(&self, _writer: &mut dyn Write, _args: &[String]) -> BinderResult<()> {
        Ok(())
    }
}

fn main() {
    log_info("OplusUrccHal (IUrcc V1 + live GPU %) starting");
    if let Err(e) = ProcessState::init_default() {
        log_info(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    ProcessState::start_thread_pool();
    let binder = Binder::new_with_stability(UrccService, Stability::Vintf);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => log_info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            log_info(&format!("register failed: {e:?}"));
            std::process::exit(1);
        }
    }
    let _ = ProcessState::join_thread_pool();
}
