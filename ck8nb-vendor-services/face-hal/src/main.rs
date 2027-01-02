//! Standalone 64-bit Dual-Neural AIDL Face HAL (v5 - SFace + MiniFASNetV2 Anti-Spoofing).
//! - Zero SenseTime blobs, zero `license.lic`, zero APK patches.
//! - Uses `/vendor/etc/face_models/sface.onnx` (128-D deep identity) + `liveness.onnx` (anti-photo/screen).
//! - Multi-face (up to 5 faces), serialized camera handoff + retry, live ColorOS previewSurface,
//!   blur rejection, and 2-consecutive-frame live confirmation.

#![allow(non_snake_case, dead_code, unused_imports)]

mod camera_ndk;
mod face_engine;

pub mod aidl {
    include!(concat!(env!("OUT_DIR"), "/face_aidl.rs"));
}

use aidl::android::hardware::biometrics::common::{
    CommonProps::CommonProps,
    ICancellationSignal::{BnCancellationSignal, ICancellationSignal},
    OperationContext::OperationContext,
    SensorStrength::SensorStrength,
};
use aidl::android::hardware::biometrics::face::{
    AcquiredInfo::AcquiredInfo,
    BaseFrame::BaseFrame,
    EnrollmentFrame::EnrollmentFrame,
    EnrollmentStage::EnrollmentStage,
    EnrollmentStageConfig::EnrollmentStageConfig,
    EnrollmentType::EnrollmentType,
    Error::Error as FaceError,
    FaceSensorType::FaceSensorType,
    Feature::Feature,
    IFace::{BnFace, IFace},
    ISession::{BnSession, ISession},
    ISessionCallback::ISessionCallback,
    SensorProps::SensorProps,
};
use aidl::android::hardware::common::NativeHandle::NativeHandle;
use aidl::android::hardware::keymaster::{
    HardwareAuthToken::HardwareAuthToken,
    HardwareAuthenticatorType::HardwareAuthenticatorType,
    Timestamp::Timestamp,
};

use camera_ndk::CameraSession;
use face_engine::{
    analyze_frame, cosine_similarity, init_neural_models, list_enrolled_ids, load_all_faces,
    match_threshold, next_free_face_id, remove_faces, save_face, DetectResult, EMBED_DIM,
    ENROLL_SAMPLES, MAX_FACES_PER_USER,
};
use rsbinder::{hub, BinderResult, Interface, ProcessState, Strong};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SERVICE_NAME: &str = "android.hardware.biometrics.face.IFace/default";
const ANDROID_LOG_INFO: libc::c_int = 4;
const ANDROID_LOG_ERROR: libc::c_int = 6;

static ACTIVE_CAM: Mutex<Option<CameraSession>> = Mutex::new(None);
static ACTIVE_STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

#[link(name = "log")]
extern "C" {
    fn __android_log_write(
        prio: libc::c_int,
        tag: *const libc::c_char,
        text: *const libc::c_char,
    ) -> libc::c_int;
}

pub fn log_info(msg: &str) {
    if let Ok(c) = CString::new(msg) {
        unsafe {
            __android_log_write(
                ANDROID_LOG_INFO,
                b"FaceHal\0".as_ptr() as *const _,
                c.as_ptr(),
            );
        }
    }
}

pub fn log_err(msg: &str) {
    if let Ok(c) = CString::new(msg) {
        unsafe {
            __android_log_write(
                ANDROID_LOG_ERROR,
                b"FaceHal\0".as_ptr() as *const _,
                c.as_ptr(),
            );
        }
    }
}

fn release_active_camera() {
    if let Ok(mut st) = ACTIVE_STOP.lock() {
        if let Some(prev) = st.take() {
            prev.store(true, Ordering::SeqCst);
        }
    }
    if let Ok(mut cam) = ACTIVE_CAM.lock() {
        if cam.take().is_some() {
            std::thread::sleep(Duration::from_millis(60));
        }
    }
}

