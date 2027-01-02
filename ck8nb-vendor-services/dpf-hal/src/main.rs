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
mod color_feature;
mod fod_wake;
mod gfpatch;
mod logging;
mod mix_lut3d;

use rsbinder::{hub, BinderResult, Interface, ProcessState, StatusCode};
use bindings::{BnDisplayColorFeature, BnDisplayPanelFeature, BnMixLut3D, IDisplayPanelFeature};
use std::ffi::CString;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

const HBM_NODE: &str = "/sys/kernel/tran_display/lcm_hbm_state";
const BL_NODE: &str = "/sys/class/leds/lcd-backlight/brightness";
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

static BOOST_SYNC: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();

fn boost_sync() -> &'static (Mutex<bool>, Condvar) {
    BOOST_SYNC.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

fn stop_cpu_boost() {
    let (lock, cvar) = boost_sync();
    if let Ok(mut stop) = lock.lock() {
        *stop = true;
        cvar.notify_all();
    }
}

/// Holds `/dev/cpu_dma_latency` at 0us during active FOD unlock (max 250ms, 0 poll wakeups via Condvar),
/// releasing immediately the moment the finger lifts or the phone unlocks.
fn boost_cpu_for_fod() {
    static BOOST_ACTIVE: AtomicBool = AtomicBool::new(false);
    let (lock, _) = boost_sync();
    if let Ok(mut stop) = lock.lock() {
        *stop = false;
    }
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
                let (lock, cvar) = boost_sync();
                if let Ok(stop) = lock.lock() {
                    if !*stop {
                        let _ = cvar.wait_timeout(stop, std::time::Duration::from_millis(250));
                    }
                }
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

static SCREEN_OFF: AtomicBool = AtomicBool::new(false);
static IN_DOZE: AtomicBool = AtomicBool::new(false);
static LAST_AWAKE_BL: AtomicI32 = AtomicI32::new(0);
static HBM_GEN: AtomicU64 = AtomicU64::new(0);

fn read_bl_level() -> i32 {
    std::fs::read_to_string(BL_NODE)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(-1)
}

fn snapshot_awake_bl() {
    if !SCREEN_OFF.load(Ordering::Relaxed) && !IN_DOZE.load(Ordering::Relaxed) && !LIT.load(Ordering::Relaxed) {
        let bl = read_bl_level();
        if (15..=511).contains(&bl) {
            LAST_AWAKE_BL.store(bl, Ordering::Relaxed);
        }
    }
}

/// Guards against MTK NT37703 AOD/SOFOD unlock race where `lcm_hbm_state=0` restores the
/// pre-HBM AOD minimum brightness (`<= 2`) and leaves the panel stuck dim until reboot.
fn guard_post_hbm_backlight() {
    let gen = HBM_GEN.load(Ordering::SeqCst);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(65));
        if HBM_GEN.load(Ordering::SeqCst) != gen
            || LIT.load(Ordering::SeqCst)
            || DOWN.load(Ordering::SeqCst)
            || SCREEN_OFF.load(Ordering::SeqCst)
            || IN_DOZE.load(Ordering::SeqCst)
        {
            return;
        }
        let cur = read_bl_level();
        if (0..=2).contains(&cur) {
            let saved = LAST_AWAKE_BL.load(Ordering::Relaxed);
            let restore = if saved >= 15 { saved.min(450) } else { 80 };
            let _ = std::fs::write(BL_NODE, restore.to_string());
            logging::info(&format!(
                "post-HBM backlight guard: panel stuck at {cur} while awake -> restored {restore}"
            ));
        }
    });
}
static FOD_SHOWN: AtomicBool = AtomicBool::new(false);
static ICON_WATCH_ACTIVE: AtomicBool = AtomicBool::new(false);
static DOWN: AtomicBool = AtomicBool::new(false);
static LIT: AtomicBool = AtomicBool::new(false);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);
static RETRY_PENDING: AtomicBool = AtomicBool::new(false);
static LAST_WAKE_MS: AtomicU64 = AtomicU64::new(0);
static SOFOD_WAKE_ACTIVE: AtomicBool = AtomicBool::new(false);
static SYNTH_REINJECT: AtomicBool = AtomicBool::new(false);
static SOFOD_REINJECTED: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}
fn arm() {
    // Only used when SystemUI icon watcher isn't attached yet (early boot)
    if !ICON_WATCH_ACTIVE.load(Ordering::Relaxed) {
        FOD_SHOWN.store(true, Ordering::SeqCst);
    }
}
fn disarm() {
    FOD_SHOWN.store(false, Ordering::SeqCst);
}
fn armed() -> bool {
    // Exact mirror of ryanistr's OnScreenFingerprintIcon visibility check:
    // Screen-on FOD ONLY lights up when OnScreenFingerprintIcon is actually visible.
    FOD_SHOWN.load(Ordering::SeqCst)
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
        let msg: &[u8] = b"change@/devices/virtual/tran_display/hbm\0ACTION=change\0DEVPATH=/devices/virtual/tran_display/hbm\0SUBSYSTEM=tran_display\0TRAN_FULL_HBM_EVENT=FULL_HBM_SET\0";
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

/// Queries the kernel touchscreen driver directly via `EVIOCGKEY(96)` to check whether
/// `BTN_TOUCH` (330) or `KEY_FOD_TRAN` (195) is physically held down on the glass right now.
/// Returns `Some(true)` if finger is on glass, `Some(false)` if lifted, `None` if ioctl unavailable.
fn is_finger_physically_down() -> Option<bool> {
    const EVIOCGKEY_96: libc::c_int = 0x8060_4518u32 as libc::c_int;
    let path = find_touch_evdev()?;
    let cpath = CString::new(path).ok()?;
    let mut bits = [0u8; 96];
    let rc = unsafe {
        let fd = libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return None;
        }
        let r = libc::ioctl(fd, EVIOCGKEY_96 as _, bits.as_mut_ptr());
        libc::close(fd);
        r
    };
    if rc < 0 {
        return None;
    }
    let btn = (bits[(BTN_TOUCH as usize) / 8] & (1 << ((BTN_TOUCH as usize) % 8))) != 0;
    let fod = (bits[(KEY_FOD_TRAN as usize) / 8] & (1 << ((KEY_FOD_TRAN as usize) % 8))) != 0;
    Some(btn || fod)
}

