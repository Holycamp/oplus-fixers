// CK8nB Max-Speed FOD + SOFOD + DisplayPanelFeature HAL (MT6891 / NT37703 / Goodix).
// Maximum real-world speed optimizations:
//   1. Pre-opened `/sys/kernel/tran_display/lcm_hbm_state` FD (`pwrite`, 0 open/close overhead)
//      + pre-opened Netlink uevent socket.
//   2. Zero `/dev/kmsg` round-trip for screen-on HBM->uevent: fires `FULL_HBM_SET` 8ms directly
//      after synchronous `pwrite("1")` (saving ~15-20ms per unlock), with 22ms backup pulse and
//      `LIT` guard if kernel logs `skip set hbm node`.
//   3. Linux PM QoS `/dev/cpu_dma_latency = 0` boost for 400ms on every FOD press: keeps MT6891
//      CPU cores out of deep C-states for faster Goodix capture/match and SystemUI unlock reaction.
//   4. Direct `/dev/input/eventN` (`mtk-tpd`, nice -15) watcher for `EV_KEY 195` + `/dev/kmsg` watcher.
//   5. Boot-armed + `set id=22/28` armed + Xia `UnknownTransaction` FOD delegation + `ID 217 = 15`.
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
const KEY_FOD_TRAN: u16 = 195;
const EV_KEY: u16 = 0x01;
const BTN_TOUCH: u16 = 0x14a;
const ABS_MT_POSITION_X: u32 = 0x35;
const ABS_MT_POSITION_Y: u32 = 0x36;
const XIA_BRIGHTNESS_BIN: &str = "/vendor/bin/hw/vendor.xia.display.adaptor-V7@1.2-service";
static IN_DOZE: AtomicBool = AtomicBool::new(false);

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

// How long after a screen-on FOD presses may light HBM. ColorOS never sends feature ids 22/23/28 here
// (logs: shown=false always), so this timer is the only lockscreen gate. 60 s let taps near the FOD
// zone in apps light the panel; shorter = fewer stray lights but a late lockscreen press needs a re-wake.
const ARM_MS: u64 = 15_000;
static SCREEN_OFF: AtomicBool = AtomicBool::new(false);
static FOD_SHOWN: AtomicBool = AtomicBool::new(false);
static ARMED_UNTIL: AtomicU64 = AtomicU64::new(0);
static DOWN: AtomicBool = AtomicBool::new(false);
static LAST_DOWN_MS: AtomicU64 = AtomicU64::new(0);
static LIT: AtomicBool = AtomicBool::new(false);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);
static RETRY_PENDING: AtomicBool = AtomicBool::new(false);
static LAST_WAKE_MS: AtomicU64 = AtomicU64::new(0);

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
            217 => 15, // GetDisplayLongruiAOD: Panoramic/Full-Screen + All-Day + Scheduled + smooth
            193 => 1,  // GetDisplayPanelVideo: DSI video-mode panel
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
        if matches!(id, 22 | 23 | 28) {
            logging::info(&format!(
                "dpf set id={id} v0={v0} off={} shown={}",
                SCREEN_OFF.load(Ordering::SeqCst),
                FOD_SHOWN.load(Ordering::SeqCst)
            ));
        }
        match id {
            22 | 23 => {
                if v0 != 0 {
                    FOD_SHOWN.store(true, Ordering::SeqCst);
                    arm();
                } else {
                    FOD_SHOWN.store(false, Ordering::SeqCst);
                    disarm();
                }
                return Err(StatusCode::UnknownTransaction.into());
            }
            28 => {
                if v0 != 0 {
                    // id 28 is a press request; 28=0 never cleared FOD_SHOWN, so latching it here
                    // left the HAL armed until reboot. Only 22/23 track "FOD shown".
                    arm();
                    if !SCREEN_OFF.load(Ordering::SeqCst) {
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
        // 8ms (~1 full 120Hz frame) after synchronous kernel HBM pwrite — skips /dev/kmsg lag!
        std::thread::sleep(std::time::Duration::from_millis(8));
        if DOWN.load(Ordering::SeqCst) && LIT.load(Ordering::SeqCst) {
            send_full_hbm_uevent();
        }
        // Fast backup pulse at +22ms (total 30ms) if Goodix wasn't ready on frame 1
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

static HOLD_GEN: AtomicU64 = AtomicU64::new(0);

// If the finger lifts while the touch IC is resuming after a screen-off press, the driver never
// reports "fod finger up": HBM and the framework's pressed state stay on (logs: no up for 5 s,
// no "disable color matrix for FOD"). Release after 2 s and send the missing KEY 195 up.
fn watchdog_release() {
    let gen = HOLD_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2000));
        if HOLD_GEN.load(Ordering::SeqCst) == gen
            && LIT.load(Ordering::SeqCst)
            && DOWN.load(Ordering::SeqCst)
        {
            logging::info("watchdog release (no fod up in 2s)");
            handle_fod_up();
            fod_wake::inject_fod_up();
        }
    });
}

