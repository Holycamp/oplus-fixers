// CK8nB Instant FOD/SOFOD + Full-Screen AOD DT2W & Drawing Gestures (O/V/M/W) HAL
// Target: Tecno Camon 20s Pro 5G (MT6891 / NT37703 / Goodix optical UDFPS / FocalTech mtk-tpd).
// Key Fixes from Live Device `dmesg` Analysis:
//   1. Fixes SOFOD 928ms hang: NEVER fires premature HBM during `panel_doze_disable begin..end`
//      (which previously set LIT=true before panel_doze_disable finished and dropped the real HBM!).
//      Instead, wakes cleanly and forces HBM + 2ms/16ms FULL_HBM_SET the exact millisecond
//      `panel_doze_disable end` / `lcm_prepare end` completes.
//   2. Fixes Screen-On FOD misses alongside Xia `OPlus-Brightness-Adaptor v7@1.2`:
//      Always responds to `EV_KEY 195` (`fod finger down`) without waiting on an `IDisplayPanelFeature`
//      `id=22/28` arm window (since Xia owns `IDisplayPanelFeature/default` when co-installed).
//   3. Strictly zero idle CPU & full deep sleep (instant-release `/dev/cpu_dma_latency`, max 220ms).
//   4. Full-Screen AOD DT2W + O/V/M/W software gesture recognizer (active ONLY while `IN_DOZE == true`).
mod bindings;
mod fod_wake;
mod gfpatch;
mod logging;

use bindings::{BnDisplayPanelFeature, IDisplayPanelFeature};
use rsbinder::{hub, BinderResult, Interface, ProcessState, StatusCode};
use std::ffi::CString;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const HBM_NODE: &str = "/sys/kernel/tran_display/lcm_hbm_state";
const AOD_GESTURE_PATH: &str = "/dev/ck8nb_aod_gesture";
const FOD_WAKE_TS_PATH: &str = "/dev/ck8nb_fod_wake_ts";
const XIA_BRIGHTNESS_BIN: &str = "/vendor/bin/hw/vendor.xia.display.adaptor-V7@1.2-service";
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const KEY_FOD_TRAN: u16 = 195;   // 0x00c3 FocalTech FOD down/up
const BTN_TOUCH: u16 = 0x14a;    // 330 standard touch down/up
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;

#[repr(C)]
struct InputEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    ev_type: u16,
    code: u16,
    value: i32,
}

static UEVENT_FD: AtomicI32 = AtomicI32::new(-1);
static HBM_FD: AtomicI32 = AtomicI32::new(-1);

fn init_fast_fds() {
    unsafe {
        let ufd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 15);
        if ufd >= 0 {
            UEVENT_FD.store(ufd, Ordering::SeqCst);
        }
        if let Ok(c) = CString::new(HBM_NODE) {
            let hfd = libc::open(c.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if hfd >= 0 {
                HBM_FD.store(hfd, Ordering::SeqCst);
            }
        }
    }
}

static BOOST_STOP: AtomicBool = AtomicBool::new(false);

fn stop_cpu_boost() {
    BOOST_STOP.store(true, Ordering::SeqCst);
}

const BOOST_POLICIES: [&str; 2] = [
    "/sys/devices/system/cpu/cpufreq/policy4",
    "/sys/devices/system/cpu/cpufreq/policy7",
];

fn set_big_cores_boost(enable: bool, saved: &[(String, String, String)]) {
    for (min_path, orig_min, max_freq) in saved {
        let val = if enable { max_freq.as_str() } else { orig_min.as_str() };
        let _ = std::fs::write(min_path, val);
    }
}

fn saved_policy_freqs() -> &'static Vec<(String, String, String)> {
    static FREQS: std::sync::OnceLock<Vec<(String, String, String)>> = std::sync::OnceLock::new();
    FREQS.get_or_init(|| {
        let mut out = Vec::new();
        for dir in BOOST_POLICIES {
            let min_path = format!("{dir}/scaling_min_freq");
            let hw_min_path = format!("{dir}/cpuinfo_min_freq");
            let max_path = format!("{dir}/cpuinfo_max_freq");
            if let (Ok(orig_min), Ok(max_freq)) =
                (std::fs::read_to_string(&hw_min_path), std::fs::read_to_string(&max_path))
            {
                let orig = orig_min.trim().to_string();
                let maxf = max_freq.trim().to_string();
                if !orig.is_empty() && !maxf.is_empty() {
                    out.push((min_path, orig, maxf));
                }
            }
        }
        out
    })
}

