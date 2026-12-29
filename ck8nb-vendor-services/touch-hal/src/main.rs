// IOplusTouch V2 HAL for Transsion tran_touch / FocalTech (Tecno CK8nB).
// Full-Screen AOD Touch + Fast DT2W & Screen-Off Gestures:
// - Declares support for `NODE_SINGLE_TAP` (flag=22, used by ColorOS Full-Screen AOD touch)
//   in addition to `flag=1` (Double-Tap), `flag=2` (Gesture Info), `flag=21` (Gesture Mask), `flag=85`.
// - Full gesture table programmed once at boot; lightweight `al1` + `cc1` + `fp1` poke on AOD entry.
mod bindings;
mod gpu_boost;
mod logging;

use rsbinder::{hub, BinderResult, Interface, ProcessState, Strong};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};

use bindings::{BnOplusTouch, IOplusTouch, IOplusTouchEventCallback, OplusTouchInfo, OplusTouchStatus};

const SERVICE_NAME: &str = "vendor.oplus.hardware.touch.IOplusTouch/default";
const GESTURE_FN: &str = "/proc/gesture_function";
const GESTURE_STATE: &str = "/proc/gesture_state";

const NODE_DOUBLE_TAP: i32 = 1;
const NODE_GESTURE_INFO: i32 = 2;
const NODE_DOUBLE_TAP_INDEP: i32 = 21;
const NODE_SINGLE_TAP: i32 = 22;
const NODE_85: i32 = 85;
const FTS_BUF_FALLBACK: &str = "/sys/devices/platform/soc/11015000.i2c/i2c-0/0-0038/fts_gesture_buf";

fn find_fts_buf_path() -> &'static str {
    static PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        if std::path::Path::new(FTS_BUF_FALLBACK).exists() {
            return FTS_BUF_FALLBACK.to_string();
        }
        if let Ok(entries) = fs::read_dir("/sys/bus/i2c/devices") {
            for e in entries.flatten() {
                let candidate = e.path().join("fts_gesture_buf");
                if candidate.exists() {
                    if let Some(s) = candidate.to_str() {
                        return s.to_string();
                    }
                }
            }
        }
        FTS_BUF_FALLBACK.to_string()
    })
    .as_str()
}

static DT2W: AtomicBool = AtomicBool::new(true);
const DOUBLE_TAP_INFO: &str = "1,0:0,0:0,0:0,0:0,0:0,0:0,0";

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
    let t = read_sysfs_libc(find_fts_buf_path());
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
    static LAST_ARM_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let now = BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let prev = LAST_ARM_MS.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < 500 && DT2W.load(Ordering::Relaxed) {
        return true;
    }
    LAST_ARM_MS.store(now, Ordering::Relaxed);
    DT2W.store(true, Ordering::Relaxed);
    let _ = fs::write(GESTURE_FN, "al1");
    let _ = fs::write(GESTURE_FN, "fp1");
    fs::write(GESTURE_FN, "cc1").is_ok()
}

fn parse_touch_enable(info: &str) -> bool {
    let t = info.trim();
    !(t == "0"
        || t.eq_ignore_ascii_case("false")
        || t.eq_ignore_ascii_case("off")
        || t.eq_ignore_ascii_case("disable"))
}

fn set_dt2w_enabled(enable: bool) -> bool {
    if enable {
        arm_aod_touch_fast()
    } else {
        DT2W.store(false, Ordering::Relaxed);
        let _ = fs::write(GESTURE_FN, "fp1");
        fs::write(GESTURE_FN, "cc0").is_ok()
    }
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
        let v = match flag {
            NODE_DOUBLE_TAP | NODE_DOUBLE_TAP_INDEP | NODE_SINGLE_TAP => {
                if DT2W.load(Ordering::Relaxed) { "1" } else { "0" }.to_string()
            }
            NODE_GESTURE_INFO => gesture_info(),
            _ => String::from("0"),
        };
        Ok(v)
    }

    fn touchWriteNodeFile(&self, _d: i32, flag: i32, info: &str) -> BinderResult<i32> {
        logging::info(&format!("touchWriteNodeFile flag={flag} info={info}"));
        match flag {
            NODE_DOUBLE_TAP | NODE_DOUBLE_TAP_INDEP => {
                Ok(if set_dt2w_enabled(parse_touch_enable(info)) { 0 } else { -1 })
            }
            NODE_SINGLE_TAP => {
                Ok(if arm_aod_touch_fast() { 0 } else { -1 })
            }
            _ => Ok(0),
        }
    }

    fn touchWriteBtInfo(&self, _d: i32, _flag: i32, _info: &str) -> BinderResult<i32> {
        Ok(0)
    }

    fn touchWriteNodeFileOneWay(&self, _d: i32, flag: i32, info: &str) -> BinderResult<()> {
        logging::info(&format!("touchWriteNodeFileOneWay flag={flag} info={info}"));
        match flag {
            NODE_DOUBLE_TAP | NODE_DOUBLE_TAP_INDEP => {
                let _ = set_dt2w_enabled(parse_touch_enable(info));
            }
            NODE_SINGLE_TAP => {
                let _ = arm_aod_touch_fast();
            }
            _ => {}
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
    logging::info(concat!("touch-hal build ", env!("CARGO_PKG_VERSION"), " (max-speed AOD touch)"));
    if let Err(e) = ProcessState::init_default() {
        logging::error(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    init_all_gestures();
    gpu_boost::spawn();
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
