// vendor.oplus.hardware.displaycolorfeature.IDisplayColorFeature/default
// Native Rust port of Xia-s-Projekt/oplus-displaycolorfeature-hal merged into dpf-hal:
// applies GameSpace filter parameters via SurfaceFlinger transaction 1015 (4x4 color matrix)
// and MediaTek PQ sharpness properties, with zero external vendor .so dependencies.
use crate::bindings::IDisplayColorFeature;
use crate::logging;
use rsbinder::{BinderResult, Interface};
use std::fs;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

pub const SERVICE_NAME: &str =
    "vendor.oplus.hardware.displaycolorfeature.IDisplayColorFeature/default";

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static LAST_GF_MODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static TRANSFORM_LOCK: Mutex<()> = Mutex::new(());
static GF_SCREEN_STATE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
static GF_ACTIVE_FD: AtomicI32 = AtomicI32::new(-1);

/// Called by `main.rs` when display enters/exits screen-off so the `system_server`
/// logdr watcher closes its socket and sleeps with 0 wakeups while the screen is off.
pub fn notify_screen_off(screen_off: bool) {
    let (lock, cvar) = &GF_SCREEN_STATE;
    let mut off = lock.lock().unwrap_or_else(|e| e.into_inner());
    if *off == screen_off {
        return;
    }
    *off = screen_off;
    if screen_off {
        let fd = GF_ACTIVE_FD.load(Ordering::SeqCst);
        if fd >= 0 {
            unsafe {
                libc::shutdown(fd, libc::SHUT_RDWR);
            }
        }
    } else {
        cvar.notify_all();
    }
}

pub struct Dcf;

impl Interface for Dcf {}

impl IDisplayColorFeature for Dcf {
    fn getDisplayColorFeatureValue(
        &self,
        feature_type: i32,
        values: &mut Vec<i32>,
    ) -> BinderResult<i32> {
        logging::info(&format!("dcf: getDisplayColorFeatureValue type={feature_type}"));
        values.clear();
        Ok(0)
    }

    fn setDisplayColorFeatureValue(
        &self,
        feature_type: i32,
        values: &[i32],
    ) -> BinderResult<i32> {
        logging::info(&format!(
            "dcf: setDisplayColorFeatureValue type={feature_type} count={} values={values:?}",
            values.len()
        ));
        let seq = SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
        let values_copy = values.to_vec();
        std::thread::spawn(move || {
            apply_color_tune_async(feature_type, &values_copy, seq);
        });
        Ok(0)
    }
}

fn execute_surfaceflinger_transform(enable: bool, matrix: Option<&[f32; 16]>) {
    let _guard = match TRANSFORM_LOCK.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };

    let mut cmd = Command::new("/system/bin/service");
    cmd.args(["call", "SurfaceFlinger", "1015"]);
    if !enable || matrix.is_none() {
        cmd.args(["i32", "0"]);
        logging::info("dcf: clearing SurfaceFlinger color transform (1015 i32 0)");
    } else if let Some(m) = matrix {
        cmd.args(["i32", "1"]);
        for &val in m.iter() {
            cmd.arg("f");
            cmd.arg(format!("{val:.4}"));
        }
        logging::info("dcf: applying SurfaceFlinger color transform (1015 i32 1)");
    }

    match cmd.stdin(Stdio::null()).output() {
        Ok(out) => {
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                logging::error(&format!(
                    "dcf: SurfaceFlinger 1015 exit={} stderr={} stdout={}",
                    out.status,
                    err.trim(),
                    stdout.trim()
                ));
            }
        }
        Err(e) => {
            logging::error(&format!("dcf: SurfaceFlinger 1015 exec failed: {e}"));
        }
    }
}

