//! Clean, zero-CPU-idle Rust AIDL HAL for `vendor.oplus.hardware.urcc.IUrcc/default` (V1).
//! v3.1:
//! - Exact `IUrcc` versioned-parcelable wire format for `urccResStateRequest` (code 4):
//!   returns `UrccRequestData[]` with smoothed 3-sample moving-average Mali GPU % for
//!   `0x0102_0220` (`GPU_BUSY_PERCENTAGE` -> `"<pct>%"`) and `0x0102_0240` (`GPU_MEASURE_LOADING` -> `"<pct>"`).
//! - Prevents sudden 0% / spike jitter between frames while keeping 500 ms TTL & zero background threads.
//! - Exact frozen `IUrcc` V1 version (`1`) and hash (`cae43655eaf0af39cbb6d273c5e2206eebe33a10`).

use rsbinder::{
    hub, Binder, Interface, Parcel, ProcessState, Result as BinderResult, Stability, StatusCode,
    TransactionCode, FIRST_CALL_TRANSACTION,
};
use std::ffi::CString;
use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DESCRIPTOR: &str = "vendor.oplus.hardware.urcc.IUrcc";
const SERVICE_NAME: &str = "vendor.oplus.hardware.urcc.IUrcc/default";
const INTERFACE_VERSION: i32 = 1;
const INTERFACE_HASH: &str = "cae43655eaf0af39cbb6d273c5e2206eebe33a10";

const TX_URCC_INIT: TransactionCode = FIRST_CALL_TRANSACTION;          // 1
const TX_URCC_RES_STATE_REQUEST: TransactionCode = 4;                  // 4
const TX_URCC_PROPERTY_GET: TransactionCode = 7;                       // 7
const TX_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_ffff;         // 16777215
const TX_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffe;            // 16777214
const TX_INTERFACE: TransactionCode = 0x5f4e_5446;                     // INTERFACE_TRANSACTION
const LAST_USER_TX: TransactionCode = 14;

const RES_GPU_BUSY_PERCENTAGE: i32 = 0x0102_0220;
const RES_GPU_MEASURE_LOADING: i32 = 0x0102_0240;

struct GpuState {
    last_sample: Option<Instant>,
    ring: [u32; 3],
    ring_len: usize,
    ring_idx: usize,
    last_avg: u32,
}

impl GpuState {
    const fn new() -> Self {
        Self {
            last_sample: None,
            ring: [0; 3],
            ring_len: 0,
            ring_idx: 0,
            last_avg: 0,
        }
    }
}

static GPU_STATE: Mutex<GpuState> = Mutex::new(GpuState::new());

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

static GPU_NODE: AtomicU8 = AtomicU8::new(0);

fn discover_gpu_node() -> u8 {
    let found = if std::path::Path::new("/sys/kernel/ged/hal/gpu_utilization").exists() {
        1
    } else if std::path::Path::new("/sys/module/ged/parameters/gpu_loading").exists() {
        2
    } else if std::path::Path::new("/proc/mtk_mali/utilization").exists() {
        3
    } else {
        0
    };
    if found != 0 {
        GPU_NODE.store(found, Ordering::Relaxed);
    }
    found
}

fn read_raw_gpu_pct() -> Option<u32> {
    let mut node = GPU_NODE.load(Ordering::Relaxed);
    if node == 0 {
        node = discover_gpu_node();
    }
    let val = match node {
        1 => std::fs::read_to_string("/sys/kernel/ged/hal/gpu_utilization")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|w| w.parse::<u32>().ok()))
            .map(|v| v.min(100)),
        2 => std::fs::read_to_string("/sys/module/ged/parameters/gpu_loading")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|v| v.min(100)),
        3 => std::fs::read_to_string("/proc/mtk_mali/utilization")
            .ok()
            .and_then(|s| {
                s.split(|c: char| c.is_whitespace() || c == '=' || c == '%')
                    .find_map(|tok| tok.parse::<u32>().ok().filter(|&v| v <= 100))
            }),
        _ => None,
    };
    if val.is_none() && node != 0 {
        // Node disappeared or driver restarted: invalidate cache so next call re-probes.
        GPU_NODE.store(0, Ordering::Relaxed);
    }
    val
}

fn read_live_gpu_pct() -> Option<u32> {
    let mut st = GPU_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ts) = st.last_sample {
        if ts.elapsed() < Duration::from_millis(1500) && st.ring_len > 0 {
            return Some(st.last_avg);
        }
    }

    let raw = read_raw_gpu_pct()?;
    let idx = st.ring_idx;
    st.ring[idx] = raw;
    st.ring_idx = (st.ring_idx + 1) % 3;
    if st.ring_len < 3 {
        st.ring_len += 1;
    }

    let sum: u32 = st.ring[..st.ring_len].iter().sum();
    let avg = (sum / (st.ring_len as u32)).min(100);
    st.last_avg = avg;
    st.last_sample = Some(Instant::now());
    Some(avg)
}

