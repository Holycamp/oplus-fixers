#![allow(non_snake_case, unused_imports, dead_code)]

pub mod dpf_aidl {
    include!(concat!(env!("OUT_DIR"), "/bindings_dpf.rs"));
}

pub mod dcf_aidl {
    include!(concat!(env!("OUT_DIR"), "/bindings_dcf.rs"));
}

pub use dpf_aidl::vendor::oplus::hardware::displaypanelfeature::IDisplayPanelFeature::{
    BnDisplayPanelFeature, IDisplayPanelFeature,
};
pub use dcf_aidl::vendor::oplus::hardware::displaycolorfeature::IDisplayColorFeature::{
    BnDisplayColorFeature, IDisplayColorFeature,
};

/// V1 hash from LineageOS aidl_api/vendor.oplus.hardware.displaypanelfeature/1/.hash
pub const DPF_INTERFACE_HASH: &str = "2a77fa43b874c191dea05b1585626a634d85ad6d";
/// V1 unhashed descriptor for vendor.oplus.hardware.displaycolorfeature
pub const DCF_INTERFACE_HASH: &str = "";
pub const INTERFACE_VERSION: i32 = 1;
pub const GET_INTERFACE_HASH_TRANSACTION: u32 = 0xfffffe;
pub const GET_INTERFACE_VERSION_TRANSACTION: u32 = 0xffffff;
