#![allow(non_snake_case, unused_imports, dead_code)]
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

pub use android::hardware::biometrics::face::IFace::{BnFace, IFace};
pub use android::hardware::biometrics::face::ISession::{BnSession, ISession};

/// Interface hash for android.hardware.biometrics.face.IFace (V1, @VintfStability).
///
/// UNVERIFIED placeholder — DO NOT SHIP until replaced with the real value.
/// The system's FaceService compares this against the aidl_api .hash; a
/// mismatch makes the HAL unreachable and face unlock silently breaks.
///
/// Obtain the real value from an AOSP checkout:
///   aidl_api/android.hardware.biometrics.face/1/.hash
/// or generate it with the aidl_interface_hash host tool on:
///   aidl/android/hardware/biometrics/face/IFace.aidl
pub const INTERFACE_HASH: &str = "0000000000000000000000000000000000000000";
pub const INTERFACE_VERSION: i32 = 1;
pub const GET_INTERFACE_HASH_TRANSACTION: u32 = 0xfffffe;
pub const GET_INTERFACE_VERSION_TRANSACTION: u32 = 0xffffff;
