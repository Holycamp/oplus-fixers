//! Clean, zero-CPU-idle Rust AIDL HAL for `vendor.oplus.hardware.performance.IPerformance/default` (V3).
//! Responds with valid AIDL `STATUS_OK` + typed zero/empty replies and proper `getInterfaceVersion`/`Hash`
//! so ColorOS Phone Manager / Performance Optimizer never hangs or throws BadParcelableException.

use rsbinder::{
    hub, Binder, Interface, Parcel, ProcessState, Result as BinderResult, SIBinder, Stability,
    StatusCode, TransactionCode, FIRST_CALL_TRANSACTION,
};
use std::ffi::CString;
use std::io::Write;
use std::sync::Arc;

const DESCRIPTOR: &str = "vendor.oplus.hardware.performance.IPerformance";
const SERVICE_NAME: &str = "vendor.oplus.hardware.performance.IPerformance/default";
const INTERFACE_VERSION: i32 = 3;
const INTERFACE_HASH: &str = "notfrozen";

const TX_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_fffe;
const TX_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffd;

#[link(name = "log")]
extern "C" {
    fn __android_log_write(
        prio: libc::c_int,
        tag: *const libc::c_char,
        text: *const libc::c_char,
    ) -> libc::c_int;
}

fn log_info(msg: &str) {
    if let Ok(c) = CString::new(msg) {
        unsafe {
            __android_log_write(4, b"OplusPerfHal\0".as_ptr() as *const _, c.as_ptr());
        }
    }
}

struct PerfService;
impl Interface for PerfService {}

impl rsbinder::Remotable for PerfService {
    fn descriptor() -> &'static str {
        DESCRIPTOR
    }

    fn on_transact(
        &self,
        code: TransactionCode,
        _data: &mut Parcel,
        reply: &mut Parcel,
    ) -> BinderResult<()> {
        match code {
            TX_GET_INTERFACE_VERSION => {
                reply.write(&0i32)?; // STATUS_OK
                reply.write(&INTERFACE_VERSION)?;
                Ok(())
            }
            TX_GET_INTERFACE_HASH => {
                reply.write(&0i32)?; // STATUS_OK
                reply.write(&INTERFACE_HASH)?;
                Ok(())
            }
            c if c >= FIRST_CALL_TRANSACTION => {
                // Always return AIDL EX_NONE (0) + 0i32 (success/0) so Java proxies never hang or crash
                reply.write(&0i32)?;
                reply.write(&0i32)?;
                Ok(())
            }
            _ => Err(StatusCode::UnknownTransaction),
        }
    }

    fn on_dump(&self, _writer: &mut dyn Write, _args: &[String]) -> BinderResult<()> {
        Ok(())
    }
}

fn main() {
    log_info("OplusPerfHal (IPerformance V3) starting");
    if let Err(e) = ProcessState::init_default() {
        log_info(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    ProcessState::start_thread_pool();
    let binder = match SIBinder::new(Arc::new(Binder::new_with_stability(
        PerfService,
        Stability::Vintf,
    ))) {
        Ok(b) => b,
        Err(e) => {
            log_info(&format!("binder create failed: {e:?}"));
            std::process::exit(1);
        }
    };
    match hub::add_service(SERVICE_NAME, binder) {
        Ok(()) => log_info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            log_info(&format!("register failed: {e:?}"));
            std::process::exit(1);
        }
    }
    let _ = ProcessState::join_thread_pool();
}
