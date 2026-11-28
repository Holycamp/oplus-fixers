//! Pure-Rust Dual-Neural Face Recognition + Anti-Spoofing Engine (v5).
//! - Model 1: OpenCV SFace (`/vendor/etc/ck8nb_face/sface.onnx`, Apache 2.0, 112x112 BGR -> 128-D embedding).
//! - Model 2: MiniFASNetV2 (`/vendor/etc/ck8nb_face/liveness.onnx`, MIT/Apache 2.0, 2.7x 80x80 BGR -> 3-class liveness).
//! - Blocks printed photos and phone-screen spoofs, rejects blurry frames (2D Laplacian),
//!   and supports up to 5 enrolled faces per user (`/data/vendor_de/<userId>/facedata/sface_<id>.bin`).

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use tract_onnx::prelude::*;

use crate::camera_ndk::YuvFrame;
use crate::{log_err, log_info};

pub const EMBED_DIM: usize = 128;
pub const MAX_FACES_PER_USER: i32 = 5;
pub const ENROLL_SAMPLES: usize = 6;

const SFACE_MODEL_PATH: &str = "/vendor/etc/ck8nb_face/sface.onnx";
const LIVENESS_MODEL_PATH: &str = "/vendor/etc/ck8nb_face/liveness.onnx";
const MAGIC: &[u8; 4] = b"CK8N";
const VERSION: u32 = 4;
const DEFAULT_THRESHOLD: f32 = 0.42;
const DEFAULT_LIVENESS_THRESHOLD: f32 = 0.55;
const MIN_LAPLACIAN_VAR: f32 = 22.0;

static SFACE_MODEL: OnceLock<Option<Arc<TypedRunnableModel>>> = OnceLock::new();
static LIVENESS_MODEL: OnceLock<Option<Arc<TypedRunnableModel>>> = OnceLock::new();

pub fn init_neural_models() -> bool {
    let sface_ok = SFACE_MODEL
        .get_or_init(|| {
            log_info(&format!("loading SFace ONNX model from {SFACE_MODEL_PATH}..."));
            let res = tract_onnx::onnx()
                .model_for_path(SFACE_MODEL_PATH)
                .and_then(|m| m.with_input_fact(0, f32::fact([1, 3, 112, 112]).into()))
                .and_then(|m| m.into_optimized())
                .and_then(|m| m.into_runnable());
            match res {
                Ok(plan) => {
                    log_info("SFace neural model loaded and optimized cleanly");
                    Some(plan)
                }
                Err(e) => {
                    log_err(&format!("failed to load {SFACE_MODEL_PATH}: {e}"));
                    None
                }
            }
        })
        .is_some();

    let _ = LIVENESS_MODEL.get_or_init(|| {
        if !std::path::Path::new(LIVENESS_MODEL_PATH).exists() {
            log_info("liveness.onnx not present; anti-spoofing CNN disabled");
            return None;
        }
        log_info(&format!("loading MiniFASNetV2 liveness model from {LIVENESS_MODEL_PATH}..."));
        let res = tract_onnx::onnx()
            .model_for_path(LIVENESS_MODEL_PATH)
            .and_then(|m| m.with_input_fact(0, f32::fact([1, 3, 80, 80]).into()))
            .and_then(|m| m.into_optimized())
            .and_then(|m| m.into_runnable());
        match res {
            Ok(plan) => {
                log_info("MiniFASNetV2 anti-spoofing model loaded and optimized cleanly");
                Some(plan)
            }
            Err(e) => {
                log_err(&format!("failed to load {LIVENESS_MODEL_PATH}: {e}"));
                None
            }
        }
    });

    sface_ok
}

#[derive(Copy, Clone, Debug)]
struct FaceBox {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    cx: f32,
    cy: f32,
    half: f32,
    uw: usize,
    uh: usize,
}

pub enum DetectResult {
    Good([f32; EMBED_DIM], f32), // (embedding, liveness_score)
    Spoof(f32),
    ModelMissing,
    TooDark,
    TooBright,
    TooBlurry,
    NoFace,
    TooSmall,
}

#[inline]
fn sample_upright(frame: &YuvFrame, ux: usize, uy: usize) -> (u8, u8, u8) {
    let (sx, sy) = match frame.sensor_orientation {
        90 => (uy, frame.height - 1 - ux),
        270 => (frame.width - 1 - uy, ux),
        180 => (frame.width - 1 - ux, frame.height - 1 - uy),
        _ => (ux, uy),
    };
    let yi = sy * frame.y_row_stride + sx;
    let y = frame.y.get(yi).copied().unwrap_or(0);
    let cx = sx >> 1;
    let cy = sy >> 1;
    let ui = cy * frame.u_row_stride + cx * frame.u_pixel_stride;
    let vi = cy * frame.v_row_stride + cx * frame.v_pixel_stride;
    let cb = frame.u.get(ui).copied().unwrap_or(128);
    let cr = frame.v.get(vi).copied().unwrap_or(128);
    (y, cb, cr)
}