fn open_camera_with_retry(
    preview: Option<&NativeHandle>,
    stop: Arc<AtomicBool>,
    make_cb: impl Fn() -> Box<dyn FnMut(&camera_ndk::YuvFrame) + Send>,
) -> Result<CameraSession, String> {
    let mut last_err = String::new();
    for attempt in 0..5 {
        match CameraSession::start(preview, stop.clone(), make_cb()) {
            Ok(cam) => return Ok(cam),
            Err(e) => {
                log_err(&format!("camera start attempt {} failed: {e}", attempt + 1));
                last_err = e;
                std::thread::sleep(Duration::from_millis(120));
            }
        }
    }
    Err(last_err)
}

fn empty_hat() -> HardwareAuthToken {
    HardwareAuthToken {
        challenge: 0,
        userId: 0,
        authenticatorId: 0,
        authenticatorType: HardwareAuthenticatorType::NONE,
        timestamp: Timestamp { milliSeconds: 0 },
        mac: Vec::new(),
    }
}

fn make_enroll_frame(info: AcquiredInfo) -> EnrollmentFrame {
    EnrollmentFrame {
        cell: None,
        stage: EnrollmentStage::GATHERING_ENROLLMENT_DATA,
        data: BaseFrame {
            acquiredInfo: info,
            vendorCode: 0,
            pan: 0.0,
            tilt: 0.0,
            distance: 0.0,
            isCancellable: true,
        },
    }
}

struct CancelSignal {
    stop: Arc<AtomicBool>,
}
impl Interface for CancelSignal {}
impl ICancellationSignal for CancelSignal {
    fn cancel(&self) -> BinderResult<()> {
        log_info("ICancellationSignal::cancel");
        self.stop.store(true, Ordering::SeqCst);
        Ok(())
    }
}

struct FaceSession {
    user_id: i32,
    cb: Strong<dyn ISessionCallback>,
}
impl Interface for FaceSession {}

impl ISession for FaceSession {
    fn generateChallenge(&self) -> BinderResult<()> {
        let challenge: i64 = 0x434b_386e_4200_0005;
        log_info(&format!("generateChallenge -> {challenge:#x}"));
        let _ = self.cb.onChallengeGenerated(challenge);
        Ok(())
    }

    fn revokeChallenge(&self, challenge: i64) -> BinderResult<()> {
        log_info(&format!("revokeChallenge {challenge:#x}"));
        let _ = self.cb.onChallengeRevoked(challenge);
        Ok(())
    }

    fn getEnrollmentConfig(
        &self,
        _enrollmentType: EnrollmentType,
    ) -> BinderResult<Vec<EnrollmentStageConfig>> {
        Ok(Vec::new())
    }

    fn enroll(
        &self,
        _hat: &HardwareAuthToken,
        _type: EnrollmentType,
        _features: &[Feature],
        previewSurface: Option<&NativeHandle>,
    ) -> BinderResult<Strong<dyn ICancellationSignal>> {
        log_info(&format!(
            "ISession::enroll user={} has_preview={}",
            self.user_id,
            previewSurface.is_some()
        ));
        release_active_camera();
        let stop = Arc::new(AtomicBool::new(false));
        *ACTIVE_STOP.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop.clone());

        if !init_neural_models() {
            log_err("enroll aborted: /vendor/etc/face_models/sface.onnx not loaded");
            let _ = self.cb.onError(FaceError::HW_UNAVAILABLE, 0);
            return Ok(BnCancellationSignal::new_binder(CancelSignal { stop }));
        }

        let Some(face_id) = next_free_face_id(self.user_id) else {
            log_err("enroll: max enrollments reached");
            let _ = self.cb.onError(FaceError::NO_SPACE, 0);
            return Ok(BnCancellationSignal::new_binder(CancelSignal { stop }));
        };

        let stop_bg = stop.clone();
        let cb = self.cb.clone();
        let user_id = self.user_id;

        let existing_faces = Arc::new(load_all_faces(user_id));
        let dup_thresh = match_threshold(user_id);
        let dup_hits = Arc::new(AtomicU32::new(0));
        let samples: Arc<Mutex<Vec<[f32; EMBED_DIM]>>> = Arc::new(Mutex::new(Vec::new()));
        let last_sample = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
        let last_hint = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
        let done = Arc::new(AtomicBool::new(false));