#[inline]
fn trigger_hbm_now() {
    let down = DOWN.load(Ordering::SeqCst);
    let was_lit = LIT.swap(true, Ordering::SeqCst);
    logging::info(&format!("trigger hbm down={down} was_lit={was_lit}"));
    if down && !was_lit {
        if hbm(true) {
            announce_hbm_direct();
            watchdog_release();
        } else {
            LIT.store(false, Ordering::SeqCst);
        }
    } else if !down {
        LIT.store(false, Ordering::SeqCst);
    }
}

fn start_panel_wake() {
    if !WAKE_PENDING.swap(true, Ordering::SeqCst) {
        LAST_WAKE_MS.store(now_ms(), Ordering::SeqCst);
        fod_wake::inject_wakeup();
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(120));
            if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                trigger_hbm_now();
            }
        });
    }
}

// persist.sys.dpfhal.fod_ui=1: screen-on presses light HBM only while SystemUI says the FOD UI is up
// (hbmControl -> setDisplayPanelFeatureValue(22, 1), cleared by 22=0), not on the 15 s timer.
// Read per press (a few us); unset or unreadable = old timer behaviour.
fn ui_gated() -> bool {
    logging::get_prop(b"persist.sys.dpfhal.fod_ui\0").as_deref() == Some("1")
}

fn handle_fod_down() {
    logging::info(&format!(
        "fod down off={} wake_pending={} shown={} armed_ms_left={}",
        SCREEN_OFF.load(Ordering::SeqCst),
        WAKE_PENDING.load(Ordering::SeqCst),
        FOD_SHOWN.load(Ordering::SeqCst),
        ARMED_UNTIL.load(Ordering::SeqCst).saturating_sub(now_ms())
    ));
    boost_cpu_for_fod();
    // Two watcher threads report each press within ms; only a press >150 ms after the last is new.
    let t = now_ms();
    if t.saturating_sub(LAST_DOWN_MS.swap(t, Ordering::SeqCst)) > 150 {
        LIT.store(false, Ordering::SeqCst);
    }
    if SCREEN_OFF.load(Ordering::SeqCst) {
        DOWN.store(true, Ordering::SeqCst);
        arm();
        start_panel_wake();
    } else if WAKE_PENDING.load(Ordering::SeqCst) {
        DOWN.store(true, Ordering::SeqCst);
    } else if (if ui_gated() { FOD_SHOWN.load(Ordering::SeqCst) } else { armed() }) {
        // No arm() here: a re-arm on every press kept the window open forever while tapping
        // near the FOD zone in apps (stray HBM light).
        DOWN.store(true, Ordering::SeqCst);
        trigger_hbm_now();
    }
}

