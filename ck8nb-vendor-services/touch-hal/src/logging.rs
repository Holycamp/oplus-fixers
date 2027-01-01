// touch-hal/src/logging.rs
//
// logcat output under the tag the stock touch HAL used ("OplusTouchHal"), so
// this AIDL HAL's lines land in the same place anyone debugging touch gestures
// looks. Logging is opt-in: `persist.sys.touchhal.verbose=1` turns it on;
// stock ships quiet, and a chatty vendor HAL is a battery complaint.
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

static INIT: Once = Once::new();
static VERBOSE: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn __android_log_print(prio: c_int, tag: *const c_char, fmt: *const c_char, ...) -> c_int;
    fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
}

const ANDROID_LOG_INFO: c_int = 4;
const ANDROID_LOG_ERROR: c_int = 6;

#[allow(dead_code)]
pub const TAG: &[u8] = b"OplusTouchHal\0";

#[allow(dead_code)]
const RSBINDER_TAG: &[u8] = b"OplusTouchRsb\0";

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

/// Touch HAL logging is opt-in: stock ships quiet. `persist.sys.touchhal.verbose=1`
/// turns it on, mirroring how the stock HAL gates its own traces. Defaults to
/// off when the property is unset (the old default-on behavior was the bug).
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

/// rsbinder routes parcel/dispatch failures through the `log` facade. Without a
/// logger installed those messages are dropped, so a transaction that fails
/// during unmarshal looks identical to one that never arrived. Forward them to
/// logcat under a distinct tag so they are distinguishable from our own lines.
#[allow(dead_code)]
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

#[allow(dead_code)]
static RSBINDER_LOGGER: RsbinderLogger = RsbinderLogger;

#[allow(dead_code)]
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

#[allow(dead_code)]
pub fn init_rsbinder_logger() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = log::set_logger(&RSBINDER_LOGGER);
        log::set_max_level(log::LevelFilter::Debug);
    });
}

/// Initialize verbose logging flag from system property once at startup.
pub fn init() {
    INIT.call_once(|| {
        let v = matches!(
            get_prop(b"persist.sys.touchhal.verbose\0").as_deref(),
            Some("1") | Some("true") | Some("y") | Some("on")
        );
        VERBOSE.store(v, Ordering::SeqCst);
    });
}

#[allow(dead_code)]
pub type RawPtr = *mut c_void;