        let cam_res = open_camera_with_retry(previewSurface, stop.clone(), || {
            let existing_cb = existing_faces.clone();
            let dup_hits_cb = dup_hits.clone();
            let samples_cb = samples.clone();
            let last_sample_cb = last_sample.clone();
            let last_hint_cb = last_hint.clone();
            let done_cb = done.clone();
            let stop_cb = stop.clone();
            let cb_frame = cb.clone();
            Box::new(move |frame| {
                if done_cb.load(Ordering::Relaxed) || stop_cb.load(Ordering::Relaxed) {
                    return;
                }
                let now = Instant::now();
                let mut ls = last_sample_cb.lock().unwrap_or_else(|e| e.into_inner());
                if now.duration_since(*ls) < Duration::from_millis(220) {
                    return;
                }
                match analyze_frame(frame, true) {
                    DetectResult::Good(emb, live) => {
                        // Duplicate-face guard: reject enrolling a face that already matches a saved template
                        let mut dup_match: Option<(i32, f32)> = None;
                        for (eid, stored_list) in existing_cb.iter() {
                            for stored in stored_list {
                                let sim = cosine_similarity(&emb, stored);
                                if sim >= dup_thresh {
                                    dup_match = Some((*eid, sim));
                                    break;
                                }
                            }
                            if dup_match.is_some() {
                                break;
                            }
                        }
                        if let Some((eid, sim)) = dup_match {
                            let hits = dup_hits_cb.fetch_add(1, Ordering::SeqCst) + 1;
                            *ls = now;
                            drop(ls);
                            log_info(&format!(
                                "enroll duplicate hit {hits}/2 against face_id={eid} (sim={sim:.3} >= {dup_thresh:.2})"
                            ));
                            if hits >= 2 {
                                done_cb.store(true, Ordering::SeqCst);
                                stop_cb.store(true, Ordering::SeqCst);
                                let _ = cb_frame.onError(FaceError::UNABLE_TO_PROCESS, 0);
                            } else {
                                let _ = cb_frame.onEnrollmentFrame(&make_enroll_frame(AcquiredInfo::FACE_OBSCURED));
                            }
                            return;
                        }
                        dup_hits_cb.store(0, Ordering::SeqCst);

                        let since_last = now.duration_since(*ls);
                        let mut vec = samples_cb.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(first) = vec.first() {
                            let sim_first = cosine_similarity(&emb, first);
                            if sim_first < 0.45 {
                                *ls = now;
                                drop(ls);
                                log_info(&format!("enroll rejected inconsistent face frame (sim_first={sim_first:.3})"));
                                let _ = cb_frame.onEnrollmentFrame(&make_enroll_frame(AcquiredInfo::FACE_OBSCURED));
                                return;
                            }
                        }
                        if let Some(prev) = vec.last() {
                            let sim_prev = cosine_similarity(&emb, prev);
                            if sim_prev >= 0.985 && since_last < Duration::from_millis(1200) {
                                drop(ls);
                                return;
                            }
                        }
                        *ls = now;
                        drop(ls);
                        if vec.len() < ENROLL_SAMPLES {
                            vec.push(emb);
                            let count = vec.len();
                            let remaining = (ENROLL_SAMPLES - count) as i32;
                            let _ = cb_frame.onEnrollmentFrame(&make_enroll_frame(AcquiredInfo::GOOD));
                            if remaining == 0 {
                                match save_face(user_id, face_id, &vec) {
                                    Ok(()) => {
                                        log_info(&format!(
                                            "SFace enrollment complete: face_id={face_id} ({count} embeddings, live={live:.2}) user={user_id}"
                                        ));
                                        done_cb.store(true, Ordering::SeqCst);
                                        stop_cb.store(true, Ordering::SeqCst);
                                        let _ = cb_frame.onEnrollmentProgress(face_id, 0);
                                    }
                                    Err(e) => {
                                        log_err(&format!("save_face failed: {e}"));
                                        done_cb.store(true, Ordering::SeqCst);
                                        stop_cb.store(true, Ordering::SeqCst);
                                        let _ = cb_frame.onError(FaceError::UNABLE_TO_PROCESS, 0);
                                    }
                                }
                            } else {
                                log_info(&format!(
                                    "SFace enroll face_id={face_id} progress {count}/{ENROLL_SAMPLES} (live={live:.2})"
                                ));
                                let _ = cb_frame.onEnrollmentProgress(face_id, remaining);
                            }
                        }
                    }
                    other => {
                        drop(ls);
                        let mut lh = last_hint_cb.lock().unwrap_or_else(|e| e.into_inner());
                        if now.duration_since(*lh) >= Duration::from_millis(450) {
                            *lh = now;
                            if let DetectResult::Spoof(p) = other {
                                log_info(&format!("enroll rejected spoof frame (live={p:.2})"));
                            }
                            let info = match other {
                                DetectResult::TooDark => AcquiredInfo::TOO_DARK,
                                DetectResult::TooBright => AcquiredInfo::TOO_BRIGHT,
                                DetectResult::TooBlurry => AcquiredInfo::TOO_MUCH_MOTION,
                                DetectResult::TooSmall => AcquiredInfo::TOO_FAR,
                                DetectResult::Spoof(_) => AcquiredInfo::FACE_OBSCURED,
                                _ => AcquiredInfo::NOT_DETECTED,
                            };
                            let _ = cb_frame.onEnrollmentFrame(&make_enroll_frame(info));
                        }
                    }
                }
            })
        });