#[inline]
fn trigger_hbm_now() {
    if DOWN.load(Ordering::SeqCst) && !LIT.swap(true, Ordering::SeqCst) {
        snapshot_awake_bl();
        let lit_gen = HBM_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        if hbm(true) {
            announce_hbm_direct();
            // Clean 2.5s max-HBM safety timeout keyed by HBM_GEN (never kills a newer touch)
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(2500));
                if LIT.load(Ordering::SeqCst) && HBM_GEN.load(Ordering::SeqCst) == lit_gen {
                    handle_fod_up();
                }
            });
        } else {
            LIT.store(false, Ordering::SeqCst);
        }
    }
}

/// Sends a clean `0 -> 1` pulse of `EV_KEY 195 (KEY_FOD_TRAN)` into `mtk-tpd`
/// once the panel has finished waking and HBM is solidly lit, so Goodix HAL
/// captures a crisp optical frame and unlocks on the very first SOFOD touch.
fn reinject_fod_down_into_tpd() {
    let Some(path) = find_touch_evdev() else { return };
    let Ok(cpath) = CString::new(path) else { return };
    SYNTH_REINJECT.store(true, Ordering::SeqCst);
    unsafe {
        let fd = libc::open(cpath.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd >= 0 {
            let write_ev = |ev_type: u16, code: u16, value: i32| {
                let ev = InputEvent { tv_sec: 0, tv_usec: 0, ev_type, code, value };
                let _ = libc::write(
                    fd,
                    &ev as *const InputEvent as *const libc::c_void,
                    std::mem::size_of::<InputEvent>(),
                );
            };
            write_ev(EV_KEY, KEY_FOD_TRAN, 0);
            write_ev(0, 0, 0); // EV_SYN / SYN_REPORT
            std::thread::sleep(std::time::Duration::from_millis(8));
            if DOWN.load(Ordering::SeqCst) {
                write_ev(EV_KEY, KEY_FOD_TRAN, 1);
                write_ev(0, 0, 0);
            }
            libc::close(fd);
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(8));
    SYNTH_REINJECT.store(false, Ordering::SeqCst);
}

fn force_hbm_after_wake() {
    if !DOWN.load(Ordering::SeqCst) {
        return;
    }

    // Always re-apply HBM after panel wake / first backlight write (prevents blink-off)
    LIT.store(false, Ordering::SeqCst);
    trigger_hbm_now();

    // If this wake was a SOFOD press, re-inject one clean FOD pulse after HBM + Keyguard settle,
    // then send non-destructive HBM uevents. Only retry once at +350ms so we never abort Goodix mid-capture.
    if SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) && !SOFOD_REINJECTED.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
            // Primary pulse (+60ms after panel ready): panel is lit and Keyguard/Goodix is armed
            std::thread::sleep(std::time::Duration::from_millis(60));
            if !DOWN.load(Ordering::SeqCst) || !SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) {
                return;
            }
            if !LIT.load(Ordering::SeqCst) {
                trigger_hbm_now();
            }
            reinject_fod_down_into_tpd();
            for delay_ms in [15u64, 35u64] {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                if !DOWN.load(Ordering::SeqCst) || !SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) {
                    return;
                }
                if LIT.load(Ordering::SeqCst) {
                    send_full_hbm_uevent();
                }
            }

            // Single late fallback (+350ms) only if finger is still held and phone hasn't unlocked yet
            std::thread::sleep(std::time::Duration::from_millis(350));
            if !DOWN.load(Ordering::SeqCst) || !SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) {
                return;
            }
            if !LIT.load(Ordering::SeqCst) {
                trigger_hbm_now();
            }
            reinject_fod_down_into_tpd();
            std::thread::sleep(std::time::Duration::from_millis(18));
            if DOWN.load(Ordering::SeqCst) && LIT.load(Ordering::SeqCst) {
                send_full_hbm_uevent();
            }

            // Deep-sleep cold-wake guard (+300ms more = ~710ms total): only if finger is still held
            std::thread::sleep(std::time::Duration::from_millis(300));
            if !DOWN.load(Ordering::SeqCst) || !SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) {
                return;
            }
            if !LIT.load(Ordering::SeqCst) {
                trigger_hbm_now();
            }
            reinject_fod_down_into_tpd();
            std::thread::sleep(std::time::Duration::from_millis(18));
            if DOWN.load(Ordering::SeqCst) && LIT.load(Ordering::SeqCst) {
                send_full_hbm_uevent();
            }
        });
    }
}

