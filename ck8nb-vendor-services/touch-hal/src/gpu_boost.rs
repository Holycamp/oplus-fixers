//! OPPO URCC + SchedAssist-style event-driven Touch-to-UX-CPU + GPU + DRAM Wake (CK8nB / CK8n).
//!
//! - Uses `libc::poll()` with infinite timeout (-1) when idle -> 0.00% idle CPU.
//! - On finger touch (`EV_KEY` / `EV_ABS` from `mtk-tpd` / touchscreen `/dev/input/event*`):
//!     * Normal (<= 44.0 C): pin /foreground to big cores (4-7) + UX uclamp 65% + latency_sensitive=1
//!       (SystemUI/Launcher/SurfaceFlinger), /top-app uclamp 65%, GPU OPP 13 (705 MHz), DRAM OPP 2.
//!     * Thermal guard (>= 45.0 C): /foreground 0-7 (no forced pinning), UX uclamp 26%, GPU OPP 18 (634 MHz), DRAM idle (-1).
//! - Re-asserts every 100 ms while active (beats libPowerHal / mtkpower resets).
//! - Holds 350 ms for short taps or 800 ms for flings, then immediately restores
//!   /foreground 0-6, uclamp 0, latency_sensitive 0, GPU OPP 32 (350 MHz), and DRAM idle (-1).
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

const FG_UCLAMP_MIN_PATH: &str = "/dev/cpuctl/foreground/cpu.uclamp.min";
const FG_UCLAMP_LAT_PATH: &str = "/dev/cpuctl/foreground/cpu.uclamp.latency_sensitive";
const TOP_UCLAMP_MIN_PATH: &str = "/dev/cpuctl/top-app/cpu.uclamp.min";
const TOP_UCLAMP_LAT_PATH: &str = "/dev/cpuctl/top-app/cpu.uclamp.latency_sensitive";
const FG_CPUS_PATH: &str = "/dev/cpuset/foreground/cpus";
const FG_CPUS_ACTIVE: &str = "0-7"; // Allow scheduler to place UI on A78 via uclamp without trapping helper threads
const FG_CPUS_WARM: &str = "0-7";   // >= 45.0 C thermal guard: allow scheduler to drop to little cores
const FG_CPUS_IDLE: &str = "0-6";   // Stock idle default: locks out prime core cpu7 when idle

const GPU_OPP_NORMAL: &str = "22"; // 550 MHz (GPU utilization measured 0-48% idle; saves heat & power)
const GPU_OPP_WARM: &str = "26";   // 460 MHz (>= 45.0 C TBAT or >= 72.0 C CPU thermal guard)
const GPU_OPP_IDLE: &str = "32";   // 350 MHz idle floor

const DDR_OPP_ACTIVE: &str = "-1"; // Auto DRAM scaling (avoids forced 3068 MHz heat burn on every swipe)
const DDR_OPP_IDLE: &str = "-1";   // Release DVFSRC request -> 800 MHz idle

// MT6891Z/MT6893 verified cpu_capacity: little (A55)=241 (23.5%), big (A78)=917 (89.6%)
const UX_UCLAMP_NORMAL: &str = "35"; // Cool A78 efficiency sweet spot (>23.5% A55 cap, avoids 2.6 GHz -> 87C -> 437 MHz PPM clamp)
const UX_UCLAMP_WARM: &str = "26";   // >= 45.0 C thermal guard (just above 241 little-core capacity)
const UX_UCLAMP_IDLE: &str = "0";    // Idle -> 0% overhead

const THROTTLE_STOP_TEMP_DECIC: i32 = 450;   // >= 45.0 C throttle
const THROTTLE_RESUME_TEMP_DECIC: i32 = 440; // <= 44.0 C resume full speed
const HOLD_TAP_MS: u64 = 250;                // Short tap/typing ripple (saves battery & temp)
const HOLD_FLING_MS: u64 = 450;              // 120 Hz swipe/fling/blur deceleration tail (prevents heat soak)
const REASSERT_MS: u64 = 100;                // Re-assert every 100ms while active (beats mtkpower/libPowerHal)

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