        match cam_res {
            Ok(cam) => {
                *ACTIVE_CAM.lock().unwrap_or_else(|e| e.into_inner()) = Some(cam);
                std::thread::spawn(move || {
                    let start = Instant::now();
                    while !stop_bg.load(Ordering::Relaxed)
                        && !done.load(Ordering::Relaxed)
                        && start.elapsed() < Duration::from_secs(25)
                    {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    let was_done = done.load(Ordering::SeqCst);
                    let was_cancelled = stop_bg.load(Ordering::SeqCst);
                    let old_cam = ACTIVE_CAM.lock().ok().and_then(|mut cam_g| {
                        ACTIVE_STOP.lock().ok().and_then(|st_g| {
                            if st_g.as_ref().map(|a| Arc::ptr_eq(a, &stop_bg)).unwrap_or(true) {
                                cam_g.take()
                            } else {
                                None
                            }
                        })
                    });
                    drop(old_cam);
                    if !was_done {
                        if was_cancelled {
                            let _ = cb.onError(FaceError::CANCELED, 0);
                        } else {
                            log_info("enrollment timed out");
                            let _ = cb.onError(FaceError::TIMEOUT, 0);
                        }
                    }
                });
            }
            Err(e) => {
                log_err(&format!("enroll camera start failed: {e}"));
                let _ = self.cb.onError(FaceError::HW_UNAVAILABLE, 0);
            }
        }

        Ok(BnCancellationSignal::new_binder(CancelSignal { stop }))
    }

    fn authenticate(&self, operationId: i64) -> BinderResult<Strong<dyn ICancellationSignal>> {
        log_info(&format!("ISession::authenticate user={} op={operationId}", self.user_id));
        release_active_camera();
        let stop = Arc::new(AtomicBool::new(false));
        *ACTIVE_STOP.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop.clone());

        if !init_neural_models() {
            let _ = self.cb.onError(FaceError::HW_UNAVAILABLE, 0);
            return Ok(BnCancellationSignal::new_binder(CancelSignal { stop }));
        }

        let faces = load_all_faces(self.user_id);
        if faces.is_empty() {
            log_info("authenticate: no enrolled SFace templates");
            let _ = self.cb.onError(FaceError::UNABLE_TO_PROCESS, 0);
            return Ok(BnCancellationSignal::new_binder(CancelSignal { stop }));
        }
        let thr = match_threshold(self.user_id);
        let stop_bg = stop.clone();
        let cb = self.cb.clone();
        let matched = Arc::new(AtomicBool::new(false));
        let streak = Arc::new(AtomicU32::new(0));
        let last_check = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
        let faces_arc = Arc::new(faces);

