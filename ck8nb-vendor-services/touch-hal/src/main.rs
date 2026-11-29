// IOplusTouch V2 HAL for Transsion tran_touch / FocalTech (Tecno CK8nB).
// Full-Screen AOD Touch + Fast DT2W & Screen-Off/AOD Drawing Gestures (O, V, M, W):
// - Reads software-recognized Full-Screen AOD gestures from `/dev/ck8nb_aod_gesture` (written by dpf-hal)
//   before falling back to hardware `fts_gesture_buf` (used on normal black-screen off).
// - Zero background threads, zero idle CPU.
mod bindings;
mod logging;

use rsbinder::{hub, BinderResult, Interface, ProcessState, Strong};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bindings::{BnOplusTouch, IOplusTouch, IOplusTouchEventCallback, OplusTouchInfo, OplusTouchStatus};

const SERVICE_NAME: &str = "vendor.oplus.hardware.touch.IOplusTouch/default";
const GESTURE_FN: &str = "/proc/gesture_function";
const GESTURE_STATE: &str = "/proc/gesture_state";
const AOD_GESTURE_PATH: &str = "/dev/ck8nb_aod_gesture";

const NODE_DOUBLE_TAP: i32 = 1;
const NODE_GESTURE_INFO: i32 = 2;
const NODE_DOUBLE_TAP_INDEP: i32 = 21;
const NODE_SINGLE_TAP: i32 = 22;
const NODE_85: i32 = 85;
const FTS_BUF: &str = "/sys/devices/platform/soc/11015000.i2c/i2c-0/0-0038/fts_gesture_buf";

static DT2W: AtomicBool = AtomicBool::new(true);
const DOUBLE_TAP_INFO: &str = "1,0:0,0:0,0:0,0:0,0:0,0:0,0";

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_aod_soft_gesture() -> Option<String> {
    let raw = fs::read_to_string(AOD_GESTURE_PATH).ok()?;
    let _ = fs::remove_file(AOD_GESTURE_PATH);
    let (ts_str, payload) = raw.trim().split_once('|')?;
    let ts: u64 = ts_str.parse().ok()?;
    if unix_ms().saturating_sub(ts) <= 2500 && !payload.is_empty() {
        return Some(payload.to_string());
    }
    None
}

fn gesture_type(code: u32) -> Option<u32> {
    match code {
        0xcc | 0x24 => Some(1),               // Double-Tap
        0x76 | 0x54 => Some(2),               // V -> UpVee (Flashlight)
        0x5e | 0x55 => Some(3),               // Λ / ^ -> DownVee
        0x3c => Some(4),                      // <
        0x3e => Some(5),                      // >
        0x6f | 0x30 | 0x63 | 0x34 => Some(6), // O (and open-circle C) -> Circle (Camera)
        0x22 | 0x7c => Some(7),               // ||
        0x6d | 0x32 => Some(12),              // M
        0x77 | 0x31 => Some(13),              // W
        _ => None,
    }
}

fn read_sysfs_libc(path: &str) -> String {
    use std::ffi::CString;
    let Ok(c) = CString::new(path) else { return String::new() };
    unsafe {
        let fd = libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return String::new();
        }
        let mut buf = vec![0u8; 4096];
        let n = libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
        libc::close(fd);
        if n <= 0 {
            return String::new();
        }
        let n = (n as usize).min(buf.len());
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

fn parse_points_from_text(t: &str) -> (String, i32) {
    let mut pts: Vec<(i32, i32)> = Vec::new();
    for part in t.split('(').skip(1) {
        if let Some(inner) = part.split(')').next() {
            let mut it = inner.split(',');
            if let (Some(x), Some(y)) = (it.next(), it.next()) {
                if let (Ok(x), Ok(y)) = (x.trim().parse(), y.trim().parse()) {
                    pts.push((x, y));
                }
            }
        }
    }
    if pts.is_empty() {
        return ("540:800,540:800,340:1000,540:1200,740:1000,540:800".to_string(), 1);
    }
    let n = pts.len();
    let sample: Vec<String> = (0..6)
        .map(|i| {
            let (x, y) = pts[(i * (n - 1)) / 5];
            format!("{x}:{y}")
        })
        .collect();
    let mut area: i64 = 0;
    for i in 0..n {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % n];
        area += x1 as i64 * y2 as i64 - x2 as i64 * y1 as i64;
    }
    (sample.join(","), if area >= 0 { 1 } else { 0 })
}

fn read_direct_fts_gesture() -> Option<String> {
    let t = read_sysfs_libc(FTS_BUF);
    for line in t.lines() {
        if let Some(val) = line.trim().strip_prefix("Gesture ID:") {
            let v = val.trim();
            let raw = if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                v.parse::<u32>().ok()?
            };
            let Some(mapped) = gesture_type(raw) else {
                return None;
            };
            if mapped == 1 {
                return Some(DOUBLE_TAP_INFO.to_string());
            }
            let (pts, cw) = parse_points_from_text(&t);
            return Some(format!("{mapped},{pts},{cw}"));
        }
    }
    None
}

