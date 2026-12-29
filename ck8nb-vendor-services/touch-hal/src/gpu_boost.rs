//! OPPO URCC-style event-driven Touch-to-GPU + DRAM Wake (CK8nB / CK8n).
//!
//! - Uses `libc::poll()` with infinite timeout (-1) when idle -> 0.00% idle CPU.
//! - On finger touch (`EV_KEY` / `EV_ABS` from `mtk-tpd` / touchscreen `/dev/input/event*`):
//!     * Normal (< 40.0 C): GPU -> OPP 13 (705 MHz), DRAM -> OPP 2 (3068 MHz)
//!     * Thermal guard (>= 40.0 C): GPU -> OPP 18 (634 MHz), DRAM -> idle (-1)
//! - Holds for 900 ms after last touch event to cover 120 Hz fling/blur tail,
//!   then immediately restores GPU OPP 32 (350 MHz) and DRAM idle (-1).
//! - Never grabs (`EVIOCGRAB`) the input device; zero interference with InputReader.

use crate::logging;
use std::ffi::CString;
use std::fs;
use std::mem;
use std::os::unix::io::RawFd;
use std::thread;
use std::time::{Duration, Instant};

const GED_BOOST_PATH: &str = "/sys/kernel/ged/hal/custom_boost_gpu_freq";
const DDR_REQ_PATH: &str = "/sys/kernel/helio-dvfsrc/dvfsrc_req_ddr_opp";
const BATT_TEMP_PATH: &str = "/sys/class/power_supply/battery/temp";

const GPU_OPP_NORMAL: &str = "13"; // 705 MHz
const GPU_OPP_WARM: &str = "18";   // 634 MHz (>= 40.0 C thermal guard)
const GPU_OPP_IDLE: &str = "32";   // 350 MHz idle floor

const DDR_OPP_ACTIVE: &str = "2";  // 3068 MHz (3.8x idle bandwidth for 120Hz Kawase blur)
const DDR_OPP_IDLE: &str = "-1";   // Release DVFSRC request -> 800 MHz idle

const WARM_TEMP_DECIC: i32 = 400;  // 40.0 C
const HOLD_MS: u64 = 900;          // Fling/blur deceleration tail

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const BTN_TOUCH: u16 = 0x14a;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

#[repr(C)]
#[derive(Copy, Clone)]
struct InputEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    ev_type: u16,
    code: u16,
    value: i32,
}

fn is_touch_device_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    for reject in ["headset", "button", "key", "power", "pmic", "hall", "accdet", "fingerprint", "fod"] {
        if lower.contains(reject) {
            return false;
        }
    }
    for accept in ["mtk-tpd", "fts", "focal", "tpd", "goodix", "novatek", "ilitek", "touch", "_ts"] {
        if lower.contains(accept) {
            return true;
        }
    }
    false
}

fn open_touch_input() -> Option<(RawFd, String)> {
    for i in 0..32 {
        let name_path = format!("/sys/class/input/event{i}/device/name");
        let Ok(name) = fs::read_to_string(&name_path) else {
            continue;
        };
        if !is_touch_device_name(&name) {
            continue;
        }
        let dev_path = format!("/dev/input/event{i}");
        let Ok(cpath) = CString::new(dev_path.as_str()) else {
            continue;
        };
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd >= 0 {
            return Some((fd, format!("{} ({})", dev_path, name.trim())));
        }
    }
    None
}

fn is_warm() -> bool {
    fs::read_to_string(BATT_TEMP_PATH)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map(|t| t >= WARM_TEMP_DECIC)
        .unwrap_or(false)
}

fn release_boost(has_gpu: bool, has_ddr: bool) {
    if has_gpu {
        let _ = fs::write(GED_BOOST_PATH, GPU_OPP_IDLE);
    }
    if has_ddr {
        let _ = fs::write(DDR_REQ_PATH, DDR_OPP_IDLE);
    }
}

