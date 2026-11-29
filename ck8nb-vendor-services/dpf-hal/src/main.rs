// CK8nB Max-Speed FOD + Full-Screen AOD DT2W + DisplayPanelFeature HAL (MT6891 / NT37703 / Goodix).
// Fixes BOTH Full-Screen AOD touch (DT2W) AND Full-Screen AOD SOFOD speed:
//   1. Tracks `IN_DOZE` from `panel_doze_enable` / `panel_doze_disable end` (not just FocalTech
//      `core mode change`, because on Full-Screen AOD FocalTech stays in active touch mode!).
//   2. Software DT2W in `evdev_fod_watch` during Full-Screen AOD (`IN_DOZE == true`): catches
//      two `BTN_TOUCH` taps within 400ms & 150px on `/dev/input/eventN` and fires `KEY_WAKEUP`.
//   3. Zero `/dev/kmsg` round-trip for HBM->uevent (`pwrite` to pre-opened HBM FD -> 8ms uevent
//      + 22ms backup), PM QoS `/dev/cpu_dma_latency = 0` for 400ms, nice -15 evdev/kmsg threads.
//   4. Boot-armed + `set id=22/28` armed + Xia `UnknownTransaction` FOD delegation + `ID 217 = 15`.
mod bindings;
mod fod_wake;
mod gfpatch;
mod logging;

use rsbinder::{hub, BinderResult, Interface, ProcessState, StatusCode};
use bindings::{BnDisplayPanelFeature, IDisplayPanelFeature};
use std::ffi::CString;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

const HBM_NODE: &str = "/sys/kernel/tran_display/lcm_hbm_state";
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const KEY_FOD_TRAN: u16 = 195;   // 0x00c3 FocalTech FOD down/up
const BTN_TOUCH: u16 = 0x14a;    // 330 standard touch down/up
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

/// Holds `/dev/cpu_dma_latency` at 0us for 400ms so MT6891 cores stay awake during FOD scan + unlock.

static OVERLAY_SOCK: std::sync::OnceLock<std::net::UdpSocket> = std::sync::OnceLock::new();

fn notify_sofod_overlay(show: bool) {
    let sock = OVERLAY_SOCK.get_or_init(|| {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").expect("udp bind");
        let _ = s.set_nonblocking(true);
        s
    });
    let msg: &[u8] = if show { b"SHOW" } else { b"HIDE" };
    let _ = sock.send_to(msg, "127.0.0.1:47321");
}

fn boost_cpu_for_fod() {
    static BOOST_ACTIVE: AtomicBool = AtomicBool::new(false);
    if BOOST_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        unsafe {
            let fd = libc::open(
                b"/dev/cpu_dma_latency\0".as_ptr() as *const libc::c_char,
                libc::O_WRONLY | libc::O_CLOEXEC,
            );
            if fd >= 0 {
                let zero: i32 = 0;
                let _ = libc::write(fd, &zero as *const i32 as *const libc::c_void, 4);
                std::thread::sleep(std::time::Duration::from_millis(400));
                libc::close(fd);
            }
        }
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

const ARM_MS: u64 = 60_000;
static SCREEN_OFF: AtomicBool = AtomicBool::new(false);
static IN_DOZE: AtomicBool = AtomicBool::new(false);
static FOD_SHOWN: AtomicBool = AtomicBool::new(false);
static ARMED_UNTIL: AtomicU64 = AtomicU64::new(0);
static DOWN: AtomicBool = AtomicBool::new(false);
static LIT: AtomicBool = AtomicBool::new(false);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);
static RETRY_PENDING: AtomicBool = AtomicBool::new(false);
static LAST_WAKE_MS: AtomicU64 = AtomicU64::new(0);

static PANEL_TRACED: AtomicBool = AtomicBool::new(false);
static DOWN_AT_MS: AtomicU64 = AtomicU64::new(0);

/// One short line per FOD step, timed from finger-down, so a single logcat paste shows
/// where the time goes (`logcat | grep FodTrace`).
fn trace(step: &str) {
    let t0 = DOWN_AT_MS.load(Ordering::Relaxed);
    let dt = if t0 == 0 { 0 } else { now_ms().saturating_sub(t0) };
    logging::info(&format!("FodTrace +{dt}ms {step}"));
}

