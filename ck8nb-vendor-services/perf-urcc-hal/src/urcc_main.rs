//! Clean, zero-CPU-idle Rust AIDL HAL for `vendor.oplus.hardware.urcc.IUrcc/default` (V1).
//! Responds with valid AIDL `STATUS_OK` + typed zero replies and proper `getInterfaceVersion`/`Hash`
//! so ColorOS URCC / Athena / Performance Manager never stalls or drains CPU retrying dead calls.

use rsbinder::{
    hub, Binder, Interface, Parcel, ProcessState, Result as BinderResult, Stability, StatusCode,
    TransactionCode, FIRST_CALL_TRANSACTION,
};
use std::ffi::CString;
use std::io::Write;

const DESCRIPTOR: &str = "vendor.oplus.hardware.urcc.IUrcc";
const SERVICE_NAME: &str = "vendor.oplus.hardware.urcc.IUrcc/default";
const INTERFACE_VERSION: i32 = 1;
const INTERFACE_HASH: &str = "notfrozen";

const TX_GET_INTERFACE_VERSION: TransactionCode = 0x00ff_fffe;
const TX_GET_INTERFACE_HASH: TransactionCode = 0x00ff_fffd;
const TX_INTERFACE: TransactionCode = 0x5f4e_5446; // INTERFACE_TRANSACTION ('_NTF')
const LAST_USER_TX: TransactionCode = 0x00ff_fff0;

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
            __android_log_write(4, b"OplusUrccHal\0".as_ptr() as *const _, c.as_ptr());
        }
    }
}

struct UrccService;
impl Interface for UrccService {}

impl rsbinder::Remotable for UrccService {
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
                reply.write(&0i32)?;
                reply.write(&INTERFACE_VERSION)?;
                Ok(())
            }
            TX_GET_INTERFACE_HASH => {
                reply.write(&0i32)?;
                reply.write(&INTERFACE_HASH)?;
                Ok(())
            }
            TX_INTERFACE => {
                reply.write(DESCRIPTOR)?;
                Ok(())
            }
            c if (FIRST_CALL_TRANSACTION..=LAST_USER_TX).contains(&c) => {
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
    log_info("OplusUrccHal (IUrcc V1) starting");
    if let Err(e) = ProcessState::init_default() {
        log_info(&format!("binder init failed: {e:?}"));
        std::process::exit(1);
    }
    ProcessState::start_thread_pool();
    let binder = Binder::new_with_stability(UrccService, Stability::Vintf);
    match hub::add_service(SERVICE_NAME, binder.as_binder()) {
        Ok(()) => log_info(&format!("registered {SERVICE_NAME}")),
        Err(e) => {
            log_info(&format!("register failed: {e:?}"));
            std::process::exit(1);
        }
    }
    let _ = ProcessState::join_thread_pool();
}