#[inline]
fn upright_dims(frame: &YuvFrame) -> (usize, usize) {
    match frame.sensor_orientation {
        90 | 270 => (frame.height, frame.width),
        _ => (frame.width, frame.height),
    }
}

/// Locates a sharp upright face, verifies liveness (anti-photo/screen spoof), and runs SFace ONNX.
pub fn analyze_frame(frame: &YuvFrame, check_liveness: bool) -> DetectResult {
    let (uw, uh) = upright_dims(frame);
    if uw < 120 || uh < 120 {
        return DetectResult::NoFace;
    }

    let step = 4usize;
    let x_start = uw / 10;
    let x_end = uw - uw / 10;
    let y_start = uh / 10;
    let y_end = uh - uh / 10;

    let mut y_sum: u64 = 0;
    let mut total_pts: u64 = 0;
    let mut skin_pts: u64 = 0;
    let mut sum_x: u64 = 0;
    let mut sum_y: u64 = 0;
    let mut sum_x2: u64 = 0;
    let mut sum_y2: u64 = 0;

    let mut py = y_start;
    while py < y_end {
        let mut px = x_start;
        while px < x_end {
            let (y, cb, cr) = sample_upright(frame, px, py);
            y_sum += y as u64;
            total_pts += 1;
            if (32..=242).contains(&y) && (75..=132).contains(&cb) && (130..=178).contains(&cr) {
                skin_pts += 1;
                sum_x += px as u64;
                sum_y += py as u64;
                sum_x2 += (px as u64) * (px as u64);
                sum_y2 += (py as u64) * (py as u64);
            }
            px += step;
        }
        py += step;
    }

    if total_pts == 0 {
        return DetectResult::NoFace;
    }
    let mean_y = (y_sum / total_pts) as u32;
    if mean_y < 22 {
        return DetectResult::TooDark;
    }
    if mean_y > 242 {
        return DetectResult::TooBright;
    }
    if skin_pts * 100 < total_pts * 6 {
        return DetectResult::NoFace;
    }

    let cx = (sum_x as f32) / (skin_pts as f32);
    let cy = (sum_y as f32) / (skin_pts as f32);
    let var_x = ((sum_x2 as f32) / (skin_pts as f32) - cx * cx).max(1.0);
    let var_y = ((sum_y2 as f32) / (skin_pts as f32) - cy * cy).max(1.0);
    let half = (var_x.sqrt().max(var_y.sqrt()) * 1.85)
        .clamp((uw.min(uh) as f32) * 0.16, (uw.min(uh) as f32) * 0.44);

    if half * 2.0 < (uw.min(uh) as f32) * 0.22 {
        return DetectResult::TooSmall;
    }

    let x0 = (cx - half).max(0.0) as usize;
    let y0 = (cy - half).max(0.0) as usize;
    let x1 = (cx + half).min((uw - 1) as f32) as usize;
    let y1 = (cy + half).min((uh - 1) as f32) as usize;
    if x1 <= x0 + 48 || y1 <= y0 + 48 {
        return DetectResult::TooSmall;
    }

    let fbox = FaceBox {
        x0,
        y0,
        x1,
        y1,
        cx,
        cy,
        half,
        uw,
        uh,
    };
    run_neural_pipeline(frame, fbox, check_liveness)
}