fn set_prop(key: &str, val: &str) {
    let _ = Command::new("/system/bin/setprop")
        .args([key, val])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn apply_sharpness(p4_sharpness: i32) {
    let (idx, ultrares) = if p4_sharpness > 50 {
        (4, p4_sharpness)
    } else if p4_sharpness > 0 {
        (3, p4_sharpness)
    } else if p4_sharpness == 0 {
        (2, 0)
    } else if p4_sharpness < -50 {
        (0, 0)
    } else {
        (1, 0)
    };

    set_prop("persist.vendor.sys.pq.shp.idx", &idx.to_string());
    set_prop(
        "persist.vendor.sys.pq.ultrares.strength",
        &ultrares.to_string(),
    );
    set_prop(
        "persist.vendor.sys.pq.shp.strength",
        &p4_sharpness.to_string(),
    );
}

fn calculate_matrix_from_params(values: &[i32]) -> [f32; 16] {
    let (p0, p1, p2, p3, p4) = if values.len() >= 7 {
        (values[2], values[3], values[4], values[5], values[6])
    } else {
        (0, 0, 0, 0, 0)
    };

    logging::info(&format!(
        "dcf: matrix params tone={p0} sat={p1} contrast={p2} bright={p3} sharp={p4}"
    ));

    apply_sharpness(p4);

    // 1. Saturation factor S: 0 -> 1.0, toned down so presets stay natural
    let s = (1.0f32 + (p1 as f32 / 50.0) * 0.45).clamp(0.0, 2.2);

    // Rec.709 luminance weights
    const RW: f32 = 0.2126;
    const GW: f32 = 0.7152;
    const BW: f32 = 0.0722;

    let s00 = (1.0 - s) * RW + s;
    let s01 = (1.0 - s) * GW;
    let s02 = (1.0 - s) * BW;

    let s10 = (1.0 - s) * RW;
    let s11 = (1.0 - s) * GW + s;
    let s12 = (1.0 - s) * BW;

    let s20 = (1.0 - s) * RW;
    let s21 = (1.0 - s) * GW;
    let s22 = (1.0 - s) * BW + s;

    // 2. Tone (Color temperature warm/cool): p0 in [-100 .. +100]
    let t = (p0 as f32 / 100.0).clamp(-1.0, 1.0);
    let r_gain = (1.0 + t * 0.12).clamp(0.75, 1.25);
    let g_gain = (1.0 + t * 0.02).clamp(0.90, 1.10);
    let b_gain = (1.0 - t * 0.14).clamp(0.75, 1.25);

    // 3. Contrast factor C (gentle)
    let c = (1.0f32 + (p2 as f32 / 12.0) * 0.22).clamp(0.5, 1.6);

    // 4. Brightness factor B_scale (gentle)
    let b_scale = (1.0f32 + (p3 as f32 / 100.0) * 0.30).clamp(0.6, 1.5);

    let scale = c * b_scale;
    let offset = 0.5 * (1.0 - c) * b_scale;

    // SurfaceFlinger column-major mat4
    [
        s00 * r_gain * scale,
        s10 * g_gain * scale,
        s20 * b_gain * scale,
        0.0,
        s01 * r_gain * scale,
        s11 * g_gain * scale,
        s21 * b_gain * scale,
        0.0,
        s02 * r_gain * scale,
        s12 * g_gain * scale,
        s22 * b_gain * scale,
        0.0,
        offset,
        offset,
        offset,
        1.0,
    ]
}

fn load_matrix_from_xml(path: &str) -> Option<[f32; 16]> {
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        if line.contains("matrix") || line.contains("color_matrix") {
            let start = line.find(|ch: char| ch.is_ascii_digit() || ch == '-')?;
            let slice = &line[start..];
            let mut vals = [0.0f32; 16];
            let mut count = 0usize;
            for tok in slice.split(|ch: char| ch == ',' || ch == '<' || ch == '"' || ch.is_whitespace()) {
                if tok.is_empty() {
                    continue;
                }
                if let Ok(v) = tok.parse::<f32>() {
                    vals[count] = v;
                    count += 1;
                    if count == 16 {
                        vals[3] = 0.0;
                        vals[7] = 0.0;
                        vals[11] = 0.0;
                        vals[15] = 1.0;
                        return Some(vals);
                    }
                } else if count > 0 {
                    break;
                }
            }
        }
    }
    None
}

