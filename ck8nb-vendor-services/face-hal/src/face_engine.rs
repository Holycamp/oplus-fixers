//! Pure-Rust, license-free on-device 2D Face Detection & High-Security Recognition engine (v3).
//! - Supports up to 5 enrolled faces per user (`/data/vendor_de/<userId>/facedata/face_<id>.bin`).
//! - Strict blur rejection (2D Laplacian variance), brightness gate, and facial-structure check.
//! - Dual-metric matching: 1024-D spatial HOG+LBP + 256-D 16x16 zero-mean facial geometry map,
//!   requiring BOTH metrics above threshold across 2 consecutive frames to unlock.

use std::fs;
use std::path::PathBuf;

use crate::camera_ndk::YuvFrame;

pub const HOG_DIM: usize = 1024;
pub const GEO_DIM: usize = 256;
pub const MAX_FACES_PER_USER: i32 = 5;
pub const ENROLL_SAMPLES: usize = 10;

const MAGIC: &[u8; 4] = b"CK8F";
const VERSION: u32 = 3;
const DEFAULT_HOG_THRESHOLD: f32 = 0.85;
const DEFAULT_GEO_THRESHOLD: f32 = 0.72;
const MIN_LAPLACIAN_VAR: f32 = 22.0;

#[derive(Clone)]
pub struct FaceDescriptor {
    pub hog: [f32; HOG_DIM],
    pub geo: [f32; GEO_DIM],
}

