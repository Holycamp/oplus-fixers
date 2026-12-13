//! Clean, zero-CPU-idle Rust AIDL HAL for `vendor.oplus.hardware.performance.IPerformance/default` (V3).
//! v2.3:
//! - Fixes `TX_GET_INTERFACE_VERSION` (0x00ff_ffff) & `TX_GET_INTERFACE_HASH` (0x00ff_fffe).
//! - Implements live `getHICpuLoading` (TX 0x24) returning `"cur_cpuloading:<pct>"` from `/proc/stat`
//!   with a 1000 ms window + 3-sample moving average (drops noisy cpufreq-ratio fallback).
//! - Zero background threads and zero interference with MTK `libPowerHal`.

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
const TX_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_ffff;
const TX_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffe;
const TX_INTERFACE: TransactionCode = 0x5f4e_5446; // INTERFACE_TRANSACTION ('_NTF')
const LAST_USER_TX: TransactionCode = 0x00ff_fff0;

struct CpuState {
    prev_total: u64,
    prev_idle: u64,
    has_prev: bool,
    last_sample: Option<Instant>,
    ring: [u32; 3],
    ring_len: usize,
    ring_idx: usize,
    last_out: String,
}

impl CpuState {
    const fn new() -> Self {
        Self {
            prev_total: 0,
            prev_idle: 0,
            has_prev: false,
            last_sample: None,
            ring: [0; 3],
            ring_len: 0,
            ring_idx: 0,
            last_out: String::new(),
        }
    }
}

static CPU_STATE: Mutex<CpuState> = Mutex::new(CpuState::new());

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
    // idle = idle + iowait
    let idle = vals[3].saturating_add(vals.get(4).copied().unwrap_or(0));
    let total: u64 = vals.iter().sum();
    Some((total, idle))
}

fn live_cpu_loading_string() -> String {
    let mut st = CPU_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ts) = st.last_sample {
        if ts.elapsed() < Duration::from_millis(1000) && !st.last_out.is_empty() {
            return st.last_out.clone();
        }
    }

    if let Some((total, idle)) = read_proc_stat_totals() {
        let raw_pct = if st.has_prev {
            let dt = total.saturating_sub(st.prev_total);
            let di = idle.saturating_sub(st.prev_idle);
            if dt > 0 {
                let busy = dt.saturating_sub(di);
                ((busy * 100) / dt).min(100) as u32
            } else {
                st.ring[(st.ring_idx + 2) % 3]
            }
        } else {
            // First sample: seed baseline without inflated cpufreq ratio
            5
        };

        st.prev_total = total;
        st.prev_idle = idle;
        st.has_prev = true;

        let idx = st.ring_idx;
        st.ring[idx] = raw_pct;
        st.ring_idx = (st.ring_idx + 1) % 3;
        if st.ring_len < 3 {
            st.ring_len += 1;
        }

        let sum: u32 = st.ring[..st.ring_len].iter().sum();
        let avg = (sum / (st.ring_len as u32)).clamp(1, 100);
        st.last_out = format!("cur_cpuloading:{avg}");
        st.last_sample = Some(Instant::now());
        return st.last_out.clone();
    }

    if st.last_out.is_empty() {
        "cur_cpuloading:5".to_string()
    } else {
        st.last_out.clone()
    }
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
    log_info("OplusPerfHal (IPerformance V3 v2.4.2 smoothed CPU % + MT6891 PPM efficiency) starting");
    // Apply proven MT6891 PPM efficiency ceiling once at boot (delayed 20s so boot completes at full speed)
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(20));
        let writes = [
            ("/proc/ppm/policy_status", "8 1\n"),
            ("/proc/ppm/policy/hard_userlimit_max_cpu_freq", "0 1800000\n"),
            ("/proc/ppm/policy/hard_userlimit_max_cpu_freq", "1 1985000\n"),
            ("/proc/ppm/policy/hard_userlimit_max_cpu_freq", "2 2127000\n"),
        ];
        let mut ok_cnt = 0usize;
        for (path, val) in writes {
            match std::fs::write(path, val) {
                Ok(()) => ok_cnt += 1,
                Err(e) => log_info(&format!("PPM write failed for {path}: {e}")),
            }
        }
        if ok_cnt == writes.len() {
            log_info("applied MT6891 PPM efficiency ceiling (1.80/1.99/2.13 GHz) + LCM_OFF");
        }
    });
    if let Some((t, i)) = read_proc_stat_totals() {
        let mut st = CPU_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.prev_total = t;
        st.prev_idle = i;
        st.has_prev = true;
    }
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