fn start_panel_wake() {
    if !WAKE_PENDING.swap(true, Ordering::SeqCst) {
        LAST_WAKE_MS.store(now_ms(), Ordering::SeqCst);
        fod_wake::inject_wakeup();
        std::thread::spawn(|| {
            // 280ms fallback so we NEVER race ahead of No-AOD lcm_setbacklight_cmdq (prevents blink)
            std::thread::sleep(std::time::Duration::from_millis(420));
            if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                force_hbm_after_wake();
            }
        });
    }
}

fn handle_fod_down() {
    if SCREEN_OFF.load(Ordering::SeqCst) || IN_DOZE.load(Ordering::SeqCst) {
        // SOFOD (Screen OFF / AOD): instant wake + clean post-wake HBM & Goodix pulse
        boost_cpu_for_fod();
        SOFOD_WAKE_ACTIVE.store(true, Ordering::SeqCst);
        SOFOD_REINJECTED.store(false, Ordering::SeqCst);
        DOWN.store(true, Ordering::SeqCst);
        start_panel_wake();
    } else if WAKE_PENDING.load(Ordering::SeqCst) {
        boost_cpu_for_fod();
        DOWN.store(true, Ordering::SeqCst);
    } else if now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst)) < 450 {
        // FocalTech re-reports fod finger down ~2ms after GESTURE->ACTIVE mode switch
        // before Keyguard draws OnScreenFingerprintIcon (FOD_SHOWN still false on no-icon SOFOD).
        boost_cpu_for_fod();
        SOFOD_WAKE_ACTIVE.store(true, Ordering::SeqCst);
        DOWN.store(true, Ordering::SeqCst);
        trigger_hbm_now();
    } else if armed() {
        // Screen ON: ONLY fires when OnScreenFingerprintIcon is actually visible
        // (Lockscreen, BiometricPrompt, or Settings Enrollment — NEVER Home Screen/apps)
        boost_cpu_for_fod();
        DOWN.store(true, Ordering::SeqCst);
        trigger_hbm_now();
    }
}