/// Runs MiniFASNetV2 (2.7x context crop -> 80x80 BGR) and returns P(real_face) in [0, 1].
fn run_liveness(frame: &YuvFrame, b: FaceBox) -> Option<f32> {
    let plan = LIVENESS_MODEL.get()?.as_ref()?;
    const M: usize = 80;
    // 2.7x context scale around face center so MiniFASNetV2 sees screen bezels / paper edges.
    let ctx_half = (b.half * 1.35).min((b.uw.min(b.uh) as f32) * 0.5);
    let lx0 = (b.cx - ctx_half).max(0.0);
    let ly0 = (b.cy - ctx_half).max(0.0);
    let lx1 = (b.cx + ctx_half).min((b.uw - 1) as f32);
    let ly1 = (b.cy + ctx_half).min((b.uh - 1) as f32);
    let bw = (lx1 - lx0).max(1.0);
    let bh = (ly1 - ly0).max(1.0);

    let plane = M * M;
    let mut bgr = vec![0f32; 3 * plane];
    for j in 0..M {
        let uy = (ly0 + ((j as f32 + 0.5) * bh) / M as f32).min((b.uh - 1) as f32) as usize;
        for i in 0..M {
            let ux = (lx0 + ((i as f32 + 0.5) * bw) / M as f32).min((b.uw - 1) as f32) as usize;
            let (y, cb, cr) = sample_upright(frame, ux, uy);
            let yf = y as f32;
            let cbf = cb as f32 - 128.0;
            let crf = cr as f32 - 128.0;
            let r = (yf + 1.402 * crf).clamp(0.0, 255.0);
            let g = (yf - 0.344136 * cbf - 0.714136 * crf).clamp(0.0, 255.0);
            let bl = (yf + 1.772 * cbf).clamp(0.0, 255.0);
            let idx = j * M + i;
            bgr[idx] = bl;
            bgr[plane + idx] = g;
            bgr[2 * plane + idx] = r;
        }
    }

    let tensor = Tensor::from_shape(&[1, 3, M, M], &bgr).ok()?;
    let outputs = plan.run(tvec!(tensor.into())).ok()?;
    let view = outputs[0].to_plain_array_view::<f32>().ok()?;
    let slice: Vec<f32> = view.iter().copied().take(3).collect();
    if slice.len() < 3 {
        return None;
    }
    let max_v = slice.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let exps: Vec<f32> = slice.iter().map(|&v| (v - max_v).exp()).collect();
    let sum: f32 = exps.iter().sum::<f32>().max(1e-6);
    // Class 1 = Real Live Face, Class 0 & 2 = Spoof (Photo / Screen)
    Some(exps[1] / sum)
}

fn run_neural_pipeline(frame: &YuvFrame, b: FaceBox, check_liveness: bool) -> DetectResult {
    const N: usize = 112;
    let bw = (b.x1 - b.x0) as f32;
    let bh = (b.y1 - b.y0) as f32;

    let mut y_buf = [0f32; N * N];
    let mut bgr = vec![0f32; 3 * N * N];
    let plane = N * N;

    let mut sum = 0.0f32;
    let mut sum2 = 0.0f32;

    for j in 0..N {
        let uy = b.y0 + (((j as f32 + 0.5) * bh) / N as f32) as usize;
        for i in 0..N {
            let ux = b.x0 + (((i as f32 + 0.5) * bw) / N as f32) as usize;
            let (y, cb, cr) = sample_upright(frame, ux, uy);
            let yf = y as f32;
            let cbf = cb as f32 - 128.0;
            let crf = cr as f32 - 128.0;
            let r = (yf + 1.402 * crf).clamp(0.0, 255.0);
            let g = (yf - 0.344136 * cbf - 0.714136 * crf).clamp(0.0, 255.0);
            let bl = (yf + 1.772 * cbf).clamp(0.0, 255.0);

            let idx = j * N + i;
            y_buf[idx] = yf;
            sum += yf;
            sum2 += yf * yf;
            bgr[idx] = bl;
            bgr[plane + idx] = g;
            bgr[2 * plane + idx] = r;
        }
    }

    let cnt = plane as f32;
    let mean = sum / cnt;
    let std = (sum2 / cnt - mean * mean).max(0.0).sqrt();
    if std < 14.0 {
        return DetectResult::NoFace;
    }

    // 1) Sharpness / anti-blur gate
    let mut lap_sum = 0.0f32;
    let mut lap_sum2 = 0.0f32;
    let mut lap_cnt = 0.0f32;
    let mut j = 4usize;
    while j < N - 4 {
        let mut i = 4usize;
        while i < N - 4 {
            let l = 4.0 * y_buf[j * N + i]
                - y_buf[(j - 1) * N + i]
                - y_buf[(j + 1) * N + i]
                - y_buf[j * N + (i - 1)]
                - y_buf[j * N + (i + 1)];
            lap_sum += l;
            lap_sum2 += l * l;
            lap_cnt += 1.0;
            i += 2;
        }
        j += 2;
    }
    let lap_mean = lap_sum / lap_cnt;
    let lap_var = (lap_sum2 / lap_cnt - lap_mean * lap_mean).max(0.0);
    if lap_var < MIN_LAPLACIAN_VAR {
        return DetectResult::TooBlurry;
    }

    // 2) AI Anti-Spoofing / Liveness gate (MiniFASNetV2)
    let mut live_prob = 1.0f32;
    if check_liveness {
        if let Some(p) = run_liveness(frame, b) {
            live_prob = p;
            if p < DEFAULT_LIVENESS_THRESHOLD {
                return DetectResult::Spoof(p);
            }
        }
    }

    // 3) Deep Identity Embedding (OpenCV SFace 128-D)
    let Some(Some(plan)) = SFACE_MODEL.get() else {
        return DetectResult::ModelMissing;
    };
    let Ok(tensor) = Tensor::from_shape(&[1, 3, N, N], &bgr) else {
        return DetectResult::NoFace;
    };
    let Ok(outputs) = plan.run(tvec!(tensor.into())) else {
        return DetectResult::NoFace;
    };
    let Ok(view) = outputs[0].to_plain_array_view::<f32>() else {
        return DetectResult::NoFace;
    };
    if view.len() < EMBED_DIM {
        return DetectResult::NoFace;
    }

    let mut emb = [0f32; EMBED_DIM];
    let mut l2 = 0.0f32;
    for (dst, &val) in emb.iter_mut().zip(view.iter().take(EMBED_DIM)) {
        *dst = val;
        l2 += val * val;
    }
    let inv = 1.0 / l2.sqrt().max(1e-6);
    for v in &mut emb {
        *v *= inv;
    }
    DetectResult::Good(emb, live_prob)
}

