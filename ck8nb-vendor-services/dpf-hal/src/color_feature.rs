// vendor.oplus.hardware.displaycolorfeature.IDisplayColorFeature/default
// Native Rust port of Xia-s-Projekt/oplus-displaycolorfeature-hal merged into dpf-hal:
// applies GameSpace filter parameters via SurfaceFlinger transaction 1015 (4x4 color matrix)
// and MediaTek PQ sharpness properties, with zero external vendor .so dependencies.
use crate::bindings::IDisplayColorFeature;
use crate::logging;
use rsbinder::{BinderResult, Interface};
use std::fs;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub const SERVICE_NAME: &str =
    "vendor.oplus.hardware.displaycolorfeature.IDisplayColorFeature/default";

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TRANSFORM_LOCK: Mutex<()> = Mutex::new(());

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

    // 1. Saturation factor S: 0 -> 1.0, range [0.3 .. 1.7], clamped [0.0 .. 3.0]
    let s = (1.0f32 + (p1 as f32 / 50.0) * 0.7).clamp(0.0, 3.0);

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

    // 2. Tone (Hue rotation): p0 in [-100 .. +100] -> +/- 45 deg (+/- pi/4)
    let theta = (p0 as f32 / 100.0) * (std::f32::consts::PI / 4.0);
    let cos_t = theta.cos();
    let sin_t = theta.sin();

    let h00 = RW + cos_t * (1.0 - RW) - sin_t * RW;
    let h01 = GW - cos_t * GW - sin_t * GW;
    let h02 = BW - cos_t * BW + sin_t * (1.0 - BW);

    let h10 = RW - cos_t * RW + sin_t * 0.143;
    let h11 = GW + cos_t * (1.0 - GW) + sin_t * 0.140;
    let h12 = BW - cos_t * BW - sin_t * 0.283;

    let h20 = RW - cos_t * RW - sin_t * (1.0 - RW);
    let h21 = GW - cos_t * GW + sin_t * GW;
    let h22 = BW + cos_t * (1.0 - BW) + sin_t * BW;

    // M_color = M_sat * M_hue
    let c00 = s00 * h00 + s01 * h10 + s02 * h20;
    let c01 = s00 * h01 + s01 * h11 + s02 * h21;
    let c02 = s00 * h02 + s01 * h12 + s02 * h22;

    let c10 = s10 * h00 + s11 * h10 + s12 * h20;
    let c11 = s10 * h01 + s11 * h11 + s12 * h21;
    let c12 = s10 * h02 + s11 * h12 + s12 * h22;

    let c20 = s20 * h00 + s21 * h10 + s22 * h20;
    let c21 = s20 * h01 + s21 * h11 + s22 * h21;
    let c22 = s20 * h02 + s21 * h12 + s22 * h22;

    // 3. Contrast factor C
    let c = (1.0f32 + (p2 as f32 / 12.0) * 0.35).clamp(0.1, 2.5);

    // 4. Brightness factor B_scale
    let b_scale = (1.0f32 + (p3 as f32 / 100.0) * 0.4).clamp(0.2, 2.5);

    let scale = c * b_scale;
    let offset = 0.5 * (1.0 - c) * b_scale;

    // SurfaceFlinger column-major mat4
    [
        c00 * scale,
        c10 * scale,
        c20 * scale,
        0.0,
        c01 * scale,
        c11 * scale,
        c21 * scale,
        0.0,
        c02 * scale,
        c12 * scale,
        c22 * scale,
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
        0 => Some(("default (off)", None, 0)),
        100 => Some(("color_enhancement_off", None, 0)),
        // 1: Tactical Enhancement (FPS Vision) - high clarity, shadow lift, crisp contrast
        1 => Some((
            "tactical_enhancement",
            Some(calculate_matrix_from_params(&[0, 1, -4, 14, 5, 16, 70])),
            70,
        )),
        // 2: Arena Vision (fenghuo_huijuan / MOBA) - punchy vivid colors
        2 => Some((
            "arena_vision",
            Some(calculate_matrix_from_params(&[0, 1, 0, 26, 4, 8, 50])),
            50,
        )),
        // 3: Fantasy Vision - rich vibrant saturation pop
        3 => Some((
            "fantasy_vision",
            Some(calculate_matrix_from_params(&[0, 1, -6, 36, 5, 6, 40])),
            40,
        )),
        // 4: Dreamland / Beauty Lens - soft warm glow
        4 => Some((
            "dreamland_roaming",
            Some(calculate_matrix_from_params(&[0, 1, 10, 14, -2, 12, 0])),
            0,
        )),
        // 5: Ultra HD - sharp contrast & clarity
        5 => Some((
            "ultra_hd",
            Some(calculate_matrix_from_params(&[0, 1, 0, 12, 6, 6, 85])),
            85,
        )),
        // 6: Bright - exposure & shadow boost
        6 => Some((
            "bright",
            Some(calculate_matrix_from_params(&[0, 1, 0, 8, -1, 34, 20])),
            20,
        )),
        // 7: Film - warm cinematic tone + deeper shadows
        7 => Some((
            "film",
            Some(calculate_matrix_from_params(&[0, 1, 12, -12, 7, -6, 15])),
            15,
        )),
        // 8: Reverse Color (exact RGB inversion)
        8 => Some((
            "reverse_color",
            Some([
                -1.0, 0.0, 0.0, 0.0,
                 0.0, -1.0, 0.0, 0.0,
                 0.0, 0.0, -1.0, 0.0,
                 1.0, 1.0, 1.0, 1.0,
            ]),
            0,
        )),
        // 9: Night Vision (green phosphor luminance + dark lift)
        9 => Some((
            "night_vision",
            Some([
                0.10, 0.38, 0.05, 0.0,
                0.25, 1.18, 0.15, 0.0,
                0.05, 0.24, 0.10, 0.0,
                0.00, 0.07, 0.00, 1.0,
            ]),
            40,
        )),
        // 101: Color Enhancement ON
        101 => Some((
            "color_enhancement_on",
            Some(calculate_matrix_from_params(&[0, 1, 0, 24, 4, 6, 50])),
            50,
        )),
        _ => None,
    }
}

fn apply_game_filter_mode(mode: i32) {
    let Some((name, matrix, sharp)) = preset_matrix_for_mode(mode) else {
        logging::info(&format!("gf2: unknown gameFilterMode={mode}, ignoring"));
        return;
    };
    let seq = SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        // Brief 15ms coalesce so back-to-back 100->6 transitions only invoke SurfaceFlinger once
        std::thread::sleep(std::time::Duration::from_millis(15));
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
        let Some(ss_pid) = find_system_server_pid() else {
            std::thread::sleep(std::time::Duration::from_secs(2));
            continue;
        };
        let Some(fd) = open_system_logdr_for_pid(ss_pid) else {
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        };
        logging::info(&format!(
            "gf2: game_filter_watch active (system lids=3, system_server pid={ss_pid})"
        ));
        loop {
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if n <= 0 {
                break;
            }
            let pkt = &buf[..n as usize];
            if let Some(mode) = parse_game_filter_mode(pkt) {
                apply_game_filter_mode(mode);
            }
        }
        unsafe { libc::close(fd) };
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}