fn boost_cpu_for_fod() {
    static BOOST_ACTIVE: AtomicBool = AtomicBool::new(false);
    BOOST_STOP.store(false, Ordering::SeqCst);
    if BOOST_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let freqs = saved_policy_freqs();
        set_big_cores_boost(true, freqs);
        unsafe {
            let fd = libc::open(
                b"/dev/cpu_dma_latency\0".as_ptr() as *const libc::c_char,
                libc::O_WRONLY | libc::O_CLOEXEC,
            );
            if fd >= 0 {
                let zero: i32 = 0;
                let _ = libc::write(fd, &zero as *const i32 as *const libc::c_void, 4);
            }
            // Hold turbo ONLY during active FOD unlock (max 280ms, releases early on finger-up)
            for _ in 0..28 {
                if BOOST_STOP.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if fd >= 0 {
                libc::close(fd);
            }
        }
        set_big_cores_boost(false, freqs);
        BOOST_ACTIVE.store(false, Ordering::SeqCst);
    });
}

fn hbm(on: bool) -> bool {
    let b: &[u8] = if on { b"1" } else { b"0" };
    let fd = HBM_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let r = unsafe { libc::pwrite(fd, b.as_ptr() as *const libc::c_void, 1, 0) };
        if r == 1 {
            return true;
        }
    }
    std::fs::write(HBM_NODE, b).is_ok()
}

static SCREEN_OFF: AtomicBool = AtomicBool::new(false);
static IN_DOZE: AtomicBool = AtomicBool::new(false);
static DOZE_DISABLING: AtomicBool = AtomicBool::new(false);
static LAST_LCM_PREPARE_MS: AtomicU64 = AtomicU64::new(0);
static DOWN: AtomicBool = AtomicBool::new(false);
static LIT: AtomicBool = AtomicBool::new(false);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);
static RETRY_PENDING: AtomicBool = AtomicBool::new(false);
static LAST_WAKE_MS: AtomicU64 = AtomicU64::new(0);
static KEYGUARD_UNLOCKED: AtomicBool = AtomicBool::new(false);
static IN_APP_FP: AtomicBool = AtomicBool::new(false);
static LOGDR_ACTIVE: AtomicBool = AtomicBool::new(false);
static TOO_FAST_RETRIES: AtomicU8 = AtomicU8::new(0);
static SYNTH_REINJECT: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const SERVICE_NAME: &str = "vendor.oplus.hardware.displaypanelfeature.IDisplayPanelFeature/default";

struct Dpf;
impl Interface for Dpf {}

impl IDisplayPanelFeature for Dpf {
    fn getDisplayPanelFeatureValue(&self, id: i32, values: &mut Vec<i32>) -> BinderResult<i32> {
        if matches!(id, 22 | 23 | 28 | 179 | 211) {
            return Err(StatusCode::UnknownTransaction.into());
        }
        let reply = match id {
            217 => 15,
            193 => 1,
            _ => 0,
        };
        if values.is_empty() {
            values.push(reply);
        } else {
            for v in values.iter_mut() {
                *v = 0;
            }
            values[0] = reply;
        }
        Ok(0)
    }

    fn setDisplayPanelFeatureValue(&self, id: i32, values: &[i32]) -> BinderResult<i32> {
        let v0 = values.first().copied().unwrap_or(0);
        match id {
            22 | 23 => {
                if v0 != 0 {
                    if DOWN.load(Ordering::SeqCst)
                        && !SCREEN_OFF.load(Ordering::SeqCst)
                        && !IN_DOZE.load(Ordering::SeqCst)
                        && !DOZE_DISABLING.load(Ordering::SeqCst)
                    {
                        trigger_hbm_now();
                    }
                } else {
                    stop_cpu_boost();
                }
                return Err(StatusCode::UnknownTransaction.into());
            }
            28 => {
                if v0 != 0
                    && !SCREEN_OFF.load(Ordering::SeqCst)
                    && !IN_DOZE.load(Ordering::SeqCst)
                    && !DOZE_DISABLING.load(Ordering::SeqCst)
                {
                    DOWN.store(true, Ordering::SeqCst);
                    boost_cpu_for_fod();
                    trigger_hbm_now();
                }
                return Err(StatusCode::UnknownTransaction.into());
            }
            179 | 211 => {
                return Err(StatusCode::UnknownTransaction.into());
            }
            _ => {}
        }
        Ok(0)
    }

    fn getDisplayPanelInfo(&self, _id: i32, info: &mut Vec<String>) -> BinderResult<i32> {
        info.clear();
        Ok(0)
    }
}

fn send_full_hbm_uevent() {
    unsafe {
        let mut fd = UEVENT_FD.load(Ordering::Relaxed);
        let temp = fd < 0;
        if temp {
            fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 15);
            if fd < 0 {
                return;
            }
        }
        let mut addr: libc::sockaddr_nl = std::mem::zeroed();
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_pid = 0;
        addr.nl_groups = 1;
        let msg: &[u8] = b"change@/devices/virtual/ck8nb/hbm\0ACTION=change\0DEVPATH=/devices/virtual/ck8nb/hbm\0SUBSYSTEM=ck8nb\0TRAN_FULL_HBM_EVENT=FULL_HBM_SET\0";
        let _ = libc::sendto(
            fd,
            msg.as_ptr() as *const libc::c_void,
            msg.len(),
            0,
            &addr as *const libc::sockaddr_nl as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_nl>() as u32,
        );
        if temp {
            libc::close(fd);
        }
    }
}