fn handle_fod_up() {
    stop_cpu_boost();
    DOWN.store(false, Ordering::SeqCst);
    WAKE_PENDING.store(false, Ordering::SeqCst);
    SOFOD_WAKE_ACTIVE.store(false, Ordering::SeqCst);
    SOFOD_REINJECTED.store(false, Ordering::SeqCst);
    if LIT.swap(false, Ordering::SeqCst) {
        let _ = hbm(false);
        guard_post_hbm_backlight();
    }
}

fn find_touch_evdev() -> Option<String> {
    for i in 0..16 {
        let name_path = format!("/sys/class/input/event{i}/device/name");
        if let Ok(name) = std::fs::read_to_string(&name_path) {
            let n = name.trim();
            if n.contains("mtk-tpd") || n.contains("fts") || n.contains("touch") {
                return Some(format!("/dev/input/event{i}"));
            }
        }
    }
    None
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
        let Some(path) = find_touch_evdev() else {
            logging::error("evdev: touch input node not found yet; retrying in 3s");
            std::thread::sleep(std::time::Duration::from_secs(3));
            continue;
        };
        let mut f = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                logging::error(&format!("evdev open {path} failed: {e}"));
                std::thread::sleep(std::time::Duration::from_secs(3));
                continue;
            }
        };
        logging::info(&format!("evdev FOD+AOD-DT2W watch running on {path}"));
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
                                    if SYNTH_REINJECT.load(Ordering::SeqCst) {
                                        continue;
                                    }
                                    if ev.value == 1 {
                                        handle_fod_down();
                                    } else if ev.value == 0 {
                                        let since_wake = now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst));
                                        if SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) && since_wake < 250 {
                                            // FocalTech GESTURE->ACTIVE reset emits KEY_FOD_TRAN=0 then =1 ~2ms later.
                                            // Debounce 15ms: if finger is still down (re-reported =1), keep HBM lit!
                                            DOWN.store(false, Ordering::SeqCst);
                                            std::thread::spawn(|| {
                                                std::thread::sleep(std::time::Duration::from_millis(15));
                                                if !DOWN.load(Ordering::SeqCst) {
                                                    handle_fod_up();
                                                }
                                            });
                                        } else {
                                            handle_fod_up();
                                        }
                                    }
                                } else if ev.code == BTN_TOUCH && ev.value == 1 {
                                    // Software DT2W on Full-Screen AOD when FocalTech stays in active touch mode
                                    if IN_DOZE.load(Ordering::Relaxed) && !DOWN.load(Ordering::Relaxed) {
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
                                } else if ev.code == BTN_TOUCH && ev.value == 0 {
                                    // Ignore FocalTech's spurious touch-reset BTN_TOUCH=0 for 450ms after a SOFOD wake;
                                    // real finger lift still arrives via KEY_FOD_TRAN=0 / "fod finger up".
                                    let since_wake = now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst));
                                    let in_sofod_grace = SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) && since_wake < 750;
                                    if !SCREEN_OFF.load(Ordering::SeqCst)
                                        && !IN_DOZE.load(Ordering::SeqCst)
                                        && !WAKE_PENDING.load(Ordering::SeqCst)
                                        && !in_sofod_grace
                                        && (DOWN.load(Ordering::SeqCst)
                                            || LIT.load(Ordering::SeqCst)
                                            || SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst))
                                    {
                                        handle_fod_up();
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
                    let is_bl = contains_bytes(msg, b"lcm_setbacklight_cmdq level =");
                    let is_bl_off = is_bl && contains_bytes(msg, b"lcm_setbacklight_cmdq level = 0");
                    let is_bl_on = is_bl && !is_bl_off;
                    let is_hbm = !is_bl && contains_bytes(msg, b"hbm");
                    let is_fod = !is_bl && !is_hbm && contains_bytes(msg, b"fod finger ");
                    let is_doze_on = !is_bl && !is_hbm && !is_fod && contains_bytes(msg, b"panel_doze_enable");
                    let is_doze_off = !is_bl && !is_hbm && !is_fod && !is_doze_on && contains_bytes(msg, b"panel_doze_disable end");
                    let is_mode = !is_bl && !is_hbm && !is_fod && !is_doze_on && !is_doze_off && contains_bytes(msg, b"core mode change");
                    if !is_bl && !is_hbm && !is_fod && !is_mode && !is_doze_on && !is_doze_off {
                        continue;
                    }

                    if is_doze_on {
                        IN_DOZE.store(true, Ordering::SeqCst);
                        SCREEN_OFF.store(true, Ordering::SeqCst); color_feature::notify_screen_off(true);
                    }

                    if is_bl_off {
                        IN_DOZE.store(false, Ordering::SeqCst);
                        SCREEN_OFF.store(true, Ordering::SeqCst); color_feature::notify_screen_off(true);
                    }

                    if is_doze_off {
                        // panel_doze_disable end fires on BOTH DOZE->ON and DOZE->OFF (when SOFOD icon hides).
                        // NEVER clear SCREEN_OFF here (wait for is_bl_on), eliminating the 1-2s dead zone!
                        IN_DOZE.store(false, Ordering::SeqCst);
                    }

                    // Only treat backlight-on as panel ready when NOT passively sitting in Doze
                    // (AOD/SOFOD icon brightness write must keep IN_DOZE=true).
                    if is_bl_on && !IN_DOZE.load(Ordering::SeqCst) && !LIT.load(Ordering::SeqCst) {
                        snapshot_awake_bl();
                    }
                    if is_bl_on && (!IN_DOZE.load(Ordering::SeqCst) || SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst)) {
                        let was_doze = IN_DOZE.swap(false, Ordering::SeqCst);
                        let was_off = SCREEN_OFF.swap(false, Ordering::SeqCst);
                        let was_pending = WAKE_PENDING.swap(false, Ordering::SeqCst);
                        if was_doze || was_off {
                            color_feature::notify_screen_off(false);
                            arm();
                        }
                        // Fire HBM + Goodix arm pulse ONCE when backlight actually lights up (never on later ramp steps once LIT=true)
                        if was_pending
                            || (DOWN.load(Ordering::SeqCst)
                                && SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst)
                                && !LIT.load(Ordering::SeqCst))
                        {
                            force_hbm_after_wake();
                        }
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
                                SCREEN_OFF.store(true, Ordering::SeqCst); color_feature::notify_screen_off(true);
                            } else if !IN_DOZE.load(Ordering::SeqCst) {
                                SCREEN_OFF.store(false, Ordering::SeqCst); color_feature::notify_screen_off(false);
                                arm();
                                if WAKE_PENDING.swap(false, Ordering::SeqCst)
                                    || (DOWN.load(Ordering::SeqCst)
                                        && SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst)
                                        && !LIT.load(Ordering::SeqCst))
                                {
                                    // Handles "for aod jump lcm_setbacklight_cmdq" wakes where MTK LCM skips
                                    // printing lcm_setbacklight_cmdq level = >0 after panel_doze_disable end!
                                    force_hbm_after_wake();
                                }
                            }
                        }
                    }

                    if is_fod && contains_bytes(msg, b"fod finger up") {
                        handle_fod_up();
                    } else if !SYNTH_REINJECT.load(Ordering::SeqCst)
                        && is_fod
                        && contains_bytes(msg, b"fod finger down")
                    {
                        handle_fod_down();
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


fn find_systemui_pid() -> Option<i32> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Ok(pid) = s.parse::<i32>() else { continue };
        let cmd_path = format!("/proc/{pid}/cmdline");
        if let Ok(cmd) = std::fs::read(&cmd_path) {
            // Match exact process "com.android.systemui\0" (not child processes)
            if cmd.starts_with(b"com.android.systemui\0") || cmd == b"com.android.systemui" {
                return Some(pid);
            }
        }
    }
    None
}

