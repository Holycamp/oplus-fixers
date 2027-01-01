// FaceHAL/src/logging.rs
//
// logcat output under the tag "OplusFaceHal". Logging is opt-in:
// `persist.sys.facehal.verbose=1` turns it on; stock ships quiet so a
// chatty vendor HAL cannot trigger battery complaints.
use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

extern "C" {
    fn __android_log_print(prio: c_int, tag: *const c_char, fmt: *const c_char, ...) -> c_int;
    fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
}

const ANDROID_LOG_INFO: c_int = 4;
const ANDROID_LOG_ERROR: c_int = 6;

static INIT: Once = Once::new();
static VERBOSE: AtomicBool = AtomicBool::new(false);

pub const TAG: &[u8] = b"OplusFaceHal\0";
const RSBINDER_TAG: &[u8] = b"OplusFaceRsb\0";

pub fn get_prop(name: &[u8]) -> Option<String> {
    let mut value = vec![0u8; 92];
    let len = unsafe {
        __system_property_get(
            name.as_ptr() as *const c_char,
            value.as_mut_ptr() as *mut c_char,
        )
    };
    if len <= 0 {
        return None;
    }
    std::str::from_utf8(&value[..len as usize])
        .ok()
        .map(|s| s.to_string())
}

/// Opt-in: `persist.sys.facehal.verbose=1` enables logging; default false.
pub fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

pub fn info(msg: &str) {
    if !verbose() {
        return;
    }
    if let Ok(c) = std::ffi::CString::new(msg) {
        unsafe {
            __android_log_print(
                ANDROID_LOG_INFO,
                TAG.as_ptr() as *const c_char,
                b"%s\0".as_ptr() as *const c_char,
                c.as_ptr(),
            );
        }
    }
}

pub fn error(msg: &str) {
    if let Ok(c) = std::ffi::CString::new(msg) {
        unsafe {
            __android_log_print(
                ANDROID_LOG_ERROR,
                TAG.as_ptr() as *const c_char,
                b"%s\0".as_ptr() as *const c_char,
                c.as_ptr(),
            );
        }
    }
}

/// Plain-function aliases so `camera_ndk.rs` can `use crate::{log_err, log_info}`.
pub fn log_err(msg: &str) {
    error(msg);
}

pub fn log_info(msg: &str) {
    info(msg);
}

/// rsbinder routes parcel/dispatch failures through the `log` facade. Without a
/// logger installed those messages are dropped, so a failed transaction looks
/// identical to one that never arrived. Forward them to logcat under a distinct
/// tag so they are distinguishable from our own lines.
struct RsbinderLogger;

impl log::Log for RsbinderLogger {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        rsbinder_log(&format!("[{}] {}", record.level(), record.args()));
    }

    fn flush(&self) {}
}

static RSBINDER_LOGGER: RsbinderLogger = RsbinderLogger;

fn rsbinder_log(msg: &str) {
    if let Ok(c) = std::ffi::CString::new(msg) {
        unsafe {
            __android_log_print(
                ANDROID_LOG_INFO,
                RSBINDER_TAG.as_ptr() as *const c_char,
                b"%s\0".as_ptr() as *const c_char,
                c.as_ptr(),
            );
        }
    }
}

pub fn init_rsbinder_logger() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = log::set_logger(&RSBINDER_LOGGER);
        log::set_max_level(log::LevelFilter::Debug);
    });
}

/// Initialize verbose flag from system property once at startup.
pub fn init() {
    INIT.call_once(|| {
        let v = matches!(
            get_prop(b"persist.sys.facehal.verbose\0").as_deref(),
            Some("1") | Some("true") | Some("y") | Some("on")
        );
        VERBOSE.store(v, Ordering::SeqCst);
    });
}