/// `setprop persist.ck8nb.fod.fast 0` turns the early-HBM polling off (default on).
/// `setprop persist.ck8nb.fod.nowake 1` makes a press during AOD/doze skip the Android wake
/// (the ~70 ms uinput->PowerManager->panel path) and light the spot straight away (default off).
fn prop_flag(name: &[u8], default: bool) -> bool {
    match logging::get_prop(name).as_deref() {
        Some("1") | Some("true") | Some("on") => true,
        Some("0") | Some("false") | Some("off") => false,
        _ => default,
    }
}

fn now_ms() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}
fn arm() {
    ARMED_UNTIL.store(now_ms() + ARM_MS, Ordering::SeqCst);
}
fn disarm() {
    ARMED_UNTIL.store(0, Ordering::SeqCst);
}
fn armed() -> bool {
    FOD_SHOWN.load(Ordering::SeqCst) || now_ms() < ARMED_UNTIL.load(Ordering::SeqCst)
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
                    FOD_SHOWN.store(true, Ordering::SeqCst);
                    arm();
                } else {
                    FOD_SHOWN.store(false, Ordering::SeqCst);
                    disarm();
                    notify_sofod_overlay(false);
                }
                return Err(StatusCode::UnknownTransaction.into());
            }
            28 => {
                if v0 != 0 {
                    FOD_SHOWN.store(true, Ordering::SeqCst);
                    arm();
                    if !SCREEN_OFF.load(Ordering::SeqCst) && !IN_DOZE.load(Ordering::SeqCst) {
                        DOWN.store(true, Ordering::SeqCst);
                        boost_cpu_for_fod();
                        trigger_hbm_now();
                    }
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
        std::thread::sleep(std::time::Duration::from_millis(8));
        if DOWN.load(Ordering::SeqCst) && LIT.load(Ordering::SeqCst) {
            send_full_hbm_uevent();
        }
        std::thread::sleep(std::time::Duration::from_millis(22));
        if DOWN.load(Ordering::SeqCst) && LIT.load(Ordering::SeqCst) {
            send_full_hbm_uevent();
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
    if DOWN.load(Ordering::SeqCst) && !LIT.swap(true, Ordering::SeqCst) {
        if hbm(true) {
            trace("hbm=1 written");
            announce_hbm_direct();
        } else {
            LIT.store(false, Ordering::SeqCst);
        }
    }
}

/// Try HBM right now and keep re-trying every 4 ms until the driver accepts it (it refuses
/// while the panel is still waking, and the kmsg watcher clears LIT when it does). This lets HBM
/// land on the first moment the panel allows it instead of waiting for a kernel log line.
fn hbm_poll_until_lit(max_ms: u64) {
    std::thread::spawn(move || {
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -10) };
        let t0 = now_ms();
        trigger_hbm_now();
        while DOWN.load(Ordering::Relaxed) && now_ms().saturating_sub(t0) < max_ms {
            std::thread::sleep(std::time::Duration::from_millis(4));
            if !DOWN.load(Ordering::Relaxed) {
                break;
            }
            if !LIT.load(Ordering::Relaxed) {
                trigger_hbm_now(); // previous write was reported as skipped, try again
            } else if now_ms().saturating_sub(t0) > 24 {
                break; // still lit 24 ms after the write and no "skip" message: accepted
            }
        }
    });
}

/// Doze/AOD press without waking Android: spot overlay + HBM immediately. If the panel never
/// accepts HBM within 120 ms, fall back to the normal wake path.
fn start_doze_direct() {
    if WAKE_PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    LAST_WAKE_MS.store(now_ms(), Ordering::SeqCst);
    notify_sofod_overlay(true);
    trace("doze direct (no wake)");
    std::thread::spawn(|| {
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -10) };
        let t0 = now_ms();
        trigger_hbm_now();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(4));
            if !DOWN.load(Ordering::Relaxed) {
                return;
            }
            let dt = now_ms().saturating_sub(t0);
            if LIT.load(Ordering::Relaxed) && dt > 24 {
                trace("doze direct: hbm accepted");
                return;
            }
            if !LIT.load(Ordering::Relaxed) {
                trigger_hbm_now();
            }
            if dt >= 120 {
                trace("doze direct: hbm refused, falling back to wake");
                WAKE_PENDING.store(false, Ordering::SeqCst);
                start_panel_wake();
                return;
            }
        }
    });
}

