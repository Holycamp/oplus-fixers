// vendor.oplus.hardware.display.MixLut3D.IMixLut3D/default (V2)
// Prevents ColorOS 17 SurfaceFlinger from deadlocking in waitForService("...IMixLut3D/default")
// when Game Filters 2.0 / MixLut3D is invoked on CK8nB (MT6891).
use crate::bindings::IMixLut3D;
use crate::logging;
use rsbinder::{BinderResult, Interface, StatusCode};
use std::sync::atomic::{AtomicBool, Ordering};

pub const SERVICE_NAME: &str = "vendor.oplus.hardware.display.MixLut3D.IMixLut3D/default";

static LOGGED_GET_LUT: AtomicBool = AtomicBool::new(false);

pub struct MixLut3D;

impl Interface for MixLut3D {}

impl IMixLut3D for MixLut3D {
    fn set(&self, a: i32, b: i32) -> BinderResult<i32> {
        logging::info(&format!("mixlut: set(a={a}, b={b})"));
        Ok(0)
    }

    fn sencept(
        &self,
        a: i32,
        b: i32,
        in_data: &[i32],
        out_data: &mut Vec<i32>,
    ) -> BinderResult<i32> {
        logging::info(&format!(
            "mixlut: sencept(a={a}, b={b}, in_len={}, in_data={in_data:?}, out_len={})",
            in_data.len(),
            out_data.len()
        ));
        out_data.clear();
        Ok(0)
    }

    fn getDisplayLut(&self, display_id: i32) -> BinderResult<i32> {
        if !LOGGED_GET_LUT.swap(true, Ordering::Relaxed) {
            logging::info(&format!(
                "mixlut: getDisplayLut(display_id={display_id}) -> unsupported (further calls silenced)"
            ));
        }
        Err(StatusCode::UnknownTransaction.into())
    }
}