fn handle_fod_up() {
    logging::info(&format!("fod up lit={}", LIT.load(Ordering::SeqCst)));
    DOWN.store(false, Ordering::SeqCst);
    WAKE_PENDING.store(false, Ordering::SeqCst);
    if LIT.swap(false, Ordering::SeqCst) {
        let _ = hbm(false);
    }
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

fn evdev_fod_watch() {
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -15);
    }
    let ev_size = std::mem::size_of::<InputEvent>();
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
        let masked = mask_key_only(&f);
        logging::info(&format!("evdev FOD+DT2W watch on {path} (key-only mask={masked})"));
        let mut last_tap_ms: u64 = 0;
        let mut last_tap_x: i32 = 0;
        let mut last_tap_y: i32 = 0;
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
                        if ev.ev_type != EV_KEY {
                            continue;
                        }
                        if ev.code == KEY_FOD_TRAN {
                            if ev.value == 1 {
                                handle_fod_down();
                            } else if ev.value == 0 {
                                handle_fod_up();
                            }
                        } else if ev.code == BTN_TOUCH && ev.value == 1
                            && IN_DOZE.load(Ordering::Relaxed)
                            && !DOWN.load(Ordering::Relaxed)
                        {
                            // Software DT2W for Full-Screen AOD. Position is read on demand
                            // (only on a tap in doze), so touch movement never wakes us.
                            let t = now_ms();
                            let x = read_abs(&f, ABS_MT_POSITION_X);
                            let y = read_abs(&f, ABS_MT_POSITION_Y);
                            let dt = t.saturating_sub(last_tap_ms);
                            if dt >= 40 && dt <= 420
                                && (x - last_tap_x).abs() < 160
                                && (y - last_tap_y).abs() < 160
                            {
                                last_tap_ms = 0;
                                fod_wake::inject_wakeup();
                            } else {
                                last_tap_ms = t;
                                last_tap_x = x;
                                last_tap_y = y;
                            }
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
        logging::info("fod watch running (kmsg + evdev + pm_qos)");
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
                    let is_panel_ready = contains_bytes(msg, b"panel_doze_disable end")
                        || contains_bytes(msg, b"lcm_setbacklight_cmdq level =");
                    let is_doze_on = contains_bytes(msg, b"panel_doze_enable");
                    if !is_hbm && !is_fod && !is_mode && !is_panel_ready && !is_doze_on {
                        continue;
                    }
                    if is_doze_on {
                        IN_DOZE.store(true, Ordering::Relaxed);
                    } else if is_panel_ready {
                        IN_DOZE.store(false, Ordering::Relaxed);
                    }

                    if is_panel_ready && WAKE_PENDING.swap(false, Ordering::SeqCst) {
                        trigger_hbm_now();
                    }

                    if is_hbm && contains_bytes(msg, b"skip set hbm node") {
                        LIT.store(false, Ordering::SeqCst);
                        if DOWN.load(Ordering::SeqCst) {
                            let since_wake = now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst));
                            if since_wake > 200 && !WAKE_PENDING.load(Ordering::SeqCst) {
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
                            SCREEN_OFF.store(off, Ordering::SeqCst);
                            logging::info(&format!("mode {new_mode} off={off}"));
                            if !off {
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

/// Kernel-side evdev filter: deliver only EV_KEY, so ABS/SYN traffic never wakes this thread.
/// Returns false if the kernel refuses (then we just read everything, like before).
fn mask_key_only(f: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct InputMask {
        ty: u32,
        codes_size: u32,
        codes_ptr: u64,
    }
    const EVIOCSMASK: u32 = 0x40104593;
    let mut bits = [0u8; 1];
    bits[0] = 1 << EV_KEY; // type 0 mask: which event TYPES are delivered
    let m = InputMask { ty: 0, codes_size: 1, codes_ptr: bits.as_ptr() as u64 };
    unsafe { libc::ioctl(f.as_raw_fd(), EVIOCSMASK as _, &m as *const InputMask) == 0 }
}

fn read_abs(f: &std::fs::File, code: u32) -> i32 {
    use std::os::fd::AsRawFd;
    let mut info = [0i32; 6]; // struct input_absinfo
    let req: u32 = 0x80184540 + code;
    let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, info.as_mut_ptr()) };
    if r == 0 { info[0] } else { 0 }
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
    // Xia's display adaptor owns this service name (brightness + AOD). Registering ours on top
    // of it breaks both, so when it exists we run as a pure FOD daemon.
    if std::path::Path::new(XIA_BRIGHTNESS_BIN).exists() {
        logging::info("Xia display adaptor present: not registering, pure FOD daemon");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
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