fn start_panel_wake() {
    if !WAKE_PENDING.swap(true, Ordering::SeqCst) {
        LAST_WAKE_MS.store(now_ms(), Ordering::SeqCst);
        notify_sofod_overlay(true);
        let ok = fod_wake::inject_wakeup();
        trace(if ok { "wake injected" } else { "wake inject FAILED" });
        if prop_flag(b"persist.ck8nb.fod.fast\0", true) {
            hbm_poll_until_lit(400);
        }
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(120));
            if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                trigger_hbm_now();
            }
        });
    }
}

fn handle_fod_down() {
    DOWN_AT_MS.store(now_ms(), Ordering::Relaxed);
    PANEL_TRACED.store(false, Ordering::Relaxed);
    trace(&format!(
        "finger down off={} doze={} armed={}",
        SCREEN_OFF.load(Ordering::Relaxed),
        IN_DOZE.load(Ordering::Relaxed),
        armed()
    ));
    boost_cpu_for_fod();
    if SCREEN_OFF.load(Ordering::SeqCst) || IN_DOZE.load(Ordering::SeqCst) {
        DOWN.store(true, Ordering::SeqCst);
        arm();
        if IN_DOZE.load(Ordering::SeqCst) && prop_flag(b"persist.ck8nb.fod.nowake\0", false) {
            start_doze_direct();
        } else {
            start_panel_wake();
        }
    } else if WAKE_PENDING.load(Ordering::SeqCst) {
        DOWN.store(true, Ordering::SeqCst);
    } else if armed() {
        DOWN.store(true, Ordering::SeqCst);
        arm();
        trigger_hbm_now();
    }
}

fn handle_fod_up() {
    trace("finger up");
    DOWN.store(false, Ordering::SeqCst);
    WAKE_PENDING.store(false, Ordering::SeqCst);
    notify_sofod_overlay(false);
    if LIT.swap(false, Ordering::SeqCst) {
        let _ = hbm(false);
    }
}

const EVIOCSMASK: libc::c_ulong = 0x4010_4593;
const EVIOCGABS_X: libc::c_ulong = 0x8018_4540 + ABS_MT_POSITION_X as libc::c_ulong;
const EVIOCGABS_Y: libc::c_ulong = 0x8018_4540 + ABS_MT_POSITION_Y as libc::c_ulong;

#[repr(C)]
struct InputMask {
    ty: u32,
    codes_size: u32,
    codes_ptr: u64,
}

/// Ask the kernel to deliver only EV_KEY events on this fd. A finger sliding over the
/// screen otherwise produces hundreds of ABS/SYN events per second, each one waking this
/// high-priority thread for nothing. Returns false on kernels without EVIOCSMASK (the
/// caller then keeps the old read-everything behaviour).
fn mask_to_keys_only(fd: i32) -> bool {
    let types: [u8; 1] = [1 << EV_KEY]; // bit 1 = EV_KEY; mask "type 0" selects event types
    let m = InputMask { ty: 0, codes_size: types.len() as u32, codes_ptr: types.as_ptr() as u64 };
    unsafe { libc::ioctl(fd, EVIOCSMASK as _, &m as *const InputMask) == 0 }
}