fn open_events_logdr(sysui_pid: i32) -> Option<i32> {
    let sock_types = [
        libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
        libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
    ];
    // lids=2 = LOG_ID_EVENTS only, filtered strictly to SystemUI's PID (~0.1 events/sec = 0% CPU)
    let req_str = format!("stream tail=20 lids=2 pid={sysui_pid}");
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

/// Tracks SystemUI's exact `OnScreenFingerprintIcon` View visibility via `viewroot_draw_event`
/// in Android's low-volume `events` buffer (`lids=2`, filtered to `com.android.systemui` PID).
/// Mirrors ryanistr's SystemUI `getVisibility() == View.VISIBLE` check with ZERO APK patching.
fn fod_icon_visibility_watch() {
    let mut buf = vec![0u8; 8192];
    loop {
        let Some(sysui_pid) = find_systemui_pid() else {
            ICON_WATCH_ACTIVE.store(false, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };
        let Some(fd) = open_events_logdr(sysui_pid) else {
            ICON_WATCH_ACTIVE.store(false, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        };
        ICON_WATCH_ACTIVE.store(true, Ordering::SeqCst);
        logging::info(&format!(
            "fod_icon_visibility_watch active (events lids=2, systemui pid={sysui_pid})"
        ));
        loop {
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if n <= 0 {
                break;
            }
            let pkt = &buf[..n as usize];
            if contains_bytes(pkt, b"OnScreenFingerprintIcon") {
                if contains_bytes(pkt, b"Not drawing due to not visible") {
                    FOD_SHOWN.store(false, Ordering::SeqCst);
                    let since_wake = now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst));
                    if SOFOD_WAKE_ACTIVE.load(Ordering::SeqCst) && since_wake < 120 {
                        continue;
                    }
                    handle_fod_up();
                    // Double-check 35ms later in case a racing backlight/reinject write fired right before unlock
                    std::thread::spawn(|| {
                        std::thread::sleep(std::time::Duration::from_millis(35));
                        if !FOD_SHOWN.load(Ordering::SeqCst)
                            && !SCREEN_OFF.load(Ordering::SeqCst)
                            && !IN_DOZE.load(Ordering::SeqCst)
                        {
                            LIT.store(false, Ordering::SeqCst);
                            let _ = hbm(false);
                            guard_post_hbm_backlight();
                        }
                    });
                } else if contains_bytes(pkt, b"Start draw")
                    || contains_bytes(pkt, b"Resumed drawing")
                {
                    FOD_SHOWN.store(true, Ordering::SeqCst);
                }
            }
        }
        unsafe { libc::close(fd) };
        ICON_WATCH_ACTIVE.store(false, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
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
    std::thread::spawn(fod_icon_visibility_watch);
    std::thread::spawn(color_feature::start_game_filter_watch);
    ProcessState::start_thread_pool();
    let mixlut_binder = BnMixLut3D::new_binder(mix_lut3d::MixLut3D);
    match hub::add_service(mix_lut3d::SERVICE_NAME, mixlut_binder.as_binder()) {
        Ok(()) => logging::info(&format!("registered {}", mix_lut3d::SERVICE_NAME)),
        Err(e) => logging::error(&format!(
            "mixlut register failed: {e:?}; continuing DPF/FOD daemon"
        )),
    }
    let dcf_binder = BnDisplayColorFeature::new_binder(color_feature::Dcf);
    match hub::add_service(color_feature::SERVICE_NAME, dcf_binder.as_binder()) {
        Ok(()) => logging::info(&format!("registered {}", color_feature::SERVICE_NAME)),
        Err(e) => logging::error(&format!(
            "dcf register failed: {e:?}; continuing DPF/FOD daemon"
        )),
    }
    let xia_present = ["/vendor/bin/hw", "/odm/bin/hw"].iter().any(|dir| {
        std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                n.contains("xia") && n.contains("display") && n.contains("adaptor")
            })
    });
    let external_vintf_declared = ["/vendor/etc/vintf/manifest", "/odm/etc/vintf/manifest"]
        .iter()
        .any(|dir| {
            std::fs::read_dir(dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    name.ends_with(".xml")
                        && name != "dpf_hal.xml"
                        && std::fs::read_to_string(e.path())
                            .map(|s| s.contains("vendor.oplus.hardware.displaypanelfeature"))
                            .unwrap_or(false)
                })
        });
    if xia_present && external_vintf_declared {
        logging::info("IDisplayPanelFeature/default deterministically owned by xia.display.adaptor VINTF manifest -> preserving single provider");
    } else {
        let binder = BnDisplayPanelFeature::new_binder(Dpf);
        match hub::add_service(SERVICE_NAME, binder.as_binder()) {
            Ok(()) => logging::info(&format!("registered {SERVICE_NAME}")),
            Err(e) => {
                logging::error(&format!("register failed: {e:?}; continuing pure FOD daemon"));
            }
        }
    }
    let _ = ProcessState::join_thread_pool();
}