fn announce_hbm_direct() {
    std::thread::spawn(|| {
        // 4, 22, 55ms for instant Screen-On / Fullscreen AOD;
        // 120, 200, 280ms catch cold wake on No AOD / Normal AOD / Seamless AOD once Keyguard starts GF_HAL.
        // Stops immediately the moment finger lifts or unlocks (DOWN == false).
        for delay in [4u64, 18, 33, 65, 80, 100, 150, 200] {
            std::thread::sleep(std::time::Duration::from_millis(delay));
            if DOWN.load(Ordering::SeqCst) && LIT.load(Ordering::SeqCst) {
                send_full_hbm_uevent();
            } else {
                break;
            }
        }
    });
}

#[inline]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[inline]
fn trigger_hbm_now() {
    if DOZE_DISABLING.load(Ordering::SeqCst) {
        return;
    }
    if DOWN.load(Ordering::SeqCst) && !LIT.swap(true, Ordering::SeqCst) {
        if hbm(true) {
            announce_hbm_direct();
        } else {
            LIT.store(false, Ordering::SeqCst);
        }
    }
}

/// Forces HBM ON + fresh `FULL_HBM_SET` uevents unconditionally once `panel_doze_disable end` completes.
#[inline]
fn force_hbm_after_wake() {
    if DOWN.load(Ordering::SeqCst) {
        LIT.store(false, Ordering::SeqCst);
        trigger_hbm_now();
    }
}

/// Wakes panel from DOZE/sleep cleanly without spamming `lcm_hbm_state` while the DRM driver is waking.
/// `panel_doze_disable end` / `lcm_prepare end` in `fod_watch()` triggers HBM the instant wake completes;
/// the 160ms fallback only fires if a kernel event was missed.
fn mark_fod_wake_ts() {
    let ts = unix_ms().to_string();
    if std::fs::write(FOD_WAKE_TS_PATH, ts.as_bytes()).is_ok() {
        unsafe {
            let _ = libc::chmod(
                b"/dev/ck8nb_fod_wake_ts\0".as_ptr() as *const libc::c_char,
                0o666,
            );
        }
    }
}

fn start_panel_wake() {
    if !WAKE_PENDING.swap(true, Ordering::SeqCst) {
        LAST_WAKE_MS.store(now_ms(), Ordering::SeqCst);
        mark_fod_wake_ts();
        std::thread::spawn(|| {
            fod_wake::inject_wakeup();
            std::thread::sleep(std::time::Duration::from_millis(160));
            if WAKE_PENDING.swap(false, Ordering::SeqCst) && DOWN.load(Ordering::SeqCst) {
                DOZE_DISABLING.store(false, Ordering::SeqCst);
                IN_DOZE.store(false, Ordering::SeqCst);
                SCREEN_OFF.store(false, Ordering::SeqCst);
                force_hbm_after_wake();
            }
        });
    }
}

fn handle_fod_down() {
    if SCREEN_OFF.load(Ordering::SeqCst) || IN_DOZE.load(Ordering::SeqCst) {
        KEYGUARD_UNLOCKED.store(false, Ordering::SeqCst);
        boost_cpu_for_fod();
        DOWN.store(true, Ordering::SeqCst);
        start_panel_wake();
    } else if WAKE_PENDING.load(Ordering::SeqCst) || DOZE_DISABLING.load(Ordering::SeqCst) {
        boost_cpu_for_fod();
        DOWN.store(true, Ordering::SeqCst);
    } else {
        // Screen is awake: allow FOD HBM whenever Goodix HAL is armed (Lockscreen, BiometricPrompt, or Enrollment)
        // OR keyguard is locked. Only block when actually unlocked on Home Screen/apps with no FP client active.
        if LOGDR_ACTIVE.load(Ordering::Relaxed)
            && KEYGUARD_UNLOCKED.load(Ordering::SeqCst)
            && !IN_APP_FP.load(Ordering::SeqCst)
        {
            return;
        }
        boost_cpu_for_fod();
        DOWN.store(true, Ordering::SeqCst);
        trigger_hbm_now();
    }
}

fn handle_fod_up() {
    DOWN.store(false, Ordering::SeqCst);
    WAKE_PENDING.store(false, Ordering::SeqCst);
    TOO_FAST_RETRIES.store(0, Ordering::SeqCst);
    stop_cpu_boost();
    if LIT.swap(false, Ordering::SeqCst) {
        let _ = hbm(false);
    }
}

