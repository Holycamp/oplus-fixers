// IDisplayPanelFeature V1 HAL for Tecno CK8nB (Transsion NT37703 DSI video-mode panel, MTK).
// Native ColorOS Black-Screen SOFOD + Ultra-Fast FOD + Full-Screen Panoramic AOD:
//   - On screen-off `fod finger down`, writes Oplus FOD_DOWN (14) to `/dev/.ck8nb_fod_event`
//     and injects KEY_F4 (62) so ColorOS's native OnScreenFingerprintUiMech wakes the panel
//     behind a black FOD dimlayer WITHOUT waking the lockscreen.
//   - Keeps KEY_WAKEUP (143) strictly as a 130ms safety fallback if the panel hasn't exited DOZE.
//   - Fires HBM 4ms after `panel_doze_disable end` / `lcm_setbacklight_cmdq level =` and sends
//     `FULL_HBM_SET` uevent 10ms later (with 45ms backup pulse).
mod bindings;
mod fod_wake;
mod gfpatch;
mod logging;

use rsbinder::{hub, BinderResult, Interface, ProcessState};
use bindings::{BnDisplayPanelFeature, IDisplayPanelFeature};

const HBM_NODE: &str = "/sys/kernel/tran_display/lcm_hbm_state";
const FOD_EVENT_FILE: &str = "/dev/.ck8nb_fod_event";

fn hbm(on: bool) {
    let v = if on { "1" } else { "0" };
    match std::fs::write(HBM_NODE, v) {
        Ok(_) => logging::info(&format!("hbm {v} written")),
        Err(e) => logging::error(&format!("hbm {v} write failed: {e}")),
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn post_fod_gesture(gesture_id: u32) {
    let payload = format!("{gesture_id},{}", unix_ms());
    let _ = std::fs::write(FOD_EVENT_FILE, payload);
    let _ = fod_wake::inject_f4();
}

const ARM_MS: u64 = 60_000;
static SCREEN_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FOD_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ARMED_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_ms() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}
fn arm() {
    ARMED_UNTIL.store(now_ms() + ARM_MS, std::sync::atomic::Ordering::SeqCst);
}
fn disarm() {
    ARMED_UNTIL.store(0, std::sync::atomic::Ordering::SeqCst);
}
fn armed() -> bool {
    FOD_SHOWN.load(std::sync::atomic::Ordering::SeqCst)
        || now_ms() < ARMED_UNTIL.load(std::sync::atomic::Ordering::SeqCst)
}

const SERVICE_NAME: &str = "vendor.oplus.hardware.displaypanelfeature.IDisplayPanelFeature/default";

struct Dpf;
impl Interface for Dpf {}

impl IDisplayPanelFeature for Dpf {
    fn getDisplayPanelFeatureValue(&self, id: i32, values: &mut Vec<i32>) -> BinderResult<i32> {
        let reply = match id {
            217 => 15, // GetDisplayLongruiAOD: Panoramic/Full-Screen + All-Day + Scheduled
            193 => 1,  // GetDisplayPanelVideo: DSI video-mode panel
            _ => 0,
        };
        logging::info(&format!("get id={id} len={} -> [{reply}]", values.len()));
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
        logging::info(&format!("set id={id} values={values:?}"));
        let v0 = values.first().copied().unwrap_or(0);
        match id {
            22 | 23 => {
                if v0 != 0 {
                    FOD_SHOWN.store(true, std::sync::atomic::Ordering::SeqCst);
                    arm();
                    logging::info(&format!("fod armed (id={id} on)"));
                } else {
                    FOD_SHOWN.store(false, std::sync::atomic::Ordering::SeqCst);
                    disarm();
                    logging::info(&format!("fod disarmed (id={id} off)"));
                }
            }
            28 => {
                if v0 != 0 {
                    FOD_SHOWN.store(true, std::sync::atomic::Ordering::SeqCst);
                    arm();
                }
            }
            _ => {}
        }
        Ok(0)
    }

    fn getDisplayPanelInfo(&self, id: i32, info: &mut Vec<String>) -> BinderResult<i32> {
        logging::info(&format!("info id={id}"));
        info.clear();
        Ok(0)
    }
}

fn send_full_hbm_uevent() {
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 15);
        if fd < 0 {
            logging::error(&format!("uevent socket failed: {}", std::io::Error::last_os_error()));
            return;
        }
        let mut addr: libc::sockaddr_nl = std::mem::zeroed();
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_pid = 0;
        addr.nl_groups = 1;
        let msg: &[u8] = b"change@/devices/virtual/ck8nb/hbm\0ACTION=change\0DEVPATH=/devices/virtual/ck8nb/hbm\0SUBSYSTEM=ck8nb\0TRAN_FULL_HBM_EVENT=FULL_HBM_SET\0";
        let r = libc::sendto(
            fd,
            msg.as_ptr() as *const libc::c_void,
            msg.len(),
            0,
            &addr as *const libc::sockaddr_nl as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_nl>() as u32,
        );
        if r < 0 {
            logging::error(&format!("uevent sendto failed: {}", std::io::Error::last_os_error()));
        } else {
            logging::info(&format!("sent TRAN_FULL_HBM_EVENT=FULL_HBM_SET uevent ({r} bytes)"));
        }
        libc::close(fd);
    }
}

fn announce_hbm() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        if DOWN.load(std::sync::atomic::Ordering::SeqCst) {
            send_full_hbm_uevent();
        }
        std::thread::sleep(std::time::Duration::from_millis(45));
        if DOWN.load(std::sync::atomic::Ordering::SeqCst) {
            send_full_hbm_uevent();
        }
    });
}

static DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAKE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RETRY_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_WAKE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn trigger_hbm_now() {
    use std::sync::atomic::Ordering;
    if DOWN.load(Ordering::SeqCst) && !LIT.swap(true, Ordering::SeqCst) {
        hbm(true);
    }
}

fn start_native_sofod_wake(reason: &'static str) {
    use std::sync::atomic::Ordering;
    if !WAKE_PENDING.swap(true, Ordering::SeqCst) {
        LAST_WAKE_MS.store(now_ms(), Ordering::SeqCst);
        logging::info(reason);
        std::thread::spawn(|| {
            // Step 1: Try ColorOS native Screen-Off FOD (nGesture=14 via KEY_F4) — zero lockscreen wake!
            post_fod_gesture(14);
            // Wait up to 130ms for ColorOS's OnScreenFingerprintUiMech to pull panel out of DOZE.
            for _ in 0..26 {
                if !WAKE_PENDING.load(Ordering::SeqCst) || !DOWN.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // Step 2: Safety fallback if ColorOS didn't wake the panel from FOD_DOWN alone.
            if WAKE_PENDING.load(Ordering::SeqCst) && DOWN.load(Ordering::SeqCst) {
                logging::info("native FOD_DOWN did not exit DOZE in 130ms -> fallback KEY_WAKEUP");
                fod_wake::inject_wakeup();
                std::thread::sleep(std::time::Duration::from_millis(160));
                if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                    trigger_hbm_now();
                }
            }
        });
    }
}

fn fod_watch() {
    use std::sync::atomic::Ordering;
    use std::io::Read;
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
        logging::info("fod watch running (kmsg, native SOFOD)");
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
                    if !is_hbm && !is_fod && !is_mode && !is_panel_ready {
                        continue;
                    }

                    if is_panel_ready && WAKE_PENDING.swap(false, Ordering::SeqCst) {
                        logging::info("panel active -> firing immediate HBM");
                        std::thread::spawn(|| {
                            std::thread::sleep(std::time::Duration::from_millis(4));
                            trigger_hbm_now();
                        });
                    }

                    if is_hbm && contains_bytes(msg, b"skip set hbm node") {
                        LIT.store(false, Ordering::SeqCst);
                        if DOWN.load(Ordering::SeqCst) {
                            let since_wake = now_ms().saturating_sub(LAST_WAKE_MS.load(Ordering::SeqCst));
                            if since_wake > 250 && !WAKE_PENDING.load(Ordering::SeqCst) {
                                start_native_sofod_wake("hbm skipped by sleeping/AOD panel -> native FOD_DOWN");
                            } else if !WAKE_PENDING.load(Ordering::SeqCst)
                                && !RETRY_PENDING.swap(true, Ordering::SeqCst)
                            {
                                std::thread::spawn(|| {
                                    std::thread::sleep(std::time::Duration::from_millis(12));
                                    RETRY_PENDING.store(false, Ordering::SeqCst);
                                    trigger_hbm_now();
                                });
                            }
                        }
                    } else if is_hbm && contains_bytes(msg, b"tran_lcm_hbm_store value= 1") {
                        announce_hbm();
                        if !DOWN.load(Ordering::SeqCst) {
                            std::thread::spawn(|| {
                                std::thread::sleep(std::time::Duration::from_millis(20));
                                if !DOWN.load(Ordering::SeqCst) {
                                    hbm(false);
                                }
                            });
                        }
                    }

                    if is_mode {
                        let text = String::from_utf8_lossy(msg);
                        if let Some(i) = text.find("--> ") {
                            let new_mode = text[i + 4..].trim().to_string();
                            let off = !new_mode.contains("TRAN_ACTIVE_MODE");
                            SCREEN_OFF.store(off, Ordering::SeqCst);
                            if !off {
                                arm();
                                if WAKE_PENDING.swap(false, Ordering::SeqCst) {
                                    std::thread::spawn(|| {
                                        std::thread::sleep(std::time::Duration::from_millis(4));
                                        trigger_hbm_now();
                                    });
                                }
                            }
                            logging::info(&format!("touch mode -> {new_mode} (screen_off={off})"));
                        }
                    }

                    if is_fod && contains_bytes(msg, b"fod finger down") {
                        if SCREEN_OFF.load(Ordering::SeqCst) {
                            DOWN.store(true, Ordering::SeqCst);
                            arm();
                            start_native_sofod_wake("fod finger down while screen off -> native FOD_DOWN (KEY_F4)");
                        } else if WAKE_PENDING.load(Ordering::SeqCst) {
                            DOWN.store(true, Ordering::SeqCst);
                        } else if armed() {
                            DOWN.store(true, Ordering::SeqCst);
                            arm();
                            trigger_hbm_now();
                        } else {
                            logging::info("fod finger down ignored (FOD not shown, screen on)");
                        }
                    } else if is_fod && contains_bytes(msg, b"fod finger up") {
                        DOWN.store(false, Ordering::SeqCst);
                        let was_waking = WAKE_PENDING.swap(false, Ordering::SeqCst);
                        if LIT.swap(false, Ordering::SeqCst) {
                            hbm(false);
                        }
                        if SCREEN_OFF.load(Ordering::SeqCst) || was_waking {
                            post_fod_gesture(15); // Oplus FOD_UP
                        }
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
    if let Err(e) = ProcessState::init_default() {
        logging::error(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    std::thread::spawn(fod_wake::init);
    std::thread::spawn(gfpatch::run);
    std::thread::spawn(fod_watch);
    ProcessState::start_thread_pool();
    let binder = BnDisplayPanelFeature::new_binder(Dpf);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => logging::info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            logging::error(&format!("register failed: {e:?}; continuing without the binder service"));
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
    let _ = ProcessState::join_thread_pool();
}