/// Current value of an ABS axis straight from the driver (used instead of streaming ABS).
fn read_abs(fd: i32, req: libc::c_ulong) -> Option<i32> {
    let mut info = [0i32; 6];
    let r = unsafe { libc::ioctl(fd, req as _, info.as_mut_ptr()) };
    if r == 0 { Some(info[0]) } else { None }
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
/// 1. Catches `EV_KEY 195` (`0x00c3`) FOD down/up ~15-20ms faster than `/dev/kmsg`.
/// 2. Catches Double-Tap-to-Wake (`BTN_TOUCH` x2 within 400ms & 150px) during Full-Screen AOD
///    (`IN_DOZE == true`), where FocalTech stays in active touch mode instead of gesture mode.
fn evdev_fod_watch() {
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -15);
    }
    let ev_size = std::mem::size_of::<InputEvent>();
    let mut cur_x: i32 = 540;
    let mut cur_y: i32 = 1200;
    let mut last_tap_ms: u64 = 0;
    let mut last_tap_x: i32 = 0;
    let mut last_tap_y: i32 = 0;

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
        let fd = std::os::fd::AsRawFd::as_raw_fd(&f);
        let masked = mask_to_keys_only(fd);
        logging::info(&format!(
            "evdev FOD+AOD-DT2W watch running on {path} (kernel key-only mask: {masked})"
        ));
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
                                if ev.code == ABS_MT_POSITION_X {
                                    cur_x = ev.value;
                                } else if ev.code == ABS_MT_POSITION_Y {
                                    cur_y = ev.value;
                                }
                            }
                            EV_KEY => {
                                if ev.code == KEY_FOD_TRAN {
                                    if ev.value == 1 {
                                        handle_fod_down();
                                    } else if ev.value == 0 {
                                        handle_fod_up();
                                    }
                                } else if ev.code == BTN_TOUCH && ev.value == 1 {
                                    // Software DT2W on Full-Screen AOD when FocalTech stays in active touch mode
                                    if IN_DOZE.load(Ordering::Relaxed) && !DOWN.load(Ordering::Relaxed) {
                                        if masked {
                                            if let Some(x) = read_abs(fd, EVIOCGABS_X) { cur_x = x; }
                                            if let Some(y) = read_abs(fd, EVIOCGABS_Y) { cur_y = y; }
                                        }
                                        let t = now_ms();
                                        let dt = t.saturating_sub(last_tap_ms);
                                        let dx = (cur_x - last_tap_x).abs();
                                        let dy = (cur_y - last_tap_y).abs();
                                        if dt >= 40 && dt <= 420 && dx < 160 && dy < 160 {
                                            last_tap_ms = 0;
                                            logging::info("Full-Screen AOD DT2W -> waking panel");
                                            fod_wake::inject_wakeup();
                                        } else {
                                            last_tap_ms = t;
                                            last_tap_x = cur_x;
                                            last_tap_y = cur_y;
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
    // Wakes for every kernel log line, so it must not outrank the UI. -5 is plenty for ~ms latency.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -5);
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
        logging::info("fod watch running (kmsg + evdev + Full-Screen AOD DT2W)");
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
                    let is_panel_ready = contains_bytes(msg, b"panel_doze_disable end")
                        || (contains_bytes(msg, b"lcm_setbacklight_cmdq level =")
                            && !contains_bytes(msg, b"level = 0"));
                    if !is_hbm && !is_fod && !is_mode && !is_doze_on && !is_panel_ready {
                        continue;
                    }

                    if DOWN.load(Ordering::Relaxed) && (is_doze_on || is_mode) {
                        trace(&String::from_utf8_lossy(&msg[..msg.len().min(90)]).trim().replace('\n', " "));
                    }
                    if is_doze_on {
                        IN_DOZE.store(true, Ordering::SeqCst);
                        SCREEN_OFF.store(true, Ordering::SeqCst);
                    }

                    if is_panel_ready {
                        if DOWN.load(Ordering::Relaxed) && !PANEL_TRACED.swap(true, Ordering::Relaxed) {
                            trace("panel ready");
                        }
                        IN_DOZE.store(false, Ordering::SeqCst);
                        SCREEN_OFF.store(false, Ordering::SeqCst);
                        arm();
                        if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                            trigger_hbm_now();
                        }
                    }

                    if is_hbm && contains_bytes(msg, b"skip set hbm node") {
                        if DOWN.load(Ordering::Relaxed) {
                            trace("driver skipped hbm (panel not ready)");
                        }
                        LIT.store(false, Ordering::SeqCst);
                        if DOWN.load(Ordering::SeqCst) {
                            let since_wake = now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst));
                            if since_wake > 200 && !WAKE_PENDING.load(Ordering::SeqCst) {
                                start_panel_wake();
                            } else if !RETRY_PENDING.swap(true, Ordering::SeqCst) {
                                std::thread::spawn(|| {
                                    std::thread::sleep(std::time::Duration::from_millis(8));
                                    RETRY_PENDING.store(false, Ordering::SeqCst);
                                    trigger_hbm_now();
                                });
                            }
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
                            } else if !IN_DOZE.load(Ordering::SeqCst) {
                                SCREEN_OFF.store(false, Ordering::SeqCst);
                                arm();
                                if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                                    trigger_hbm_now();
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

fn main() {
    logging::init();
    logging::init_rsbinder_logger();
    init_fast_fds();
    arm();
    if let Err(e) = ProcessState::init_default() {
        logging::error(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    std::thread::spawn(fod_wake::init);
    std::thread::spawn(gfpatch::run);
    std::thread::spawn(evdev_fod_watch);
    std::thread::spawn(fod_watch);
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