/// Sends a clean `0 -> 1` pulse of `EV_KEY 195 (KEY_FOD_TRAN)` into `mtk-tpd` (`/dev/input/event3`)
/// when FocalTech's wake mode-switch triggers a spurious `GF_ERROR_TOO_FAST` while the finger is still down.
fn reinject_fod_down_into_tpd() {
    let path = find_touch_evdev();
    let Ok(cpath) = CString::new(path.as_str()) else { return };
    SYNTH_REINJECT.store(true, Ordering::SeqCst);
    unsafe {
        let fd = libc::open(cpath.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd >= 0 {
            let up_evs = [
                InputEvent { tv_sec: 0, tv_usec: 0, ev_type: EV_KEY, code: KEY_FOD_TRAN, value: 0 },
                InputEvent { tv_sec: 0, tv_usec: 0, ev_type: EV_SYN, code: 0, value: 0 },
            ];
            let up_bytes = std::slice::from_raw_parts(
                up_evs.as_ptr() as *const u8,
                std::mem::size_of_val(&up_evs),
            );
            let _ = libc::write(fd, up_bytes.as_ptr() as *const libc::c_void, up_bytes.len());
            std::thread::sleep(std::time::Duration::from_millis(8));
            if DOWN.load(Ordering::SeqCst) {
                let dn_evs = [
                    InputEvent { tv_sec: 0, tv_usec: 0, ev_type: EV_KEY, code: KEY_FOD_TRAN, value: 1 },
                    InputEvent { tv_sec: 0, tv_usec: 0, ev_type: EV_SYN, code: 0, value: 0 },
                ];
                let dn_bytes = std::slice::from_raw_parts(
                    dn_evs.as_ptr() as *const u8,
                    std::mem::size_of_val(&dn_evs),
                );
                let _ = libc::write(fd, dn_bytes.as_ptr() as *const libc::c_void, dn_bytes.len());
            }
            libc::close(fd);
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(12));
    SYNTH_REINJECT.store(false, Ordering::SeqCst);
}

/// Lightweight geometric recognizer for Full-Screen AOD drawing gestures (O, V, M, W).
/// Only runs on finger-up when `IN_DOZE == true` and stroke span >= 170px.
fn recognize_aod_gesture(pts: &[(i32, i32)]) -> Option<u32> {
    if pts.len() < 8 {
        return None;
    }
    let (mut min_x, mut max_x) = (pts[0].0, pts[0].0);
    let (mut min_y, mut max_y) = (pts[0].1, pts[0].1);
    for &(x, y) in pts {
        if x < min_x { min_x = x; }
        if x > max_x { max_x = x; }
        if y < min_y { min_y = y; }
        if y > max_y { max_y = y; }
    }
    let w = (max_x - min_x) as f32;
    let h = (max_y - min_y) as f32;
    let span = w.max(h);
    if span < 170.0 {
        return None;
    }

    let mut path_len: f32 = 0.0;
    let mut angle_sum: f32 = 0.0;
    let mut prev_ang: Option<f32> = None;
    for i in 1..pts.len() {
        let dx = (pts[i].0 - pts[i - 1].0) as f32;
        let dy = (pts[i].1 - pts[i - 1].1) as f32;
        let seg = (dx * dx + dy * dy).sqrt();
        path_len += seg;
        if seg >= 18.0 {
            let ang = dy.atan2(dx);
            if let Some(pa) = prev_ang {
                let mut diff = ang - pa;
                while diff > std::f32::consts::PI { diff -= 2.0 * std::f32::consts::PI; }
                while diff < -std::f32::consts::PI { diff += 2.0 * std::f32::consts::PI; }
                angle_sum += diff;
            }
            prev_ang = Some(ang);
        }
    }
    let first = pts[0];
    let last = pts[pts.len() - 1];
    let close_dist = (((last.0 - first.0) as f32).powi(2) + ((last.1 - first.1) as f32).powi(2)).sqrt();
    if w >= 140.0 && h >= 140.0 && close_dist < span * 0.62 && path_len > span * 2.1 && angle_sum.abs() >= 3.8 {
        return Some(6); // O -> Circle (Camera)
    }

    let mut dirs: Vec<i8> = Vec::new();
    let mut anchor_y = pts[0].1;
    let mut cur_dir: i8 = 0;
    for &(_, y) in &pts[1..] {
        let dy = y - anchor_y;
        if cur_dir == 0 {
            if dy >= 65 {
                cur_dir = 1;
                dirs.push(1);
                anchor_y = y;
            } else if dy <= -65 {
                cur_dir = -1;
                dirs.push(-1);
                anchor_y = y;
            }
        } else if cur_dir == 1 {
            if y > anchor_y {
                anchor_y = y;
            } else if anchor_y - y >= 65 {
                cur_dir = -1;
                dirs.push(-1);
                anchor_y = y;
            }
        } else {
            if y < anchor_y {
                anchor_y = y;
            } else if y - anchor_y >= 65 {
                cur_dir = 1;
                dirs.push(1);
                anchor_y = y;
            }
        }
    }

    if dirs.as_slice() == [1, -1] && h >= 150.0 {
        return Some(2); // V -> UpVee (Flashlight)
    }
    if dirs.as_slice() == [-1, 1] && h >= 150.0 {
        return Some(3); // ^ -> DownVee (upside-down V)
    }
    if dirs.as_slice() == [1, -1, 1, -1] && w >= 170.0 && h >= 130.0 {
        return Some(13); // W
    }
    if dirs.as_slice() == [-1, 1, -1, 1] && w >= 170.0 && h >= 130.0 {
        return Some(12); // M
    }

    // Horizontal turn check for < (LeftVee = 4) and > (RightVee = 5)
    let mut x_dirs: Vec<i8> = Vec::new();
    let mut anchor_x = pts[0].0;
    let mut cur_xdir: i8 = 0;
    for &(x, _) in &pts[1..] {
        let dx = x - anchor_x;
        if cur_xdir == 0 {
            if dx >= 55 {
                cur_xdir = 1;
                x_dirs.push(1);
                anchor_x = x;
            } else if dx <= -55 {
                cur_xdir = -1;
                x_dirs.push(-1);
                anchor_x = x;
            }
        } else if cur_xdir == 1 {
            if x > anchor_x {
                anchor_x = x;
            } else if anchor_x - x >= 55 {
                cur_xdir = -1;
                x_dirs.push(-1);
                anchor_x = x;
            }
        } else {
            if x < anchor_x {
                anchor_x = x;
            } else if x - anchor_x >= 55 {
                cur_xdir = 1;
                x_dirs.push(1);
                anchor_x = x;
            }
        }
    }
    if x_dirs.as_slice() == [-1, 1] && w >= 110.0 && h >= 130.0 {
        return Some(4); // < -> LeftVee
    }
    if x_dirs.as_slice() == [1, -1] && w >= 110.0 && h >= 130.0 {
        return Some(5); // > -> RightVee
    }
    None
}

fn emit_aod_gesture(gid: u32, pts: &[(i32, i32)]) {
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
    let cw = if area >= 0 { 1 } else { 0 };
    let payload = format!("{}|{gid},{},{cw}", unix_ms(), sample.join(","));
    let _ = std::fs::write(AOD_GESTURE_PATH, payload);
    logging::info(&format!("Full-Screen AOD gesture id={gid} -> KEY_F4"));
    fod_wake::inject_f4();
}

fn find_touch_evdev() -> String {
    for i in 0..16 {
        let name_path = format!("/sys/class/input/event{i}/device/name");
        if let Ok(name) = std::fs::read_to_string(&name_path) {
            let n = name.trim();
            if n.contains("mtk-tpd") || n.contains("fts") || n.contains("touch") {
                return format!("/dev/input/event{i}");
            }
        }
    }
    "/dev/input/event3".to_string()
}

/// Direct `mtk-tpd` evdev watcher:
/// 1. Catches `EV_KEY 195` (`0x00c3`) FOD down/up with zero kmsg latency.
/// 2. Catches DT2W + O/V/M/W drawing gestures during Full-Screen AOD (`IN_DOZE == true`).
/// 3. Skips all `EV_ABS` processing when awake (`!IN_DOZE`) for 0% UI/gaming overhead.
fn evdev_fod_watch() {
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -10);
    }
    let ev_size = std::mem::size_of::<InputEvent>();
    let mut cur_x: i32 = 540;
    let mut cur_y: i32 = 1200;
    let mut last_tap_ms: u64 = 0;
    let mut last_tap_x: i32 = 0;
    let mut last_tap_y: i32 = 0;
    let mut tracking = false;
    let mut two_finger = false;
    let mut cur_slot: i32 = 0;
    let mut stroke: Vec<(i32, i32)> = Vec::with_capacity(128);

    loop {
        let path = find_touch_evdev();
        let mut f = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                logging::error(&format!("evdev open {path} failed: {e}"));
                std::thread::sleep(std::time::Duration::from_secs(3));
                continue;
            }
        };
        logging::info(&format!("evdev FOD+AOD-Gestures watch running on {path}"));
        let mut buf = vec![0u8; ev_size * 16];
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let count = n / ev_size;
                    for i in 0..count {
                        let ev = unsafe {
                            std::ptr::read_unaligned(
                                buf.as_ptr().add(i * ev_size) as *const InputEvent
                            )
                        };
                        match ev.ev_type {
                            EV_ABS => {
                                if IN_DOZE.load(Ordering::Relaxed) {
                                    if ev.code == ABS_MT_SLOT {
                                        cur_slot = ev.value;
                                        if cur_slot >= 1 && tracking {
                                            two_finger = true;
                                        }
                                    } else if ev.code == ABS_MT_POSITION_X && cur_slot == 0 {
                                        cur_x = ev.value;
                                    } else if ev.code == ABS_MT_POSITION_Y && cur_slot == 0 {
                                        cur_y = ev.value;
                                        if tracking && stroke.len() < 256 {
                                            let push = match stroke.last() {
                                                None => true,
                                                Some(&(lx, ly)) => {
                                                    (cur_x - lx).abs() + (cur_y - ly).abs() >= 14
                                                }
                                            };
                                            if push {
                                                stroke.push((cur_x, cur_y));
                                            }
                                        }
                                    }
                                }
                            }
                            EV_KEY => {
                                if ev.code == KEY_FOD_TRAN {
                                    if SYNTH_REINJECT.load(Ordering::SeqCst) {
                                        continue;
                                    }
                                    if ev.value == 1 {
                                        tracking = false;
                                        stroke.clear();
                                        handle_fod_down();
                                    } else if ev.value == 0 {
                                        handle_fod_up();
                                    }
                                } else if ev.code == BTN_TOUCH {
                                    if ev.value == 1 {
                                        let in_fod_zone =
                                            cur_y > 1950 && (cur_x - 540).abs() < 160;
                                        if IN_DOZE.load(Ordering::Relaxed)
                                            && !DOWN.load(Ordering::Relaxed)
                                            && !in_fod_zone
                                        {
                                            tracking = true;
                                            two_finger = false;
                                            cur_slot = 0;
                                            stroke.clear();
                                            stroke.push((cur_x, cur_y));

                                            let t = now_ms();
                                            let dt = t.saturating_sub(last_tap_ms);
                                            let dx = (cur_x - last_tap_x).abs();
                                            let dy = (cur_y - last_tap_y).abs();
                                            if dt >= 40 && dt <= 420 && dx < 160 && dy < 160 {
                                                last_tap_ms = 0;
                                                tracking = false;
                                                stroke.clear();
                                                logging::info("Full-Screen AOD DT2W -> waking panel");
                                                fod_wake::inject_wakeup();
                                            } else {
                                                last_tap_ms = t;
                                                last_tap_x = cur_x;
                                                last_tap_y = cur_y;
                                            }
                                        }
                                    } else if ev.value == 0 {
                                        if (DOWN.load(Ordering::SeqCst) || LIT.load(Ordering::SeqCst))
                                            && !SCREEN_OFF.load(Ordering::SeqCst)
                                            && !IN_DOZE.load(Ordering::SeqCst)
                                            && !WAKE_PENDING.load(Ordering::SeqCst)
                                        {
                                            handle_fod_up();
                                        }
                                        if tracking {
                                            tracking = false;
                                        if IN_DOZE.load(Ordering::Relaxed)
                                            && !DOWN.load(Ordering::Relaxed)
                                        {
                                            if two_finger && stroke.len() >= 4 {
                                                let dy = stroke.last().unwrap().1 - stroke[0].1;
                                                if dy >= 180 {
                                                    last_tap_ms = 0;
                                                    emit_aod_gesture(7, &stroke); // || -> DoubleSwipe
                                                }
                                            } else if let Some(gid) = recognize_aod_gesture(&stroke) {
                                                last_tap_ms = 0;
                                                emit_aod_gesture(gid, &stroke);
                                            }
                                        }
                                            two_finger = false;
                                            stroke.clear();
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Err(_) => break,
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

fn fod_watch() {
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -14);
    }
    loop {
        let mut f = match std::fs::File::open("/dev/kmsg") {
            Ok(f) => f,
            Err(e) => {
                logging::error(&format!("fod watch: open /dev/kmsg failed: {e}"));
                std::thread::sleep(std::time::Duration::from_secs(5));
                continue;
            }
        };
        unsafe { lseek_end(&f) };
        logging::info("fod watch running (clean post-doze HBM + instant screen-on FOD)");
        let mut buf = vec![0u8; 8192];
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let rec = &buf[..n];
                    let msg = match rec.iter().position(|&b| b == b';') {
                        Some(i) => &rec[i + 1..],
                        None => rec,
                    };
                    if msg.len() < 12 || contains_bytes(msg, b"gesture_data_write") {
                        continue;
                    }
                    let is_hbm = contains_bytes(msg, b"hbm");
                    let is_fod = contains_bytes(msg, b"fod finger ");
                    let is_mode = contains_bytes(msg, b"core mode change");
                    let is_doze_on = contains_bytes(msg, b"panel_doze_enable");
                    let is_doze_dis_begin = contains_bytes(msg, b"panel_doze_disable begin");
                    let is_doze_off = contains_bytes(msg, b"panel_doze_disable end");
                    let is_lcm_wake = contains_bytes(msg, b"lcm_prepare end");
                    let since_prep = now_ms().saturating_sub(LAST_LCM_PREPARE_MS.load(Ordering::Relaxed));
                    let is_bl_on = since_prep <= 800
                        && DOWN.load(Ordering::Relaxed)
                        && contains_bytes(msg, b"lcm_setbacklight_cmdq level =")
                        && !contains_bytes(msg, b"level = 0");
                    if !is_hbm
                        && !is_fod
                        && !is_mode
                        && !is_doze_on
                        && !is_doze_dis_begin
                        && !is_doze_off
                        && !is_lcm_wake
                        && !is_bl_on
                    {
                        continue;
                    }

                    if is_doze_on {
                        IN_DOZE.store(true, Ordering::SeqCst);
                        SCREEN_OFF.store(true, Ordering::SeqCst);
                        DOZE_DISABLING.store(false, Ordering::SeqCst);
                        KEYGUARD_UNLOCKED.store(false, Ordering::SeqCst);
                    }

                    if is_doze_dis_begin {
                        DOZE_DISABLING.store(true, Ordering::SeqCst);
                    }

                    if is_doze_off || is_lcm_wake {
                        DOZE_DISABLING.store(false, Ordering::SeqCst);
                        SCREEN_OFF.store(false, Ordering::SeqCst);
                        IN_DOZE.store(false, Ordering::SeqCst);
                        WAKE_PENDING.store(false, Ordering::SeqCst);
                        if is_lcm_wake {
                            LAST_LCM_PREPARE_MS.store(now_ms(), Ordering::SeqCst);
                        }
                        force_hbm_after_wake();
                    } else if is_bl_on {
                        // First non-zero backlight after No-AOD cold wake: re-light HBM (kernel/mode-switch cleared it earlier)
                        LAST_LCM_PREPARE_MS.store(0, Ordering::SeqCst);
                        force_hbm_after_wake();
                    }

                    if is_hbm && contains_bytes(msg, b"skip set hbm node") {
                        LIT.store(false, Ordering::SeqCst);
                        if DOWN.load(Ordering::SeqCst) && !DOZE_DISABLING.load(Ordering::SeqCst) {
                            let since_wake =
                                now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst));
                            if since_wake > 220 && !WAKE_PENDING.load(Ordering::SeqCst) {
                                start_panel_wake();
                            } else if !WAKE_PENDING.load(Ordering::SeqCst)
                                && !RETRY_PENDING.swap(true, Ordering::SeqCst)
                            {
                                std::thread::spawn(|| {
                                    std::thread::sleep(std::time::Duration::from_millis(8));
                                    RETRY_PENDING.store(false, Ordering::SeqCst);
                                    trigger_hbm_now();
                                });
                            }
                        }
                    } else if is_hbm && contains_bytes(msg, b"tran_lcm_hbm_store value= 0") {
                        if DOWN.load(Ordering::SeqCst) {
                            LIT.store(false, Ordering::SeqCst);
                        }
                    } else if is_hbm && contains_bytes(msg, b"tran_lcm_hbm_store value= 1") {
                        if !DOWN.load(Ordering::SeqCst) {
                            std::thread::spawn(|| {
                                std::thread::sleep(std::time::Duration::from_millis(16));
                                if !DOWN.load(Ordering::SeqCst) {
                                    let _ = hbm(false);
                                }
                            });
                        }
                    }

                    if is_mode {
                        let text = String::from_utf8_lossy(msg);
                        if let Some(i) = text.find("--> ") {
                            let new_mode = text[i + 4..].trim();
                            let off = !new_mode.contains("TRAN_ACTIVE_MODE");
                            if off {
                                SCREEN_OFF.store(true, Ordering::SeqCst);
                                KEYGUARD_UNLOCKED.store(false, Ordering::SeqCst);
                            } else if !IN_DOZE.load(Ordering::SeqCst)
                                && !DOZE_DISABLING.load(Ordering::SeqCst)
                            {
                                SCREEN_OFF.store(false, Ordering::SeqCst);
                                if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                                    force_hbm_after_wake();
                                }
                            }
                        }
                    }

                    if is_fod && contains_bytes(msg, b"fod finger down") {
                        handle_fod_down();
                    } else if is_fod && contains_bytes(msg, b"fod finger up") {
                        handle_fod_up();
                    }
                }
                Err(e) if e.raw_os_error() == Some(32) => continue,
                Err(e) => {
                    logging::error(&format!("fod watch: kmsg read error: {e}"));
                    break;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

extern "C" {
    fn lseek(fd: i32, off: i64, whence: i32) -> i64;
}
unsafe fn lseek_end(f: &std::fs::File) {
    use std::os::fd::AsRawFd;
    lseek(f.as_raw_fd(), 0, 2);
}

fn find_goodix_hal_pid() -> Option<i32> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Ok(pid) = s.parse::<i32>() else { continue };
        let cmd_path = format!("/proc/{pid}/cmdline");
        if let Ok(cmd) = std::fs::read(&cmd_path) {
            if contains_bytes(&cmd, b"biometrics.fingerprint")
                || contains_bytes(&cmd, b"goodix")
            {
                return Some(pid);
            }
        }
    }
    None
}

fn open_logdr_socket(target_pid: i32) -> Option<i32> {
    let sock_types = [
        libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
        libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
    ];
    let req_str = format!("stream tail=1 lids=0 pid={target_pid}");
    let req = req_str.as_bytes();
    for st in sock_types {
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, st, 0);
            if fd < 0 {
                continue;
            }
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            let path = b"/dev/socket/logdr\0";
            for (i, &b) in path.iter().enumerate() {
                addr.sun_path[i] = b as libc::c_char;
            }
            let addr_len = (std::mem::size_of::<libc::sa_family_t>() + path.len()) as libc::socklen_t;
            if libc::connect(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                addr_len,
            ) == 0
            {
                if libc::write(fd, req.as_ptr() as *const libc::c_void, req.len())
                    == req.len() as isize
                {
                    return Some(fd);
                }
            }
            libc::close(fd);
        }
    }
    None
}