pub fn cosine_similarity(a: &[f32; EMBED_DIM], b: &[f32; EMBED_DIM]) -> f32 {
    let mut s = 0.0f32;
    for i in 0..EMBED_DIM {
        s += a[i] * b[i];
    }
    s
}

pub fn match_threshold(user_id: i32) -> f32 {
    let p = format!("/data/vendor_de/{user_id}/facedata/threshold.txt");
    if let Ok(s) = fs::read_to_string(p) {
        if let Ok(v) = s.trim().parse::<f32>() {
            if (0.30..=0.85).contains(&v) {
                return v;
            }
        }
    }
    DEFAULT_THRESHOLD
}

fn face_path(user_id: i32, face_id: i32) -> PathBuf {
    PathBuf::from(format!("/data/vendor_de/{user_id}/facedata/sface_{face_id}.bin"))
}

pub fn list_enrolled_ids(user_id: i32) -> Vec<i32> {
    let mut ids = Vec::new();
    for id in 1..=MAX_FACES_PER_USER {
        if face_path(user_id, id).exists() {
            ids.push(id);
        }
    }
    ids
}

pub fn next_free_face_id(user_id: i32) -> Option<i32> {
    (1..=MAX_FACES_PER_USER).find(|&id| !face_path(user_id, id).exists())
}

pub fn save_face(user_id: i32, face_id: i32, samples: &[[f32; EMBED_DIM]]) -> std::io::Result<()> {
    let dir = format!("/data/vendor_de/{user_id}/facedata");
    fs::create_dir_all(&dir)?;
    let mut buf = Vec::with_capacity(16 + samples.len() * EMBED_DIM * 4);
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&VERSION.to_le_bytes());
    buf.extend_from_slice(&(face_id as u32).to_le_bytes());
    buf.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    for s in samples {
        for &v in s {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    fs::write(face_path(user_id, face_id), &buf)
}

pub fn load_all_faces(user_id: i32) -> Vec<(i32, Vec<[f32; EMBED_DIM]>)> {
    let mut all = Vec::new();
    for id in 1..=MAX_FACES_PER_USER {
        let Ok(bytes) = fs::read(face_path(user_id, id)) else {
            continue;
        };
        if bytes.len() < 16 || &bytes[0..4] != MAGIC {
            continue;
        }
        let ver = u32::from_le_bytes(bytes[4..8].try_into().unwrap_or([0; 4]));
        let count = u32::from_le_bytes(bytes[12..16].try_into().unwrap_or([0; 4])) as usize;
        if ver != VERSION || count == 0 || count > 32 {
            continue;
        }
        let expected = 16 + count * EMBED_DIM * 4;
        if bytes.len() < expected {
            continue;
        }
        let mut list = Vec::with_capacity(count);
        let mut off = 16;
        for _ in 0..count {
            let mut emb = [0f32; EMBED_DIM];
            for slot in &mut emb {
                *slot = f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or([0; 4]));
                off += 4;
            }
            list.push(emb);
        }
        all.push((id, list));
    }
    all
}

pub fn remove_faces(user_id: i32, ids: &[i32]) {
    for &id in ids {
        let _ = fs::remove_file(face_path(user_id, id));
        let _ = fs::remove_file(format!("/data/vendor_de/{user_id}/facedata/face_{id}.bin"));
    }
    let _ = fs::remove_file(format!("/data/vendor_de/{user_id}/facedata/ck8nb_face_v2.bin"));
}
