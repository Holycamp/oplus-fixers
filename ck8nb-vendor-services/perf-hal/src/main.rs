//! Clean, zero-CPU-idle Rust AIDL HAL for `vendor.oplus.hardware.performance.IPerformance/default` (V3).
//! - Implements live `getHICpuLoading` (TX 0x24) returning `"cur_cpuloading:<pct>"` from `/proc/stat`
//!   so ColorOS 17 CPU Vitalization works natively with ZERO `PhoneManager.apk` patching!
//! - All other transactions return clean AIDL `STATUS_OK` + 0 without interfering with MTK `libPowerHal`.

use rsbinder::{
    hub, Binder, Interface, Parcel, ProcessState, Result as BinderResult, Stability, StatusCode,
    TransactionCode, FIRST_CALL_TRANSACTION,
};
use std::ffi::CString;
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DESCRIPTOR: &str = "vendor.oplus.hardware.performance.IPerformance";
const SERVICE_NAME: &str = "vendor.oplus.hardware.performance.IPerformance/default";
const INTERFACE_VERSION: i32 = 3;
const INTERFACE_HASH: &str = "notfrozen";

const TX_GET_HI_CPU_LOADING: TransactionCode = 0x24;
const TX_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_ffff; // FIRST_CALL_TRANSACTION + 16777214
const TX_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffe;    // FIRST_CALL_TRANSACTION + 16777213
const TX_INTERFACE: TransactionCode = 0x5f4e_5446; // INTERFACE_TRANSACTION ('_NTF')
const LAST_USER_TX: TransactionCode = 0x00ff_fff0;

static PREV_CPU_STAT: Mutex<Option<(u64, u64)>> = Mutex::new(None);
static CACHED_LOADING: Mutex<Option<(Instant, String)>> = Mutex::new(None);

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
            __android_log_write(4, b"OplusPerfHal\0".as_ptr() as *const _, c.as_ptr());
        }
    }
}

fn read_proc_stat_totals() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    if !line.starts_with("cpu ") {
        return None;
    }
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    let total: u64 = vals.iter().sum();
    Some((total, idle))
}

fn read_cpufreq_fallback_pct() -> u32 {
    let cur = std::fs::read_to_string("/sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(500_000);
    let max = std::fs::read_to_string("/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(2_000_000)
        .max(1);
    ((cur * 100) / max).clamp(5, 98) as u32
}

fn live_cpu_loading_string() -> String {
    {
        let cache = CACHED_LOADING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ts, ref val)) = *cache {
            if ts.elapsed() < Duration::from_millis(500) {
                return val.clone();
            }
        }
    }
    let pct = if let Some((total, idle)) = read_proc_stat_totals() {
        let mut guard = PREV_CPU_STAT.lock().unwrap_or_else(|e| e.into_inner());
        let res = if let Some((pt, pi)) = *guard {
            let dt = total.saturating_sub(pt);
            let di = idle.saturating_sub(pi);
            if dt > 0 {
                let busy = dt.saturating_sub(di);
                ((busy * 100) / dt).clamp(3, 99) as u32
            } else {
                read_cpufreq_fallback_pct()
            }
        } else {
            read_cpufreq_fallback_pct()
        };
        *guard = Some((total, idle));
        res
    } else {
        read_cpufreq_fallback_pct()
    };
    let out = format!("cur_cpuloading:{pct}");
    *CACHED_LOADING.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), out.clone()));
    out
}

struct PerfService;
impl Interface for PerfService {}

impl rsbinder::Remotable for PerfService {
    fn descriptor() -> &'static str {
        DESCRIPTOR
    }

    fn on_transact(
        &self,
        code: TransactionCode,
        _data: &mut Parcel,
        reply: &mut Parcel,
    ) -> BinderResult<()> {
        match code {
            TX_GET_HI_CPU_LOADING => {
                let loading = live_cpu_loading_string();
                reply.write(&0i32)?; // STATUS_OK
                reply.write(&loading)?;
                Ok(())
            }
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
    log_info("OplusPerfHal (IPerformance V3 + live CPU Vitalization) starting");
    let _ = read_proc_stat_totals().map(|s| {
        *PREV_CPU_STAT.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
    });
    if let Err(e) = ProcessState::init_default() {
        log_info(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    ProcessState::start_thread_pool();
    let binder = Binder::new_with_stability(PerfService, Stability::Vintf);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => log_info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            log_info(&format!("register failed: {e:?}"));
            std::process::exit(1);
        }
    }
    let _ = ProcessState::join_thread_pool();
}