fn apply_color_tune_async(type_int: i32, values: &[i32], seq: u64) {
    if seq < SEQUENCE.load(Ordering::SeqCst) {
        return;
    }

    // Handle sharpness call from SurfaceFlinger handleSharpness (0x1000 / 4096)
    if type_int == 0x1000 {
        if let Some(&v0) = values.first() {
            apply_sharpness(v0);
        }
        return;
    }

    if values.is_empty() {
        execute_surfaceflinger_transform(false, None);
        apply_sharpness(0);
        return;
    }

    let status = values.get(1).copied().unwrap_or(1);
    if status == 0 {
        logging::info("dcf: status=0 -> clearing game color filter");
        execute_surfaceflinger_transform(false, None);
        apply_sharpness(0);
        return;
    }

    const XML_PATHS: [&str; 3] = [
        "/data/system/game_color_space.xml",
        "/vendor/etc/game_color_space.xml",
        "/my_product/etc/game_color_space.xml",
    ];

    let mut matrix = None;
    for p in XML_PATHS {
        if let Some(m) = load_matrix_from_xml(p) {
            logging::info(&format!("dcf: loaded custom matrix from {p}"));
            matrix = Some(m);
            break;
        }
    }

    let final_matrix = matrix.unwrap_or_else(|| calculate_matrix_from_params(values));

    if seq < SEQUENCE.load(Ordering::SeqCst) {
        return;
    }

    execute_surfaceflinger_transform(true, Some(&final_matrix));
}

// ---- ColorOS 17 Game Filters 2.0 (OPlusRefreshRateService setGameFilter bridge) ----

fn preset_matrix_for_mode(mode: i32) -> Option<(&'static str, Option<[f32; 16]>, i32)> {
    match mode {
        0 => Some(("original (off)", None, 0)),
        100 => Some(("color_enhancement_off", None, 0)),
        // 101: Color Enhancement ON (clean everyday vibrancy)
        101 => Some((
            "color_enhancement_on",
            Some(calculate_matrix_from_params(&[0, 1, 0, 16, 2, 4, 40])),
            40,
        )),
        // Verified ColorOS 17 Game Filters 2.0 carousel order:
        // 3=FPS vision, 2=Arena vision, 9=Fantasy vision, 1=Beauty lens,
        // 4=Ultra HD, 6=Vivid, 7=Film Grain (B&W), 5=Invert, 8=Night Vision
        3 => Some((
            "fps_vision",
            Some(calculate_matrix_from_params(&[0, 1, -10, 10, 3, 14, 65])),
            65,
        )),
        2 => Some((
            "arena_vision",
            Some(calculate_matrix_from_params(&[0, 1, 0, 18, 3, 6, 45])),
            45,
        )),
        9 => Some((
            "fantasy_vision",
            Some(calculate_matrix_from_params(&[0, 1, 12, 26, 3, 6, 35])),
            35,
        )),
        1 => Some((
            "beauty_lens",
            Some(calculate_matrix_from_params(&[0, 1, 20, 8, -1, 10, 0])),
            0,
        )),
        4 => Some((
            "ultra_hd",
            Some(calculate_matrix_from_params(&[0, 1, 0, 10, 4, 4, 80])),
            80,
        )),
        6 => Some((
            "vivid",
            Some(calculate_matrix_from_params(&[0, 1, 0, 28, 3, 8, 30])),
            30,
        )),
        // 7: Film Grain (monochrome B&W with subtle contrast)
        7 => Some((
            "film_grain",
            Some([
                0.238, 0.238, 0.238, 0.0,
                0.801, 0.801, 0.801, 0.0,
                0.081, 0.081, 0.081, 0.0,
                -0.04, -0.04, -0.04, 1.0,
            ]),
            25,
        )),
        // 5: Invert (exact RGB inversion)
        5 => Some((
            "invert",
            Some([
                -1.0, 0.0, 0.0, 0.0,
                 0.0, -1.0, 0.0, 0.0,
                 0.0, 0.0, -1.0, 0.0,
                 1.0, 1.0, 1.0, 1.0,
            ]),
            0,
        )),
        // 8: Night Vision (green phosphor luminance + dark lift)
        8 => Some((
            "night_vision",
            Some([
                0.10, 0.35, 0.05, 0.0,
                0.22, 1.15, 0.14, 0.0,
                0.05, 0.22, 0.10, 0.0,
                0.00, 0.05, 0.00, 1.0,
            ]),
            40,
        )),
        _ => None,
    }
}

