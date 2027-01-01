#![allow(non_snake_case, unused_imports, dead_code)]

pub mod dpf_aidl {
    include!(concat!(env!("OUT_DIR"), "/bindings_dpf.rs"));
}

pub mod dcf_aidl {
    include!(concat!(env!("OUT_DIR"), "/bindings_dcf.rs"));
}

pub mod mixlut3d_aidl {
    include!(concat!(env!("OUT_DIR"), "/bindings_mixlut3d.rs"));
}

pub use dpf_aidl::vendor::oplus::hardware::displaypanelfeature::IDisplayPanelFeature::{
    BnDisplayPanelFeature, IDisplayPanelFeature,
};
pub use dcf_aidl::vendor::oplus::hardware::displaycolorfeature::IDisplayColorFeature::{
    BnDisplayColorFeature, IDisplayColorFeature,
};
pub use mixlut3d_aidl::vendor::oplus::hardware::display::MixLut3D::IMixLut3D::{
    BnMixLut3D, IMixLut3D,
};

/// V1 hash from LineageOS aidl_api/vendor.oplus.hardware.displaypanelfeature/1/.hash
pub const DPF_INTERFACE_HASH: &str = "2a77fa43b874c191dea05b1585626a634d85ad6d";
pub const DPF_INTERFACE_VERSION: i32 = 1;
/// V1 unhashed descriptor for vendor.oplus.hardware.displaycolorfeature
pub const DCF_INTERFACE_HASH: &str = "";
pub const DCF_INTERFACE_VERSION: i32 = 1;
/// V2 hash extracted from vendor.oplus.hardware.display.MixLut3D-V2-ndk.so
pub const MIXLUT3D_INTERFACE_HASH: &str = "00a28bfd523dc2e792d480f9f894f3881f2a9126";
pub const MIXLUT3D_INTERFACE_VERSION: i32 = 2;

pub const GET_INTERFACE_HASH_TRANSACTION: u32 = 0xfffffe;
pub const GET_INTERFACE_VERSION_TRANSACTION: u32 = 0xffffff;
