//! Tracks whether SystemUI's on-screen FOD icon window exists, from the WindowManager lines in the
//! main log ("Window{.. OnScreenFingerprintIcon} state from .. to HAS_DRAWN" / "to NO_SURFACE").
//! liblog's reader API is resolved with dlsym so a missing symbol or an SELinux denial just leaves
//! the state UNKNOWN and the HAL falls back to its timer gate; it can never stop the HAL starting.

use std::ffi::CString;
use std::sync::atomic::{AtomicU8, Ordering};

pub const UNKNOWN: u8 = 0;
pub const HIDDEN: u8 = 1;
pub const SHOWN: u8 = 2;
static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);

pub fn state() -> u8 {
    STATE.load(Ordering::SeqCst)
}

type AllocFn = unsafe extern "C" fn(libc::c_int, libc::c_uint, libc::pid_t) -> *mut libc::c_void;
type OpenFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> *mut libc::c_void;
type ReadFn = unsafe extern "C" fn(*mut libc::c_void, *mut u8) -> libc::c_int;

unsafe fn sym<T: Copy>(name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    let p = libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr());
    if p.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy::<*mut libc::c_void, T>(&p))
    }
}

fn parse(buf: &[u8], n: usize) {
    if n < 6 || buf.len() < 6 {
        return;
    }
    let hdr = u16::from_le_bytes([buf[2], buf[3]]) as usize;
    let len = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let end = (hdr + len).min(buf.len());
    if hdr >= end {
        return;
    }
    let payload = &buf[hdr..end];
    // priority byte, tag\0, message\0
    let Some(tag_end) = payload.iter().skip(1).position(|&b| b == 0) else { return };
    let tag = &payload[1..1 + tag_end];
    if tag != b"WindowManager" {
        return;
    }
    let msg = String::from_utf8_lossy(&payload[2 + tag_end..]);
    // "OnScreenFingerprintIcon}" (closing brace) excludes OnScreenFingerprintPressedIcon.
    if !msg.contains("OnScreenFingerprintIcon} state from") {
        return;
    }
    let new = if msg.contains(" to HAS_DRAWN") {
        SHOWN
    } else if msg.contains(" to NO_SURFACE") {
        HIDDEN
    } else {
        return;
    };
    if STATE.swap(new, Ordering::SeqCst) != new {
        crate::logging::info(if new == SHOWN { "fod icon shown" } else { "fod icon hidden" });
    }
}

pub fn run() {
    unsafe {
        let (Some(alloc), Some(open), Some(read)) = (
            sym::<AllocFn>("android_logger_list_alloc"),
            sym::<OpenFn>("android_logger_open"),
            sym::<ReadFn>("android_logger_list_read"),
        ) else {
            crate::logging::info("icon watch: liblog reader symbols missing, timer gate only");
            return;
        };
        // mode 0 = blocking read; tail 0 = whole buffer so the current state is known at start.
        let list = alloc(0, 0, 0);
        if list.is_null() || open(list, 0).is_null() {
            crate::logging::info("icon watch: cannot open main log (SELinux?), timer gate only");
            return;
        }
        let mut buf = vec![0u8; 5200];
        loop {
            let n = read(list, buf.as_mut_ptr());
            if n <= 0 {
                crate::logging::info(&format!("icon watch: read ended ({n}), timer gate only"));
                return;
            }
            parse(&buf, n as usize);
        }
    }
}