        let cam_res = open_camera_with_retry(None, stop.clone(), || {
            let matched_cb = matched.clone();
            let streak_cb = streak.clone();
            let stop_cb = stop.clone();
            let cb_frame = cb.clone();
            let faces_cb = faces_arc.clone();
            let last_check_cb = last_check.clone();
            Box::new(move |frame| {
                if matched_cb.load(Ordering::Relaxed) || stop_cb.load(Ordering::Relaxed) {
                    return;
                }
                let now = Instant::now();
                let mut lc = last_check_cb.lock().unwrap_or_else(|e| e.into_inner());
                if now.duration_since(*lc) < Duration::from_millis(80) {
                    return;
                }
                *lc = now;
                drop(lc);

                match analyze_frame(frame, true) {
                    DetectResult::Good(probe, live) => {
                        let mut best_id = 0i32;
                        let mut best_sim = -1.0f32;
                        for (fid, list) in faces_cb.iter() {
                            for t in list {
                                let s = cosine_similarity(&probe, t);
                                if s > best_sim {
                                    best_sim = s;
                                    best_id = *fid;
                                }
                            }
                        }
                        log_info(&format!(
                            "SFace auth face={best_id} sim={best_sim:.3}({thr:.2}) live={live:.2}"
                        ));
                        if best_id > 0 && best_sim >= thr {
                            let s = streak_cb.fetch_add(1, Ordering::SeqCst) + 1;
                            if s >= 2 && !matched_cb.swap(true, Ordering::SeqCst) {
                                stop_cb.store(true, Ordering::SeqCst);
                                let _ = cb_frame.onAuthenticationSucceeded(best_id, &empty_hat());
                            }
                        } else {
                            streak_cb.store(0, Ordering::SeqCst);
                        }
                    }
                    DetectResult::Spoof(p) => {
                        log_info(&format!("auth blocked spoof (live={p:.2})"));
                        streak_cb.store(0, Ordering::SeqCst);
                    }
                    _ => {
                        streak_cb.store(0, Ordering::SeqCst);
                    }
                }
            })
        });

        match cam_res {
            Ok(cam) => {
                *ACTIVE_CAM.lock().unwrap_or_else(|e| e.into_inner()) = Some(cam);
                std::thread::spawn(move || {
                    let start = Instant::now();
                    while !stop_bg.load(Ordering::Relaxed)
                        && !matched.load(Ordering::Relaxed)
                        && start.elapsed() < Duration::from_secs(5)
                    {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    let ok = matched.load(Ordering::SeqCst);
                    let cancelled = stop_bg.load(Ordering::SeqCst);
                    let old_cam = ACTIVE_CAM.lock().ok().and_then(|mut cam_g| {
                        ACTIVE_STOP.lock().ok().and_then(|st_g| {
                            if st_g.as_ref().map(|a| Arc::ptr_eq(a, &stop_bg)).unwrap_or(true) {
                                cam_g.take()
                            } else {
                                None
                            }
                        })
                    });
                    drop(old_cam);
                    if !ok {
                        if cancelled {
                            let _ = cb.onError(FaceError::CANCELED, 0);
                        } else {
                            log_info("authenticate: no match within timeout -> FaceError::TIMEOUT");
                            let _ = cb.onError(FaceError::TIMEOUT, 0);
                        }
                    }
                });
            }
            Err(e) => {
                log_err(&format!("auth camera start failed: {e}"));
                let _ = self.cb.onError(FaceError::HW_UNAVAILABLE, 0);
            }
        }

        Ok(BnCancellationSignal::new_binder(CancelSignal { stop }))
    }

    fn detectInteraction(&self) -> BinderResult<Strong<dyn ICancellationSignal>> {
        let stop = Arc::new(AtomicBool::new(true));
        let _ = self.cb.onError(FaceError::UNABLE_TO_PROCESS, 0);
        Ok(BnCancellationSignal::new_binder(CancelSignal { stop }))
    }

    fn enumerateEnrollments(&self) -> BinderResult<()> {
        let ids = list_enrolled_ids(self.user_id);
        log_info(&format!("ISession::enumerateEnrollments user={} -> {ids:?}", self.user_id));
        let _ = self.cb.onEnrollmentsEnumerated(&ids);
        Ok(())
    }

    fn removeEnrollments(&self, enrollmentIds: &[i32]) -> BinderResult<()> {
        log_info(&format!("ISession::removeEnrollments user={} ids={enrollmentIds:?}", self.user_id));
        remove_faces(self.user_id, enrollmentIds);
        let _ = self.cb.onEnrollmentsRemoved(enrollmentIds);
        Ok(())
    }

    fn getFeatures(&self) -> BinderResult<()> {
        let _ = self.cb.onFeaturesRetrieved(&[]);
        Ok(())
    }