fn apply_boost(has_gpu: bool, has_ddr: bool) -> bool {
    let warm = is_warm();
    let mut ok = false;
    if has_gpu {
        let gpu_opp = if warm { GPU_OPP_WARM } else { GPU_OPP_NORMAL };
        if fs::write(GED_BOOST_PATH, gpu_opp).is_ok() {
            ok = true;
        }
    }
    if has_ddr {
        let ddr_opp = if warm { DDR_OPP_IDLE } else { DDR_OPP_ACTIVE };
        if fs::write(DDR_REQ_PATH, ddr_opp).is_ok() {
            ok = true;
        }
    }
    ok
}

fn run_loop() {
    let has_gpu = match fs::OpenOptions::new().write(true).open(GED_BOOST_PATH) {
        Ok(_) => true,
        Err(e) => {
            logging::error(&format!("mini_urcc: cannot open {GED_BOOST_PATH}: {e}"));
            false
        }
    };
    let has_ddr = match fs::OpenOptions::new().write(true).open(DDR_REQ_PATH) {
        Ok(_) => true,
        Err(e) => {
            logging::error(&format!("mini_urcc: cannot open {DDR_REQ_PATH}: {e}"));
            false
        }
    };
    if !has_gpu && !has_ddr {
        logging::error("mini_urcc: no writable boost nodes (disabled)");
        return;
    }

    let mut found = None;
    for _ in 0..10 {
        if let Some(res) = open_touch_input() {
            found = Some(res);
            break;
        }
        thread::sleep(Duration::from_secs(1));
    }

    let Some((fd, desc)) = found else {
        logging::error("mini_urcc: no touchscreen /dev/input/event* found (disabled)");
        return;
    };

    logging::info(&format!(
        "mini_urcc: active on {desc} (gpu={has_gpu} OPP {GPU_OPP_NORMAL}/{GPU_OPP_WARM}, ddr={has_ddr} OPP {DDR_OPP_ACTIVE}, hold={HOLD_MS}ms)"
    ));

    let mut boosted = false;
    let mut deadline = Instant::now();
    let mut buf = [InputEvent {
        tv_sec: 0,
        tv_usec: 0,
        ev_type: 0,
        code: 0,
        value: 0,
    }; 32];
    let ev_size = mem::size_of::<InputEvent>();

    loop {
        let timeout_ms: libc::c_int = if boosted {
            let now = Instant::now();
            if now >= deadline {
                release_boost(has_gpu, has_ddr);
                boosted = false;
                -1
            } else {
                deadline.duration_since(now).as_millis().clamp(1, HOLD_MS as u128) as libc::c_int
            }
        } else {
            -1 // Infinite kernel sleep: 0.00% idle CPU
        };

        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };

        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            thread::sleep(Duration::from_millis(200));
            continue;
        }

        if rc == 0 {
            if boosted {
                release_boost(has_gpu, has_ddr);
                boosted = false;
            }
            continue;
        }

        if (pfd.revents & libc::POLLIN) != 0 {
            let mut saw_touch_activity = false;
            loop {
                let n = unsafe {
                    libc::read(
                        fd,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len() * ev_size,
                    )
                };
                if n <= 0 {
                    break;
                }
                let count = (n as usize) / ev_size;
                for ev in &buf[..count] {
                    let active = (ev.ev_type == EV_KEY && ev.code == BTN_TOUCH && ev.value == 1)
                        || (ev.ev_type == EV_ABS
                            && (ev.code == ABS_MT_POSITION_X
                                || ev.code == ABS_MT_POSITION_Y
                                || (ev.code == ABS_MT_TRACKING_ID && ev.value >= 0)));
                    if active {
                        saw_touch_activity = true;
                    }
                }
            }

            if saw_touch_activity {
                if !boosted {
                    if apply_boost(has_gpu, has_ddr) {
                        boosted = true;
                    }
                }
                if boosted {
                    deadline = Instant::now() + Duration::from_millis(HOLD_MS);
                }
            }
        }
    }
}

pub fn spawn() {
    let _ = thread::Builder::new()
        .name("touch-mini-urcc".to_string())
        .spawn(run_loop);
}