const CPU_THROTTLE_STOP_MILLIC: i32 = 72_000;   // >= 72.0 C mtktscpu: back off before 83 C PPM 437 MHz clamp
const CPU_THROTTLE_RESUME_MILLIC: i32 = 68_000; // <= 68.0 C mtktscpu: resume normal uclamp=35

fn find_cpu_thermal_path() -> Option<String> {
    for i in 0..40 {
        let tp = format!("/sys/class/thermal/thermal_zone{i}/type");
        if let Ok(name) = fs::read_to_string(&tp) {
            if name.trim() == "mtktscpu" {
                return Some(format!("/sys/class/thermal/thermal_zone{i}/temp"));
            }
        }
    }
    None
}

fn read_cpu_temp_millic() -> Option<i32> {
    use std::sync::OnceLock;
    static CPU_PATH: OnceLock<Option<String>> = OnceLock::new();
    let p = CPU_PATH.get_or_init(find_cpu_thermal_path).as_deref()?;
    fs::read_to_string(p).ok()?.trim().parse::<i32>().ok()
}

fn check_throttled(currently_throttled: bool) -> bool {
    let tbat = fs::read_to_string(BATT_TEMP_PATH)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok());
    let tcpu = read_cpu_temp_millic();
    let hot_bat = tbat.map(|t| t >= THROTTLE_STOP_TEMP_DECIC).unwrap_or(false);
    let hot_cpu = tcpu.map(|t| t >= CPU_THROTTLE_STOP_MILLIC).unwrap_or(false);
    if hot_bat || hot_cpu {
        return true;
    }
    let cool_bat = tbat.map(|t| t <= THROTTLE_RESUME_TEMP_DECIC).unwrap_or(true);
    let cool_cpu = tcpu.map(|t| t <= CPU_THROTTLE_RESUME_MILLIC).unwrap_or(true);
    if cool_bat && cool_cpu {
        return false;
    }
    currently_throttled
}

fn release_boost(has_gpu: bool, has_ddr: bool, has_ux: bool, has_fg_cpus: bool) {
    if has_gpu {
        let _ = fs::write(GED_BOOST_PATH, GPU_OPP_IDLE);
    }
    if has_ddr {
        let _ = fs::write(DDR_REQ_PATH, DDR_OPP_IDLE);
    }
    if has_fg_cpus {
        let _ = fs::write(FG_CPUS_PATH, FG_CPUS_IDLE);
    }
    if has_ux {
        let _ = fs::write(FG_UCLAMP_MIN_PATH, UX_UCLAMP_IDLE);
        let _ = fs::write(FG_UCLAMP_LAT_PATH, "0");
        let _ = fs::write(TOP_UCLAMP_MIN_PATH, UX_UCLAMP_IDLE);
        let _ = fs::write(TOP_UCLAMP_LAT_PATH, "0");
    }
}