    fn setFeature(
        &self,
        _hat: &HardwareAuthToken,
        feature: Feature,
        _enabled: bool,
    ) -> BinderResult<()> {
        let _ = self.cb.onFeatureSet(feature);
        Ok(())
    }

    fn getAuthenticatorId(&self) -> BinderResult<()> {
        let id = list_enrolled_ids(self.user_id).len() as i64;
        let _ = self.cb.onAuthenticatorIdRetrieved(id);
        Ok(())
    }

    fn invalidateAuthenticatorId(&self) -> BinderResult<()> {
        let _ = self.cb.onAuthenticatorIdInvalidated(0);
        Ok(())
    }

    fn resetLockout(&self, _hat: &HardwareAuthToken) -> BinderResult<()> {
        let _ = self.cb.onLockoutCleared();
        Ok(())
    }

    fn close(&self) -> BinderResult<()> {
        log_info(&format!("ISession::close user={}", self.user_id));
        release_active_camera();
        let _ = self.cb.onSessionClosed();
        Ok(())
    }

    fn authenticateWithContext(
        &self,
        operationId: i64,
        _context: &OperationContext,
    ) -> BinderResult<Strong<dyn ICancellationSignal>> {
        self.authenticate(operationId)
    }

    fn enrollWithContext(
        &self,
        hat: &HardwareAuthToken,
        r#type: EnrollmentType,
        features: &[Feature],
        previewSurface: Option<&NativeHandle>,
        _context: &OperationContext,
    ) -> BinderResult<Strong<dyn ICancellationSignal>> {
        self.enroll(hat, r#type, features, previewSurface)
    }

    fn detectInteractionWithContext(
        &self,
        _context: &OperationContext,
    ) -> BinderResult<Strong<dyn ICancellationSignal>> {
        self.detectInteraction()
    }

    fn onContextChanged(&self, _context: &OperationContext) -> BinderResult<()> {
        Ok(())
    }
}

struct FaceHal;
impl Interface for FaceHal {}

impl IFace for FaceHal {
    fn getSensorProps(&self) -> BinderResult<Vec<SensorProps>> {
        log_info(&format!("IFace::getSensorProps (maxEnrollmentsPerUser={MAX_FACES_PER_USER})"));
        Ok(vec![SensorProps {
            commonProps: CommonProps {
                sensorId: 1,
                sensorStrength: SensorStrength::CONVENIENCE,
                maxEnrollmentsPerUser: MAX_FACES_PER_USER,
                componentInfo: Vec::new(),
            },
            sensorType: FaceSensorType::RGB,
            halControlsPreview: true,
            previewDisplayId: 0,
            enrollPreviewWidth: 640,
            enrollPreviewHeight: 480,
            enrollTranslationX: 0.0,
            enrollTranslationY: 0.0,
            enrollPreviewScale: 1.0,
            supportsDetectInteraction: false,
            supportsSelfIllumination: false,
            resetLockoutRequiresHardwareAuthToken: false,
            resetLockoutRequiresChallenge: false,
        }])
    }

    fn createSession(
        &self,
        sensorId: i32,
        userId: i32,
        cb: &Strong<dyn ISessionCallback>,
    ) -> BinderResult<Strong<dyn ISession>> {
        log_info(&format!("IFace::createSession sensor={sensorId} user={userId}"));
        let dir = format!("/data/vendor_de/{userId}/facedata");
        let _ = std::fs::create_dir_all(&dir);
        Ok(BnSession::new_binder(FaceSession {
            user_id: userId,
            cb: cb.clone(),
        }))
    }
}

fn main() {
    log_info("FaceHal v0.4.4 starting (SFace + MiniFASNetV2, MAX_FACES=5, TIMEOUT-clean, DupGuard)");
    // Power-efficient startup: only pre-warm neural models if at least one face is enrolled.
    if !list_enrolled_ids(0).is_empty() {
        std::thread::spawn(|| {
            let _ = init_neural_models();
        });
    }
    if let Err(e) = ProcessState::init_default() {
        log_err(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    ProcessState::start_thread_pool();
    let binder = BnFace::new_binder(FaceHal);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => log_info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            log_err(&format!("register {SERVICE_NAME} failed: {e:?}"));
            std::process::exit(1);
        }
    }
    let _ = ProcessState::join_thread_pool();
}