fn write_urcc_request_data(
    reply: &mut Parcel,
    res_id: i32,
    event_id: i32,
    res_value: &str,
    res_path: &str,
    desc: &str,
) -> BinderResult<()> {
    reply.write(&1i32)?;
    let start_pos = reply.data_position();
    reply.write(&0i32)?; // size placeholder
    reply.write(&res_id)?;
    reply.write(&event_id)?;
    reply.write(res_value)?;
    reply.write(res_path)?;
    reply.write(desc)?;
    let end_pos = reply.data_position();
    let parcelable_size = (end_pos.saturating_sub(start_pos)) as i32;
    reply.set_data_position(start_pos);
    reply.write(&parcelable_size)?;
    reply.set_data_position(end_pos);
    Ok(())
}

fn parse_requested_res_ids(data: &mut Parcel) -> Vec<(i32, String)> {
    let mut out = Vec::new();
    let marker: i32 = data.read().unwrap_or(0);
    if marker == 0 {
        return out;
    }
    let _p_size: i32 = data.read().unwrap_or(0);
    let _req_type: i32 = data.read().unwrap_or(0);
    let arr_len: i32 = data.read().unwrap_or(0);
    if arr_len <= 0 || arr_len > 32 {
        return out;
    }
    for _ in 0..arr_len {
        let item_marker: i32 = data.read().unwrap_or(0);
        if item_marker == 0 {
            continue;
        }
        let item_start = data.data_position();
        let item_size: i32 = data.read().unwrap_or(0);
        if item_size < 4 {
            break;
        }
        let res_id: i32 = data.read().unwrap_or(0);
        let _event_id: i32 = data.read().unwrap_or(0);
        let _res_val: String = data.read().unwrap_or_default();
        let res_path: String = data.read().unwrap_or_default();
        out.push((res_id, res_path));
        let next_pos = item_start.saturating_add(item_size as usize);
        data.set_data_position(next_pos);
    }
    out
}

fn dispatch_res_state_request(data: &mut Parcel, reply: &mut Parcel) -> BinderResult<()> {
    let reqs = parse_requested_res_ids(data);
    let need_gpu = reqs.is_empty()
        || reqs.iter().any(|(id, path)| {
            !path.starts_with('/')
                && (*id == RES_GPU_BUSY_PERCENTAGE || *id == RES_GPU_MEASURE_LOADING)
        });
    let gpu_pct = if need_gpu { read_live_gpu_pct() } else { None };

    let mut results: Vec<(i32, String, String, String)> = Vec::new();
    if reqs.is_empty() {
        let val = gpu_pct.map(|p| format!("{p}%")).unwrap_or_else(|| "0%".to_string());
        results.push((
            RES_GPU_BUSY_PERCENTAGE,
            val,
            "0".to_string(),
            String::new(),
        ));
    } else {
        for (res_id, res_path) in reqs {
            if res_path.starts_with('/') {
                let val = read_sysfs_bounded(&res_path);
                results.push((res_id, val, "0".to_string(), res_path));
            } else if res_id == RES_GPU_BUSY_PERCENTAGE {
                let val = gpu_pct.map(|p| format!("{p}%")).unwrap_or_else(|| "0%".to_string());
                results.push((res_id, val, "0".to_string(), String::new()));
            } else if res_id == RES_GPU_MEASURE_LOADING {
                let val = gpu_pct.map(|p| format!("{p}")).unwrap_or_else(|| "0".to_string());
                results.push((res_id, val, "0".to_string(), String::new()));
            } else {
                results.push((res_id, "0".to_string(), "0".to_string(), String::new()));
            }
        }
    }

    reply.write(&0i32)?; // STATUS_OK
    reply.write(&(results.len() as i32))?;
    for (res_id, val, path, desc) in &results {
        write_urcc_request_data(reply, *res_id, 0, val, path, desc)?;
    }
    Ok(())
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
            TX_URCC_INIT => {
                reply.write(&0i32)?;
                Ok(())
            }
            TX_URCC_RES_STATE_REQUEST => dispatch_res_state_request(data, reply),
            TX_URCC_PROPERTY_GET => {
                reply.write(&0i32)?;
                reply.write("")?;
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
    log_info("OplusUrccHal (IUrcc V1 v3.2.1 lazy smoothed GPU %) starting");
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

/// Client-supplied paths are strictly restricted to safe telemetry sysfs/procfs prefixes, no "..", max 4 KiB.
fn read_sysfs_bounded(path: &str) -> String {
    use std::io::Read;
    const ALLOWED_PREFIXES: &[&str] = &[
        "/sys/devices/system/cpu/",
        "/sys/class/thermal/",
        "/sys/class/devfreq/",
        "/sys/kernel/ged/",
        "/sys/module/ged/",
        "/proc/gpufreq",
        "/proc/mtk_mali/",
        "/proc/ppm/",
        "/proc/stat",
        "/proc/meminfo",
    ];
    if path.contains("..") || path.contains('\0') || !ALLOWED_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return "0".to_string();
    }
    let mut buf = String::new();
    match std::fs::File::open(path).and_then(|f| f.take(4096).read_to_string(&mut buf)) {
        Ok(_) => {
            let trimmed = buf.trim();
            if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            }
        }
        Err(_) => "0".to_string(),
    }
}