fn apply_game_filter_mode(mode: i32) {
    let Some((name, matrix, sharp)) = preset_matrix_for_mode(mode) else {
        logging::info(&format!("gf2: unknown gameFilterMode={mode}, ignoring"));
        return;
    };
    if LAST_GF_MODE.swap(mode, Ordering::SeqCst) == mode {
        return;
    }
    let seq = SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        // 35ms coalesce so rapid taps or back-to-back 100->0 transitions settle cleanly
        std::thread::sleep(std::time::Duration::from_millis(35));
        if seq < SEQUENCE.load(Ordering::SeqCst) {
            return;
        }
        logging::info(&format!("gf2: applying mode={mode} ({name})"));
        match matrix {
            Some(m) => {
                apply_sharpness(sharp);
                execute_surfaceflinger_transform(true, Some(&m));
            }
            None => {
                execute_surfaceflinger_transform(false, None);
                apply_sharpness(0);
            }
        }
    });
}

fn find_system_server_pid() -> Option<i32> {
    let entries = fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<i32>() else {
            continue;
        };
        let cmdline_path = format!("/proc/{pid}/cmdline");
        if let Ok(bytes) = fs::read(&cmdline_path) {
            let cmd = bytes.split(|&b| b == 0).next().unwrap_or(&[]);
            if cmd == b"system_server" {
                return Some(pid);
            }
        }
    }
    None
}

fn open_system_logdr_for_pid(pid: i32) -> Option<i32> {
    let sock_types = [
        libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
        libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
    ];
    // lids=3 = LOG_ID_SYSTEM (where system_server's Slog / OPlusRefreshRateService logs), filtered to system_server PID
    let req_str = format!("stream tail=1 lids=3 pid={pid}");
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
            let addr_len =
                (std::mem::size_of::<libc::sa_family_t>() + path.len()) as libc::socklen_t;
            if libc::connect(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                addr_len,
            ) == 0
                && libc::write(fd, req.as_ptr() as *const libc::c_void, req.len())
                    == req.len() as isize
            {
                return Some(fd);
            }
            libc::close(fd);
        }
    }
    None
}

fn parse_game_filter_mode(pkt: &[u8]) -> Option<i32> {
    const NEEDLE: &[u8] = b"setGameFilter gameFilterMode: ";
    let pos = pkt.windows(NEEDLE.len()).position(|w| w == NEEDLE)?;
    let rest = &pkt[pos + NEEDLE.len()..];
    let mut end = 0usize;
    if end < rest.len() && rest[end] == b'-' {
        end += 1;
    }
    while end < rest.len() && rest[end].is_ascii_digit() {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    std::str::from_utf8(&rest[..end]).ok()?.parse::<i32>().ok()
}

pub fn start_game_filter_watch() {
    let mut buf = vec![0u8; 8192];
    loop {
        {
            let (lock, cvar) = &GF_SCREEN_STATE;
            let mut off = lock.lock().unwrap_or_else(|e| e.into_inner());
            while *off {
                off = cvar.wait(off).unwrap_or_else(|e| e.into_inner());
            }
        }
        let Some(ss_pid) = find_system_server_pid() else {
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };
        let Some(fd) = open_system_logdr_for_pid(ss_pid) else {
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        };
        GF_ACTIVE_FD.store(fd, Ordering::SeqCst);
        logging::info(&format!(
            "gf2: game_filter_watch active (system lids=3, system_server pid={ss_pid})"
        ));
        loop {
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if n <= 0 {
                break;
            }
            let pkt = &buf[..n as usize];
            if pkt.len() >= 32 {
                if let Some(mode) = parse_game_filter_mode(pkt) {
                    apply_game_filter_mode(mode);
                }
            }
        }
        GF_ACTIVE_FD.store(-1, Ordering::SeqCst);
        unsafe { libc::close(fd) };
        // If exited due to screen-off, loop straight back to Condvar::wait without extra sleep
        let is_off = *GF_SCREEN_STATE.0.lock().unwrap_or_else(|e| e.into_inner());
        if !is_off {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
}
