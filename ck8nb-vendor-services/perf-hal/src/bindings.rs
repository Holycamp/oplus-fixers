#![allow(non_snake_case, unused_imports, dead_code)]
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

pub use vendor::oplus::hardware::performance::IPerformance::{BnPerformance, IPerformance};

/// V5 hash extracted from stock vendor.oplus.hardware.performance-V5-ndk.so
pub const INTERFACE_HASH: &str = "ae5dbae1f1d35dcb2c795c46ea9d9950f813e739";
pub const INTERFACE_VERSION: i32 = 5;
pub const GET_INTERFACE_HASH_TRANSACTION: u32 = 0xfffffe;
pub const GET_INTERFACE_VERSION_TRANSACTION: u32 = 0xffffff;