fn gesture_info() -> String {
    if let Some(aod_g) = read_aod_soft_gesture() {
        return aod_g;
    }
    if let Some(direct) = read_direct_fts_gesture() {
        return direct;
    }
    DOUBLE_TAP_INFO.to_string()
}

const GESTURES_ON: [&str; 9] = ["al", "cc", "fp", "5e", "3e", "o0", "v0", "w0", "m0"];
const GESTURES_OFF: [&str; 4] = ["e0", "c0", "z0", "s0"];

fn state() -> String {
    let raw = read_sysfs_libc(GESTURE_STATE);
    if raw.is_empty() {
        String::new()
    } else {
        raw.trim().replace('\n', " | ")
    }
}

fn init_all_gestures() {
    for g in GESTURES_OFF {
        let _ = fs::write(GESTURE_FN, format!("{g}0"));
    }
    for g in GESTURES_ON {
        let _ = fs::write(GESTURE_FN, format!("{g}1"));
    }
    logging::info(&format!("init_all_gestures done: [{}]", state()));
}

fn arm_aod_touch_fast() -> bool {
    DT2W.store(true, Ordering::Relaxed);
    let _ = fs::write(GESTURE_FN, "al1");
    let _ = fs::write(GESTURE_FN, "fp1");
    fs::write(GESTURE_FN, "cc1").is_ok()
}

struct TouchHal;
impl Interface for TouchHal {}

impl IOplusTouch for TouchHal {
    fn initialize(&self) -> BinderResult<OplusTouchStatus> {
        logging::info("initialize");
        Ok(OplusTouchStatus::OK)
    }

    fn isTouchNodeSupport(&self, d: i32, flag: i32) -> BinderResult<i32> {
        let s = (d == 0
            && matches!(
                flag,
                NODE_DOUBLE_TAP
                    | NODE_GESTURE_INFO
                    | NODE_DOUBLE_TAP_INDEP
                    | NODE_SINGLE_TAP
                    | NODE_85
            )) as i32;
        Ok(s)
    }

    fn touchReadNodeFile(&self, _d: i32, flag: i32) -> BinderResult<String> {
        let out = match flag {
            NODE_DOUBLE_TAP | NODE_DOUBLE_TAP_INDEP | NODE_SINGLE_TAP => {
                if DT2W.load(Ordering::Relaxed) { "1".to_string() } else { "0".to_string() }
            }
            NODE_GESTURE_INFO => gesture_info(),
            NODE_85 => "0".to_string(),
            _ => String::new(),
        };
        Ok(out)
    }

    fn touchWriteNodeFile(&self, _d: i32, flag: i32, info: &str) -> BinderResult<i32> {
        let ok = match flag {
            NODE_DOUBLE_TAP | NODE_DOUBLE_TAP_INDEP | NODE_SINGLE_TAP => {
                let on = info.trim() != "0";
                DT2W.store(on, Ordering::Relaxed);
                if on { arm_aod_touch_fast() } else { true }
            }
            _ => true,
        };
        Ok(if ok { 0 } else { -1 })
    }

    fn touchReadNodeFileOneWay(&self, _d: i32, _flag: i32) -> BinderResult<()> {
        Ok(())
    }

    fn touchWriteBtInfo(&self, _d: i32, _flag: i32, _info: &str) -> BinderResult<i32> {
        Ok(0)
    }

    fn touchWriteNodeFileOneWay(&self, _d: i32, flag: i32, _info: &str) -> BinderResult<()> {
        if matches!(flag, NODE_DOUBLE_TAP | NODE_DOUBLE_TAP_INDEP | NODE_SINGLE_TAP) {
            let _ = arm_aod_touch_fast();
        }
        Ok(())
    }

    fn touchNotifyClient(&self, _c: i32, _info: &OplusTouchInfo) -> BinderResult<OplusTouchStatus> {
        Ok(OplusTouchStatus::OK)
    }

    fn registerEventCallback(&self, _cb: &Strong<dyn IOplusTouchEventCallback>) -> BinderResult<OplusTouchStatus> {
        Ok(OplusTouchStatus::OK)
    }

    fn unregisterEventCallback(&self, _cb: &Strong<dyn IOplusTouchEventCallback>) -> BinderResult<OplusTouchStatus> {
        Ok(OplusTouchStatus::OK)
    }
}

fn main() {
    logging::init();
    logging::init_rsbinder_logger();
    logging::info(concat!("touch-hal build ", env!("CARGO_PKG_VERSION"), " (AOD gestures + max-speed touch)"));
    if let Err(e) = ProcessState::init_default() {
        logging::error(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    init_all_gestures();
    ProcessState::start_thread_pool();
    let binder = BnOplusTouch::new_binder(TouchHal);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => logging::info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            logging::error(&format!("register failed: {e:?}"));
            std::process::exit(1);
        }
    }
    let _ = ProcessState::join_thread_pool();
}
