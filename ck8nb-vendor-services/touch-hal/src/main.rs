// IOplusTouch V2 HAL for Transsion tran_touch / FocalTech (Tecno CK8nB).
// Full-Screen AOD Touch + Fast DT2W & Screen-Off Gestures:
// - Declares support for `NODE_SINGLE_TAP` (flag=22, used by ColorOS Full-Screen AOD touch)
//   in addition to `flag=1` (Double-Tap), `flag=2` (Gesture Info), `flag=21` (Gesture Mask), `flag=85`.
// - Full gesture table programmed once at boot; lightweight `al1` + `cc1` + `fp1` poke on AOD entry.
// - Gesture info (`flag=2`) is read straight from the FocalTech `fts_gesture_buf` sysfs node
//   (gesture_direct.rs) instead of racing `/dev/kmsg`.

mod bindings;
mod gesture_direct;
mod logging;

use rsbinder::{hub, BinderResult, Interface, ProcessState, Strong};
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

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

const NO_GESTURE_INFO: &str = "0,540:800,540:800,540:800,540:800,540:800,540:800,0";

static DT2W: AtomicBool = AtomicBool::new(true);
static FTS_BUF_PATH: OnceLock<String> = OnceLock::new();

fn time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Locate the FocalTech gesture buffer sysfs node. Cached: the node path does not
/// change across a boot, so resolving it once is safe.
fn find_fts_buf_path() -> String {
    FTS_BUF_PATH.get_or_init(locate_fts_buf).clone()
}

fn locate_fts_buf() -> String {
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
}

/// Write a sysfs/node value and log the failure instead of swallowing it — a
/// silent node write failure used to leave Full-Screen AOD touch half-armed.
fn write_node(path: &str, value: &str) -> bool {
    match fs::write(path, value) {
        Ok(()) => true,
        Err(e) => {
            logging::error(&format!("write {path}={value} failed: {e}"));
            false
        }
    }
}

fn state() -> String {
    match fs::read_to_string(GESTURE_STATE) {
        Ok(raw) if !raw.is_empty() => raw.trim().replace('\n', " | "),
        _ => String::new(),
    }
}

fn init_all_gestures() {
    for g in GESTURES_OFF {
        let _ = write_node(GESTURE_FN, &format!("{g}0"));
    }
    for g in GESTURES_ON {
        let _ = write_node(GESTURE_FN, &format!("{g}1"));
    }
    logging::info(&format!("init_all_gestures done: [{}]", state()));
}

/// Arm full-screen AOD touch (`al1`) with a 500 ms software debounce.
///
/// Previous implementation captured a `BASE` `Instant` once and never reset it,
/// so the debounce window drifted with uptime and the first call within 500 ms
/// of boot silently skipped arming. Uses a wall-clock timestamp now.
fn arm_aod_touch_fast() -> bool {
    static LAST_ARM_MS: AtomicU64 = AtomicU64::new(0);
    let now = time_ms();
    let prev = LAST_ARM_MS.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < 500 {
        return true; // already armed recently
    }
    LAST_ARM_MS.store(now, Ordering::Relaxed);
    DT2W.store(true, Ordering::Relaxed);
    let _ = write_node(GESTURE_FN, "al1");
    let _ = write_node(GESTURE_FN, "fp1");
    write_node(GESTURE_FN, "cc1")
}

fn parse_touch_enable(info: &str) -> bool {
    let t = info.trim();
    !(t == "0"
        || t.eq_ignore_ascii_case("false")
        || t.eq_ignore_ascii_case("off")
        || t.eq_ignore_ascii_case("disable"))
}

fn disable_aod_touch() -> bool {
    DT2W.store(false, Ordering::Relaxed);
    write_node(GESTURE_FN, "al0")
        && write_node(GESTURE_FN, "fp1")
        && write_node(GESTURE_FN, "cc0")
}

fn set_dt2w_enabled(enable: bool) -> bool {
    if enable {
        arm_aod_touch_fast()
    } else {
        disable_aod_touch()
    }
}

const GESTURES_ON: [&str; 9] = ["al", "cc", "fp", "5e", "3e", "o0", "v0", "w0", "m0"];
const GESTURES_OFF: [&str; 4] = ["e0", "c0", "z0", "s0"];

struct TouchHal;
impl Interface for TouchHal {}

impl IOplusTouch for TouchHal {
    fn initialize(&self) -> BinderResult<OplusTouchStatus> {
        logging::info("initialize");
        Ok(OplusTouchStatus::OK)
    }

    fn isTouchNodeSupport(&self, _d: i32, flag: i32) -> BinderResult<i32> {
        let s = (matches!(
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
                if DT2W.load(Ordering::Relaxed) {
                    "1"
                } else {
                    "0"
                }
                .to_string()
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
                Ok(if set_dt2w_enabled(parse_touch_enable(info)) {
                    0
                } else {
                    -1
                })
            }
            NODE_SINGLE_TAP => {
                if parse_touch_enable(info) {
                    Ok(if arm_aod_touch_fast() { 0 } else { -1 })
                } else {
                    disable_aod_touch();
                    Ok(0)
                }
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
                if parse_touch_enable(info) {
                    let _ = arm_aod_touch_fast();
                } else {
                    let _ = disable_aod_touch();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn touchNotifyClient(&self, _c: i32, _info: &OplusTouchInfo) -> BinderResult<OplusTouchStatus> {
        Ok(OplusTouchStatus::OK)
    }

    fn registerEventCallback(
        &self,
        _cb: &Strong<dyn IOplusTouchEventCallback>,
    ) -> BinderResult<OplusTouchStatus> {
        Ok(OplusTouchStatus::OK)
    }

    fn unregisterEventCallback(
        &self,
        _cb: &Strong<dyn IOplusTouchEventCallback>,
    ) -> BinderResult<OplusTouchStatus> {
        Ok(OplusTouchStatus::OK)
    }
}

/// Gesture info for `flag=2`. Reads the FocalTech gesture buffer directly; on any
/// failure reports "no gesture" (type 0) instead of fabricating a double-tap,
/// which previously made ColorOS believe the screen was double-tapped when it wasn't.
fn gesture_info() -> String {
    gesture_direct::read_flag2_coordinate(&find_fts_buf_path())
        .unwrap_or_else(|| NO_GESTURE_INFO.to_string())
}

fn main() {
    logging::init();
    logging::init_rsbinder_logger();
    logging::info(concat!(
        "touch-hal build ",
        env!("CARGO_PKG_VERSION"),
        " (clean AOD/DT2W, no boost)"
    ));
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