#[derive(Copy, Clone, Debug)]
struct FaceBox {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

pub enum DetectResult {
    Good(FaceDescriptor),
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

/// Detects a sharp, centered upright face and extracts dual descriptors (HOG+LBP & geometry).
pub fn analyze_frame(frame: &YuvFrame) -> DetectResult {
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
            if (35..=240).contains(&y) && (76..=130).contains(&cb) && (131..=176).contains(&cr) {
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
    if mean_y < 24 {
        return DetectResult::TooDark;
    }
    if mean_y > 240 {
        return DetectResult::TooBright;
    }

    // Require a clear face-sized skin cluster (at least 7% of central frame).
    if skin_pts * 100 < total_pts * 7 {
        return DetectResult::NoFace;
    }

    let cx = (sum_x as f32) / (skin_pts as f32);
    let cy = (sum_y as f32) / (skin_pts as f32);
    let var_x = ((sum_x2 as f32) / (skin_pts as f32) - cx * cx).max(1.0);
    let var_y = ((sum_y2 as f32) / (skin_pts as f32) - cy * cy).max(1.0);
    let half_w = (var_x.sqrt() * 1.75).clamp(uw as f32 * 0.14, uw as f32 * 0.40);
    let half_h = (var_y.sqrt() * 1.85).clamp(uh as f32 * 0.14, uh as f32 * 0.40);

    if half_w * 2.0 < (uw as f32) * 0.22 || half_h * 2.0 < (uh as f32) * 0.20 {
        return DetectResult::TooSmall;
    }

    let x0 = (cx - half_w).max(0.0) as usize;
    let y0 = (cy - half_h).max(0.0) as usize;
    let x1 = (cx + half_w).min((uw - 1) as f32) as usize;
    let y1 = (cy + half_h).min((uh - 1) as f32) as usize;
    if x1 <= x0 + 40 || y1 <= y0 + 40 {
        return DetectResult::TooSmall;
    }

    extract_descriptor(frame, FaceBox { x0, y0, x1, y1 })
}

fn extract_descriptor(frame: &YuvFrame, b: FaceBox) -> DetectResult {
    const N: usize = 64;
    let mut patch = [0f32; N * N];
    let bw = (b.x1 - b.x0) as f32;
    let bh = (b.y1 - b.y0) as f32;

    let mut sum = 0.0f32;
    let mut sum2 = 0.0f32;
    for j in 0..N {
        let uy = b.y0 + (((j as f32 + 0.5) * bh) / N as f32) as usize;
        for i in 0..N {
            let ux = b.x0 + (((i as f32 + 0.5) * bw) / N as f32) as usize;
            let (y, _, _) = sample_upright(frame, ux, uy);
            let v = y as f32;
            patch[j * N + i] = v;
            sum += v;
            sum2 += v * v;
        }
    }
    let cnt = (N * N) as f32;
    let mean = sum / cnt;
    let std = (sum2 / cnt - mean * mean).max(0.0).sqrt();
    if std < 15.0 {
        return DetectResult::NoFace;
    }

    // 1) Sharpness / anti-blur check via 2D Laplacian variance over inner 60x60 face crop.
    let mut lap_sum = 0.0f32;
    let mut lap_sum2 = 0.0f32;
    let mut lap_cnt = 0.0f32;
    for j in 2..(N - 2) {
        for i in 2..(N - 2) {
            let l = 4.0 * patch[j * N + i]
                - patch[(j - 1) * N + i]
                - patch[(j + 1) * N + i]
                - patch[j * N + (i - 1)]
                - patch[j * N + (i + 1)];
            lap_sum += l;
            lap_sum2 += l * l;
            lap_cnt += 1.0;
        }
    }
    let lap_mean = lap_sum / lap_cnt;
    let lap_var = (lap_sum2 / lap_cnt - lap_mean * lap_mean).max(0.0);
    if lap_var < MIN_LAPLACIAN_VAR {
        return DetectResult::TooBlurry;
    }

    // 2) Basic horizontal face-symmetry sanity check (rejects random background/hands).
    let mut sym_num = 0.0f32;
    let mut sym_den_l = 0.0f32;
    let mut sym_den_r = 0.0f32;
    for j in 12..52 {
        for i in 8..32 {
            let l = patch[j * N + i] - mean;
            let r = patch[j * N + (N - 1 - i)] - mean;
            sym_num += l * r;
            sym_den_l += l * l;
            sym_den_r += r * r;
        }
    }
    let sym = sym_num / (sym_den_l.sqrt() * sym_den_r.sqrt()).max(1e-6);
    if sym < 0.25 {
        return DetectResult::NoFace;
    }

    // 3) 4x4 block local mean/variance normalization for lighting invariance.
    let mut norm = [0f32; N * N];
    let blk = 16usize;
    for by in 0..4 {
        for bx in 0..4 {
            let mut bs = 0.0f32;
            let mut bs2 = 0.0f32;
            for j in (by * blk)..((by + 1) * blk) {
                for i in (bx * blk)..((bx + 1) * blk) {
                    let v = patch[j * N + i];
                    bs += v;
                    bs2 += v * v;
                }
            }
            let bmean = bs / 256.0;
            let bstd = (bs2 / 256.0 - bmean * bmean).max(0.0).sqrt().max(6.0);
            for j in (by * blk)..((by + 1) * blk) {
                for i in (bx * blk)..((bx + 1) * blk) {
                    norm[j * N + i] = ((patch[j * N + i] - bmean) / bstd).clamp(-3.0, 3.0);
                }
            }
        }
    }

    // 4) 1024-D 8x8 spatial HOG + LBP descriptor
    let mut hog = [0f32; HOG_DIM];
    let offsets: [(isize, isize); 8] = [
        (-1, -1), (0, -1), (1, -1), (1, 0),
        (1, 1), (0, 1), (-1, 1), (-1, 0),
    ];
    for cy in 0..8usize {
        for cx in 0..8usize {
            let base = (cy * 8 + cx) * 16;
            for j in (cy * 8)..((cy + 1) * 8) {
                if j == 0 || j + 1 >= N {
                    continue;
                }
                for i in (cx * 8)..((cx + 1) * 8) {
                    if i == 0 || i + 1 >= N {
                        continue;
                    }
                    let c = norm[j * N + i];
                    let gx = norm[j * N + (i + 1)] - norm[j * N + (i - 1)];
                    let gy = norm[(j + 1) * N + i] - norm[(j - 1) * N + i];
                    let mag = (gx * gx + gy * gy).sqrt();
                    let angle = gy.atan2(gx) + core::f32::consts::PI;
                    let bin = ((angle * 8.0 / (2.0 * core::f32::consts::PI)) as usize).min(7);
                    hog[base + bin] += mag;
                    for (k, &(dx, dy)) in offsets.iter().enumerate() {
                        let nb = norm[(j as isize + dy) as usize * N + (i as isize + dx) as usize];
                        if nb >= c {
                            hog[base + 8 + k] += 1.0;
                        }
                    }
                }
            }
        }
    }
    let mut l2 = 0.0f32;
    for &v in &hog {
        l2 += v * v;
    }
    let inv = 1.0 / l2.sqrt().max(1e-6);
    for v in &mut hog {
        *v *= inv;
    }

    // 5) 256-D 16x16 zero-mean facial geometry/appearance vector (4x4 average pooling of `norm`)
    let mut geo = [0f32; GEO_DIM];
    let mut gsum = 0.0f32;
    for gy in 0..16 {
        for gx in 0..16 {
            let mut acc = 0.0f32;
            for j in (gy * 4)..((gy + 1) * 4) {
                for i in (gx * 4)..((gx + 1) * 4) {
                    acc += norm[j * N + i];
                }
            }
            let val = acc / 16.0;
            geo[gy * 16 + gx] = val;
            gsum += val;
        }
    }
    let gmean = gsum / GEO_DIM as f32;
    let mut gl2 = 0.0f32;
    for v in &mut geo {
        *v -= gmean;
        gl2 += *v * *v;
    }
    let ginv = 1.0 / gl2.sqrt().max(1e-6);
    for v in &mut geo {
        *v *= ginv;
    }

    DetectResult::Good(FaceDescriptor { hog, geo })
}

pub fn similarity(a: &FaceDescriptor, b: &FaceDescriptor) -> (f32, f32) {
    let mut sh = 0.0f32;
    for i in 0..HOG_DIM {
        sh += a.hog[i] * b.hog[i];
    }
    let mut sg = 0.0f32;
    for i in 0..GEO_DIM {
        sg += a.geo[i] * b.geo[i];
    }
    (sh, sg)
}

pub fn thresholds(user_id: i32) -> (f32, f32) {
    let p = format!("/data/vendor_de/{user_id}/facedata/threshold.txt");
    if let Ok(s) = fs::read_to_string(p) {
        if let Ok(v) = s.trim().parse::<f32>() {
            if (0.70..=0.95).contains(&v) {
                return (v, (v - 0.13).clamp(0.55, 0.85));
            }
        }
    }
    (DEFAULT_HOG_THRESHOLD, DEFAULT_GEO_THRESHOLD)
}

fn face_path(user_id: i32, face_id: i32) -> PathBuf {
    PathBuf::from(format!("/data/vendor_de/{user_id}/facedata/face_{face_id}.bin"))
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

pub fn save_face(user_id: i32, face_id: i32, samples: &[FaceDescriptor]) -> std::io::Result<()> {
    let dir = format!("/data/vendor_de/{user_id}/facedata");
    fs::create_dir_all(&dir)?;
    let per_sample = (HOG_DIM + GEO_DIM) * 4;
    let mut buf = Vec::with_capacity(16 + samples.len() * per_sample);
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&VERSION.to_le_bytes());
    buf.extend_from_slice(&(face_id as u32).to_le_bytes());
    buf.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    for s in samples {
        for &v in &s.hog {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &s.geo {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    fs::write(face_path(user_id, face_id), &buf)
}

pub fn load_all_faces(user_id: i32) -> Vec<(i32, Vec<FaceDescriptor>)> {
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
        let expected = 16 + count * (HOG_DIM + GEO_DIM) * 4;
        if bytes.len() < expected {
            continue;
        }
        let mut list = Vec::with_capacity(count);
        let mut off = 16;
        for _ in 0..count {
            let mut hog = [0f32; HOG_DIM];
            for slot in &mut hog {
                *slot = f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or([0; 4]));
                off += 4;
            }
            let mut geo = [0f32; GEO_DIM];
            for slot in &mut geo {
                *slot = f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or([0; 4]));
                off += 4;
            }
            list.push(FaceDescriptor { hog, geo });
        }
        all.push((id, list));
    }
    all
}

pub fn remove_faces(user_id: i32, ids: &[i32]) {
    for &id in ids {
        let _ = fs::remove_file(face_path(user_id, id));
    }
    // Also clean up any legacy v2 single-face file if present
    let _ = fs::remove_file(format!("/data/vendor_de/{user_id}/facedata/ck8nb_face_v2.bin"));
}