fn apply_boost(has_gpu: bool, has_ddr: bool, has_ux: bool, has_fg_cpus: bool, warm: bool) -> bool {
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
    if has_fg_cpus {
        let fg_cpus = if warm { FG_CPUS_WARM } else { FG_CPUS_ACTIVE };
        if fs::write(FG_CPUS_PATH, fg_cpus).is_ok() {
            ok = true;
        }
    }
    if has_ux {
        let ux_min = if warm { UX_UCLAMP_WARM } else { UX_UCLAMP_NORMAL };
        if fs::write(FG_UCLAMP_MIN_PATH, ux_min).is_ok() {
            ok = true;
        }
        let _ = fs::write(FG_UCLAMP_LAT_PATH, "1");
        if fs::write(TOP_UCLAMP_MIN_PATH, ux_min).is_ok() {
            ok = true;
        }
        let _ = fs::write(TOP_UCLAMP_LAT_PATH, "1");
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
    let has_fg_cpus = match fs::OpenOptions::new().write(true).open(FG_CPUS_PATH) {
        Ok(_) => true,
        Err(e) => {
            logging::error(&format!("mini_urcc: cannot open {FG_CPUS_PATH}: {e}"));
            false
        }
    };
    let has_ux = match fs::OpenOptions::new().write(true).open(FG_UCLAMP_MIN_PATH) {
        Ok(_) => true,
        Err(e) => {
            logging::error(&format!("mini_urcc: cannot open {FG_UCLAMP_MIN_PATH}: {e}"));
            false
        }
    };
    if !has_gpu && !has_ddr && !has_ux && !has_fg_cpus {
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
        "mini_urcc: active on {desc} (gpu={has_gpu} OPP {GPU_OPP_NORMAL}/{GPU_OPP_WARM}, ddr={has_ddr} OPP {DDR_OPP_ACTIVE}, fg_cpus={has_fg_cpus} {FG_CPUS_ACTIVE}/{FG_CPUS_WARM}->{FG_CPUS_IDLE}, ux={has_ux} uclamp {UX_UCLAMP_NORMAL}/{UX_UCLAMP_WARM}, throttle>=45C/resume<=44C, hold={HOLD_TAP_MS}/{HOLD_FLING_MS}ms)"
    ));

    let mut boosted = false;
    let mut boosted_warm = false;
    let mut move_events: u32 = 0;
    let mut last_temp_check = Instant::now();
    let mut last_apply = Instant::now();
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
                release_boost(has_gpu, has_ddr, has_ux, has_fg_cpus);
                boosted = false;
                -1
            } else {
                if now.duration_since(last_apply) >= Duration::from_millis(REASSERT_MS) {
                    let _ = apply_boost(has_gpu, has_ddr, has_ux, has_fg_cpus, boosted_warm);
                    last_apply = now;
                }
                let rem = deadline.duration_since(now).as_millis();
                rem.min(REASSERT_MS as u128).clamp(1, HOLD_FLING_MS as u128) as libc::c_int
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
                let now = Instant::now();
                if now >= deadline {
                    release_boost(has_gpu, has_ddr, has_ux, has_fg_cpus);
                    boosted = false;
                } else if now.duration_since(last_apply) >= Duration::from_millis(REASSERT_MS) {
                    let _ = apply_boost(has_gpu, has_ddr, has_ux, has_fg_cpus, boosted_warm);
                    last_apply = now;
                }
            }
            continue;
        }

        if (pfd.revents & libc::POLLIN) != 0 {
            let mut saw_touch_activity = false;
            let mut saw_finger_up = false;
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
                    if ev.ev_type == EV_KEY && ev.code == BTN_TOUCH {
                        if ev.value == 1 {
                            move_events = 0;
                            saw_touch_activity = true;
                        } else if ev.value == 0 {
                            saw_finger_up = true;
                        }
                    } else if ev.ev_type == EV_ABS {
                        if ev.code == ABS_MT_POSITION_X || ev.code == ABS_MT_POSITION_Y {
                            move_events = move_events.saturating_add(1);
                            saw_touch_activity = true;
                        } else if ev.code == ABS_MT_TRACKING_ID && ev.value >= 0 {
                            saw_touch_activity = true;
                        }
                    }
                }
            }

            if saw_touch_activity {
                let now = Instant::now();
                if !boosted {
                    let warm = check_throttled(boosted_warm);
                    last_temp_check = now;
                    if apply_boost(has_gpu, has_ddr, has_ux, has_fg_cpus, warm) {
                        boosted = true;
                        boosted_warm = warm;
                        last_apply = now;
                    }
                } else {
                    if now.duration_since(last_temp_check) >= Duration::from_secs(3) {
                        boosted_warm = check_throttled(boosted_warm);
                        last_temp_check = now;
                    }
                    if now.duration_since(last_apply) >= Duration::from_millis(REASSERT_MS) {
                        let _ = apply_boost(has_gpu, has_ddr, has_ux, has_fg_cpus, boosted_warm);
                        last_apply = now;
                    }
                }
                if boosted {
                    let hold = if move_events >= 3 { HOLD_FLING_MS } else { HOLD_TAP_MS };
                    deadline = now + Duration::from_millis(hold);
                }
            } else if saw_finger_up && boosted {
                let now = Instant::now();
                let hold = if move_events >= 3 { HOLD_FLING_MS } else { HOLD_TAP_MS };
                let target = now + Duration::from_millis(hold);
                if target < deadline {
                    deadline = target;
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