/// Zero-wakeup Goodix HAL state watcher via PID-filtered `/dev/socket/logdr`.
/// Filtering strictly to Goodix HAL's PID drops wakeups from ~512/sec to ~0.2/sec while
/// accurately arming FOD HBM for Lockscreen, BiometricPrompt, and Settings Enrollment.
fn keyguard_state_watch() {
    let mut buf = vec![0u8; 8192];
    loop {
        let Some(gf_pid) = find_goodix_hal_pid() else {
            LOGDR_ACTIVE.store(false, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_secs(3));
            continue;
        };
        let Some(fd) = open_logdr_socket(gf_pid) else {
            LOGDR_ACTIVE.store(false, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        };
        LOGDR_ACTIVE.store(true, Ordering::SeqCst);
        logging::info(&format!(
            "keyguard_state_watch active via PID-filtered logdr (goodix pid={gf_pid})"
        ));
        loop {
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if n <= 0 {
                break;
            }
            let pkt = &buf[..n as usize];
            if contains_bytes(pkt, b"onAcquired(6, 1)")
                || contains_bytes(pkt, b"command<10>, extras<1>")
            {
                // Goodix HAL armed for Lockscreen, BiometricPrompt, or Enrollment
                IN_APP_FP.store(true, Ordering::SeqCst);
                KEYGUARD_UNLOCKED.store(false, Ordering::SeqCst);
            } else if contains_bytes(pkt, b"TOUCH_EVENT_WAIT_FINGER_DOWN") {
                // Goodix HAL actively received finger-down during an active auth/enroll session
                IN_APP_FP.store(true, Ordering::SeqCst);
                if DOWN.load(Ordering::SeqCst)
                    && !LIT.load(Ordering::SeqCst)
                    && !SCREEN_OFF.load(Ordering::SeqCst)
                    && !IN_DOZE.load(Ordering::SeqCst)
                {
                    trigger_hbm_now();
                }
            } else if contains_bytes(pkt, b"notifyAuthSuccess")
                || contains_bytes(pkt, b"onAcquired(6, 0)")
                || contains_bytes(pkt, b"command<10>, extras<0>")
            {
                // Auth succeeded or FP session cancelled -> disarm & turn HBM off
                IN_APP_FP.store(false, Ordering::SeqCst);
                KEYGUARD_UNLOCKED.store(true, Ordering::SeqCst);
                stop_cpu_boost();
                if LIT.swap(false, Ordering::SeqCst) {
                    let _ = hbm(false);
                }
            } else if contains_bytes(pkt, b"GF_ERROR_TOO_FAST") {
                if DOWN.load(Ordering::SeqCst)
                    && TOO_FAST_RETRIES.fetch_add(1, Ordering::SeqCst) < 2
                {
                    logging::info("GF_ERROR_TOO_FAST while DOWN -> reinjecting 0->1 FOD pulse");
                    std::thread::spawn(|| {
                        std::thread::sleep(std::time::Duration::from_millis(18));
                        if DOWN.load(Ordering::SeqCst) {
                            if !LIT.load(Ordering::SeqCst) {
                                trigger_hbm_now();
                            }
                            reinject_fod_down_into_tpd();
                            std::thread::sleep(std::time::Duration::from_millis(20));
                            if DOWN.load(Ordering::SeqCst) && LIT.load(Ordering::SeqCst) {
                                send_full_hbm_uevent();
                            }
                        }
                    });
                }
            }
        }
        unsafe { libc::close(fd) };
        LOGDR_ACTIVE.store(false, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

fn main() {
    logging::init();
    logging::init_rsbinder_logger();
    init_fast_fds();
    let _ = saved_policy_freqs();
    std::thread::spawn(fod_wake::init);
    std::thread::spawn(gfpatch::run);
    std::thread::spawn(evdev_fod_watch);
    std::thread::spawn(fod_watch);
    std::thread::spawn(keyguard_state_watch);

    // If Xia OPlus-Brightness-Adaptor is installed, NEVER race it for IDisplayPanelFeature/default
    // (otherwise stealing IDisplayPanelFeature/default breaks Xia's brightness curve!).
    if std::path::Path::new(XIA_BRIGHTNESS_BIN).exists() {
        logging::info("Xia Brightness Adaptor detected; running pure FOD/AOD daemon (yielding IDisplayPanelFeature/default)");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    if let Err(e) = ProcessState::init_default() {
        logging::error(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    ProcessState::start_thread_pool();
    let binder = BnDisplayPanelFeature::new_binder(Dpf);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => logging::info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            logging::error(&format!("register failed: {e:?}; continuing pure FOD daemon"));
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
    let _ = ProcessState::join_thread_pool();
}
